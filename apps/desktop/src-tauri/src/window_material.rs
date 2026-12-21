//! Translucent system material behind the main window: Mica on Windows 11, vibrancy on macOS.
//!
//! The page decides when to show it (see `lib/windowMaterial.ts`) and stays fully opaque until
//! `set_window_material` reports that the material is active, so a system without one never
//! exposes a see-through window.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use tauri::window::Color;
use tauri::{AppHandle, WebviewWindow};

use crate::commands::theme_canvas_color;

const TRANSPARENT: Color = Color(0, 0, 0, 0);

/// First Windows build with the documented `DWMWA_SYSTEMBACKDROP_TYPE` attribute (11 22H2).
#[cfg(any(windows, test))]
const MIN_WINDOWS_BACKDROP_BUILD: u32 = 22_621;

/// Tells the page that an OS setting affecting the material changed, so it asks again.
#[cfg(target_os = "macos")]
const SYSTEM_SETTINGS_EVENT: &str = "window-material-settings-changed";

/// Only read and written on the main thread, together with the background it decides.
static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WindowMaterialState {
    /// Whether this system can draw a material at all.
    pub supported: bool,
    /// Whether an OS accessibility setting keeps the window solid.
    pub blocked_by_system: bool,
    /// Whether the material is now showing behind the page.
    pub active: bool,
}

#[cfg(any(windows, test))]
fn windows_build_supports_backdrop(build: u32) -> bool {
    build >= MIN_WINDOWS_BACKDROP_BUILD
}

fn is_supported() -> bool {
    #[cfg(windows)]
    {
        windows_build_supports_backdrop(windows_version::OsVersion::current().build)
    }
    #[cfg(not(windows))]
    {
        cfg!(target_os = "macos")
    }
}

#[cfg(target_os = "macos")]
fn blocked_by_system() -> bool {
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
    workspace.accessibilityDisplayShouldReduceTransparency()
        || workspace.accessibilityDisplayShouldIncreaseContrast()
}

/// On Windows the page sees these settings itself, through media queries.
#[cfg(not(target_os = "macos"))]
fn blocked_by_system() -> bool {
    false
}

/// Notify the page whenever the macOS accessibility display options change. The oldest supported
/// WebKit has no media query for "Reduce transparency".
#[cfg(target_os = "macos")]
pub fn watch_system_settings(app: &AppHandle) {
    use tauri::Emitter;

    let app = app.clone();
    let on_change = block2::RcBlock::new(
        move |_: std::ptr::NonNull<objc2_foundation::NSNotification>| {
            let _ = app.emit_to("main", SYSTEM_SETTINGS_EVENT, ());
        },
    );
    let center = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: the block only captures an `AppHandle`, which is Send + Sync, and no object or
    // queue is passed.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(objc2_app_kit::NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
            None,
            None,
            &on_change,
        )
    };
    // Observed for the lifetime of the app.
    std::mem::forget(observer);
}

#[cfg(not(target_os = "macos"))]
pub fn watch_system_settings(_app: &AppHandle) {}

/// `Window::set_effects` drops native failures, so the material is applied directly.
fn set_native_material(window: &WebviewWindow, enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    let result = if enabled {
        window_vibrancy::apply_mica(window, None)
    } else {
        window_vibrancy::clear_mica(window)
    };
    #[cfg(target_os = "macos")]
    let result = if enabled {
        window_vibrancy::apply_vibrancy(
            window,
            window_vibrancy::NSVisualEffectMaterial::UnderWindowBackground,
            Some(window_vibrancy::NSVisualEffectState::FollowsWindowActiveState),
            None,
        )
    } else {
        window_vibrancy::clear_vibrancy(window).map(|_| ())
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let result: Result<(), String> = {
        let _ = (window, enabled);
        Err("no window material on this platform".into())
    };
    result.map_err(|err| err.to_string())
}

/// Moves the window from `active` to `wanted` and returns whether the material shows afterwards.
/// The window is only emptied once the material is really there, and is painted solid again
/// before the material goes; any failure on the way in ends on a solid window.
fn transition(
    active: bool,
    wanted: bool,
    mut set_material: impl FnMut(bool) -> Result<(), String>,
    mut show_material: impl FnMut(bool) -> Result<(), String>,
) -> bool {
    if active == wanted {
        return active;
    }
    if wanted {
        match set_material(true).and_then(|()| show_material(true)) {
            Ok(()) => return true,
            Err(err) => tracing::warn!("Failed to show the window material: {err}"),
        }
    }
    if let Err(err) = show_material(false).and_then(|()| set_material(false)) {
        tracing::warn!("Failed to remove the window material: {err}");
    }
    false
}

fn paint_main_background(theme: &str, window: &WebviewWindow, active: bool) -> tauri::Result<()> {
    window.set_background_color(Some(if active {
        TRANSPARENT
    } else {
        theme_canvas_color(theme, Some(window))
    }))
}

/// Repaints the area behind the main window's page after a theme change: nothing while the
/// material shows through, otherwise the opaque theme canvas. The check and the repaint happen
/// in one step on the main thread, so a concurrent `apply` cannot come between them.
pub fn refresh_main_background(theme: &str, window: &WebviewWindow) {
    let theme = theme.to_owned();
    let target = window.clone();
    let result = window.run_on_main_thread(move || {
        if let Err(err) = paint_main_background(&theme, &target, ACTIVE.load(Ordering::SeqCst)) {
            tracing::warn!("Failed to update the main window background: {err}");
        }
    });
    if let Err(err) = result {
        tracing::warn!("Failed to reach the main thread for the window background: {err}");
    }
}

/// Shows or removes the material. Must run on the main thread (macOS adds a native view).
pub fn apply(window: &WebviewWindow, enabled: bool) -> WindowMaterialState {
    let supported = is_supported();
    let blocked_by_system = supported && blocked_by_system();
    let active = transition(
        ACTIVE.load(Ordering::SeqCst),
        enabled && supported && !blocked_by_system,
        |enabled| set_native_material(window, enabled),
        // The window's own theme already follows the preference ("system" resolves it).
        |active| paint_main_background("system", window, active).map_err(|err| err.to_string()),
    );
    ACTIVE.store(active, Ordering::SeqCst);
    WindowMaterialState {
        supported,
        blocked_by_system,
        active,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_needs_windows_11_22h2() {
        assert!(!windows_build_supports_backdrop(19_045)); // Windows 10 22H2
        assert!(!windows_build_supports_backdrop(22_000)); // Windows 11 21H2
        assert!(windows_build_supports_backdrop(22_621));
        assert!(windows_build_supports_backdrop(26_300));
    }
    /// Runs a transition whose steps fail as told, returning the result and the steps taken.
    fn run(active: bool, wanted: bool, fail: &[&str]) -> (bool, Vec<&'static str>) {
        let steps = std::cell::RefCell::new(Vec::new());
        let step = |name: &'static str| {
            steps.borrow_mut().push(name);
            if fail.contains(&name) {
                Err(name.to_owned())
            } else {
                Ok(())
            }
        };
        let result = transition(
            active,
            wanted,
            |on| step(if on { "add" } else { "remove" }),
            |on| step(if on { "clear" } else { "paint" }),
        );
        (result, steps.into_inner())
    }

    #[test]
    fn window_is_emptied_only_over_a_working_material() {
        assert_eq!(run(false, true, &[]), (true, vec!["add", "clear"]));
        assert_eq!(
            run(false, true, &["add"]),
            (false, vec!["add", "paint", "remove"])
        );
        assert_eq!(
            run(false, true, &["clear"]),
            (false, vec!["add", "clear", "paint", "remove"])
        );
    }

    #[test]
    fn window_is_solid_before_the_material_goes_and_never_reports_a_leftover() {
        assert_eq!(run(true, false, &[]), (false, vec!["paint", "remove"]));
        assert_eq!(
            run(true, false, &["remove"]),
            (false, vec!["paint", "remove"])
        );
        assert_eq!(run(true, true, &[]), (true, vec![]));
    }
}
