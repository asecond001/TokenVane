//! Translucent system material behind the main window: Mica on Windows 11, vibrancy on macOS.
//!
//! The page decides when to show it (see `lib/windowMaterial.ts`) and stays fully opaque until
//! `set_window_material` reports that the material is active, so a system without one never
//! exposes a see-through window.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use tauri::utils::config::WindowEffectsConfig;
use tauri::window::{Color, Effect, EffectState};
use tauri::WebviewWindow;

use crate::commands::theme_canvas_color;

const TRANSPARENT: Color = Color(0, 0, 0, 0);

/// First Windows build with the documented `DWMWA_SYSTEMBACKDROP_TYPE` attribute (11 22H2).
#[cfg(any(windows, test))]
const MIN_WINDOWS_BACKDROP_BUILD: u32 = 22_621;

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WindowMaterialState {
    /// Whether this system can draw a material at all.
    pub supported: bool,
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

/// Color painted behind the main window's page: nothing while the material shows through,
/// otherwise the opaque theme canvas.
pub fn main_background_color(theme: &str, window: &WebviewWindow) -> Color {
    if ACTIVE.load(Ordering::SeqCst) {
        TRANSPARENT
    } else {
        theme_canvas_color(theme, Some(window))
    }
}

/// Shows or removes the material. Must run on the main thread (macOS adds a native view).
pub fn apply(window: &WebviewWindow, enabled: bool) -> WindowMaterialState {
    let supported = is_supported();
    let wanted = enabled && supported;
    if wanted != ACTIVE.load(Ordering::SeqCst) {
        let effects = wanted.then(|| WindowEffectsConfig {
            effects: vec![if cfg!(target_os = "macos") {
                Effect::UnderWindowBackground
            } else {
                Effect::Mica
            }],
            state: Some(EffectState::FollowsWindowActiveState),
            ..Default::default()
        });
        match window.set_effects(effects) {
            Ok(()) => {
                ACTIVE.store(wanted, Ordering::SeqCst);
                // The window's own theme already follows the preference ("system" resolves it).
                let background = main_background_color("system", window);
                if let Err(err) = window.set_background_color(Some(background)) {
                    tracing::warn!("Failed to update the main window background: {err}");
                }
            }
            Err(err) => tracing::warn!("Failed to change the window material: {err}"),
        }
    }
    WindowMaterialState {
        supported,
        active: ACTIVE.load(Ordering::SeqCst),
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
}
