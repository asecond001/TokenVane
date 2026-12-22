use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, WebviewUrl, WebviewWindowBuilder,
    WindowEvent,
};

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::webview::PageLoadEvent;

use crate::state::AppState;

/// Whether the floating monitor should currently be shown. A freshly built
/// floating window stays hidden until its page has loaded (showing a transparent
/// WebView2 window before first paint flashes black); this flag tells the
/// page-load hook whether to reveal it.
static FLOATING_WANT_VISIBLE: AtomicBool = AtomicBool::new(false);
/// Set once the floating window's page has finished its first load.
static FLOATING_PAGE_READY: AtomicBool = AtomicBool::new(false);
/// Set once the main window has been revealed after startup theme/first-paint hydration.
static MAIN_REVEALED: AtomicBool = AtomicBool::new(false);

const TRAY_ID: &str = "tokenvane-tray";
pub const TRAY_POPUP_LABEL: &str = "tray-popup";
pub const FLOATING_MONITOR_LABEL: &str = "floating-monitor";
const TRAY_POPUP_WIDTH: f64 = 360.0;
const TRAY_POPUP_HEIGHT: f64 = 480.0;
/// Event telling the main window whether it is visible & not minimized so hidden
/// windows pause clock polling, animations, and live-pulse updates.
pub const MAIN_VISIBILITY_EVENT: &str = "main-visibility-changed";
/// Event telling the tray popup whether it is on screen.
pub const TRAY_VISIBILITY_EVENT: &str = "tray-visibility-changed";
const MENU_OPEN: &str = "tray_open_main";
const MENU_SCAN: &str = "tray_scan_now";
const MENU_FLOAT: &str = "tray_toggle_floating";
const MENU_QUIT: &str = "tray_quit";

pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open_item = MenuItem::with_id(app, MENU_OPEN, "打开工作台", true, None::<&str>)?;
    let scan_item = MenuItem::with_id(app, MENU_SCAN, "立即增量扫描", true, None::<&str>)?;
    let float_item = MenuItem::with_id(app, MENU_FLOAT, "切换实时悬浮窗", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT, "退出 TokenVane", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_item, &scan_item, &float_item, &quit_item])?;

    // The macOS menu bar tints a monochrome template image to match its appearance.
    #[cfg(target_os = "macos")]
    let icon = Image::from_bytes(include_bytes!("../icons/tray-template.png"))?;
    #[cfg(not(target_os = "macos"))]
    let icon = Image::from_bytes(include_bytes!("../icons/32x32.png"))?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .icon_as_template(cfg!(target_os = "macos"))
        .tooltip("TokenVane — AI Token & 配额监测")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            MENU_OPEN => {
                show_main_window(app);
            }
            MENU_SCAN => {
                let app_handle = app.clone();
                let coord = app.state::<AppState>().coordinator.clone();
                tauri::async_runtime::spawn(async move {
                    if let Ok(Ok(report)) =
                        tauri::async_runtime::spawn_blocking(move || coord.scan_now()).await
                    {
                        let _ = app_handle.emit("usage-updated", &report);
                    }
                });
            }
            MENU_FLOAT => {
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = toggle_floating_window_internal(&app_handle);
                });
            }
            MENU_QUIT => {
                let state = app.state::<AppState>();
                state.shutdown_background_services();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                position,
                rect,
                ..
            } = event
            {
                let app = tray.app_handle();
                toggle_tray_popup(app, Some(tray_popup_anchor(position, rect)));
            }
        })
        .build(app)?;

    Ok(())
}

/// Point the popup hangs from: the click itself on Windows, the bottom center of the status item
/// on macOS so the popup never slides underneath the menu bar.
fn tray_popup_anchor(click: PhysicalPosition<f64>, icon: tauri::Rect) -> PhysicalPosition<f64> {
    if !cfg!(target_os = "macos") {
        return click;
    }
    // Tray rects are already physical, so the scale factor passed here is irrelevant.
    let pos = icon.position.to_physical::<f64>(1.0);
    let size = icon.size.to_physical::<f64>(1.0);
    PhysicalPosition::new(pos.x + size.width / 2.0, pos.y + size.height)
}

/// Hide the workspace. A macOS window hidden while in native fullscreen leaves an empty black
/// Space behind, so leave fullscreen first.
pub fn hide_main_window(window: &tauri::Window) {
    #[cfg(target_os = "macos")]
    if window.is_fullscreen().unwrap_or(false) {
        let window = window.clone();
        tauri::async_runtime::spawn(async move {
            let _ = window.set_fullscreen(false);
            for _ in 0..60 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                if !window.is_fullscreen().unwrap_or(false) {
                    break;
                }
            }
            let _ = window.hide();
        });
        return;
    }
    let _ = window.hide();
}

pub fn show_main_window(app: &AppHandle) {
    MAIN_REVEALED.store(true, Ordering::SeqCst);
    let state = app.state::<AppState>();
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        state.set_main_visible(true);
        let _ = app.emit_to("main", MAIN_VISIBILITY_EVENT, true);
    }
    if let Some(popup) = app.get_webview_window(TRAY_POPUP_LABEL) {
        let _ = popup.hide();
        state.set_tray_visible(false);
        let _ = app.emit_to(TRAY_POPUP_LABEL, TRAY_VISIBILITY_EVENT, false);
    }
}

pub fn reveal_main_window_once(app: &AppHandle) {
    if MAIN_REVEALED.swap(true, Ordering::SeqCst) {
        return;
    }
    show_main_window(app);
}

fn ensure_tray_popup(app: &AppHandle) -> Option<tauri::WebviewWindow> {
    if let Some(existing) = app.get_webview_window(TRAY_POPUP_LABEL) {
        return Some(existing);
    }

    let builder = WebviewWindowBuilder::new(
        app,
        TRAY_POPUP_LABEL,
        WebviewUrl::App("index.html?view=tray".into()),
    )
    .title("TokenVane Quick View")
    .inner_size(TRAY_POPUP_WIDTH, TRAY_POPUP_HEIGHT)
    .decorations(false)
    .resizable(false)
    .always_on_top(true)
    .visible_on_all_workspaces(cfg!(target_os = "macos"))
    .skip_taskbar(true)
    .visible(false);

    let popup = builder.build().ok()?;
    let popup_clone = popup.clone();
    popup.on_window_event(move |ev| {
        if let WindowEvent::Focused(false) = ev {
            let _ = popup_clone.hide();
            popup_clone.app_handle().state::<AppState>().set_tray_visible(false);
            let _ = popup_clone
                .app_handle()
                .emit_to(TRAY_POPUP_LABEL, TRAY_VISIBILITY_EVENT, false);
        }
    });

    apply_saved_theme_async(app, popup.clone());
    Some(popup)
}

pub fn toggle_tray_popup(app: &AppHandle, click_pos: Option<PhysicalPosition<f64>>) {
    let state = app.state::<AppState>();
    if let Some(popup) = app.get_webview_window(TRAY_POPUP_LABEL) {
        if popup.is_visible().unwrap_or(false) {
            let _ = popup.hide();
            state.set_tray_visible(false);
            let _ = app.emit_to(TRAY_POPUP_LABEL, TRAY_VISIBILITY_EVENT, false);
            return;
        }
        position_tray_popup(&popup, click_pos);
        if popup.show().is_ok() {
            state.set_tray_visible(true);
            let _ = app.emit_to(TRAY_POPUP_LABEL, TRAY_VISIBILITY_EVENT, true);
            let _ = popup.set_focus();
        } else {
            state.set_tray_visible(false);
            let _ = app.emit_to(TRAY_POPUP_LABEL, TRAY_VISIBILITY_EVENT, false);
        }
        return;
    }

    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(popup) = ensure_tray_popup(&app_handle) {
            position_tray_popup(&popup, click_pos);
            if popup.show().is_ok() {
                app_handle.state::<AppState>().set_tray_visible(true);
                let _ = app_handle.emit_to(TRAY_POPUP_LABEL, TRAY_VISIBILITY_EVENT, true);
                let _ = popup.set_focus();
            } else {
                app_handle.state::<AppState>().set_tray_visible(false);
                let _ = app_handle.emit_to(TRAY_POPUP_LABEL, TRAY_VISIBILITY_EVENT, false);
            }
        }
    });
}

fn position_tray_popup(
    popup: &tauri::WebviewWindow,
    click_pos: Option<PhysicalPosition<f64>>,
) {
    #[cfg(target_os = "macos")]
    if let Some(anchor) = click_pos {
        position_tray_popup_macos(popup, anchor);
        return;
    }

    let size = popup
        .outer_size()
        .unwrap_or(tauri::PhysicalSize::new(360, 480));
    let w = size.width as i32;
    let h = size.height as i32;

    if let Some(pos) = click_pos {
        let monitor = popup
            .monitor_from_point(pos.x, pos.y)
            .ok()
            .flatten()
            .or_else(|| popup.primary_monitor().ok().flatten());
        let bounds = monitor.map(|m| ScreenRect {
            x: m.position().x,
            y: m.position().y,
            width: m.size().width as i32,
            height: m.size().height as i32,
        });
        let (x, y) = tray_popup_origin(pos.x as i32, pos.y as i32, w, h, bounds);
        let _ = popup.set_position(PhysicalPosition::new(x, y));
        return;
    }

    if let Ok(Some(monitor)) = popup.primary_monitor() {
        let m_pos = monitor.position();
        let m_size = monitor.size();
        let x = (m_pos.x + m_size.width as i32 - w - 16).max(m_pos.x + 12);
        let y = (m_pos.y + m_size.height as i32 - h - 56).max(m_pos.y + 12);
        let _ = popup.set_position(PhysicalPosition::new(x, y));
    }
}

/// macOS lays displays out in points and each display scales those by its own factor, so physical
/// coordinates of different displays overlap. Find the clicked display through the cursor and do
/// the placement in points.
#[cfg(target_os = "macos")]
fn position_tray_popup_macos(popup: &tauri::WebviewWindow, anchor: PhysicalPosition<f64>) {
    let primary_scale = popup
        .primary_monitor()
        .ok()
        .flatten()
        .map_or(1.0, |m| m.scale_factor());
    let monitor = popup
        .cursor_position()
        .ok()
        .map(|c| c.to_logical::<f64>(primary_scale))
        .and_then(|c| popup.monitor_from_point(c.x, c.y).ok().flatten())
        .or_else(|| popup.primary_monitor().ok().flatten());
    let scale = monitor.as_ref().map_or(primary_scale, |m| m.scale_factor());
    let bounds = monitor.map(|m| {
        let pos = m.position().to_logical::<i32>(scale);
        let size = m.size().to_logical::<i32>(scale);
        ScreenRect {
            x: pos.x,
            y: pos.y,
            width: size.width,
            height: size.height,
        }
    });
    let anchor = anchor.to_logical::<i32>(scale);
    let (x, y) = tray_popup_origin(
        anchor.x,
        anchor.y,
        TRAY_POPUP_WIDTH as i32,
        TRAY_POPUP_HEIGHT as i32,
        bounds,
    );
    let _ = popup.set_position(tauri::LogicalPosition::new(x, y));
}

/// A monitor's bounds (physical pixels, or points on macOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScreenRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// Gap between the tray click point and the popup, and between the popup and screen edges.
const TRAY_POPUP_GAP: i32 = 12;

/// Places the tray popup centered on the click point, above it for a bottom taskbar and below
/// it when there is no room above (top taskbar), clamped so it stays fully on the click's monitor
/// (side taskbars, clicks near a screen corner).
fn tray_popup_origin(
    click_x: i32,
    click_y: i32,
    w: i32,
    h: i32,
    monitor: Option<ScreenRect>,
) -> (i32, i32) {
    let x = click_x - w / 2;
    let above = click_y - h - TRAY_POPUP_GAP;
    let Some(m) = monitor else {
        return (x, above);
    };
    let y = if above >= m.y + TRAY_POPUP_GAP {
        above
    } else {
        click_y + TRAY_POPUP_GAP
    };
    let clamp_axis = |v: i32, start: i32, extent: i32, size: i32| {
        let lo = start + TRAY_POPUP_GAP;
        let hi = (start + extent - size - TRAY_POPUP_GAP).max(lo);
        v.clamp(lo, hi)
    };
    (
        clamp_axis(x, m.x, m.width, w),
        clamp_axis(y, m.y, m.height, h),
    )
}

fn position_floating_window(win: &tauri::WebviewWindow) {
    let size = win
        .outer_size()
        .unwrap_or(tauri::PhysicalSize::new(304, 248));
    let w = size.width as i32;
    if let Ok(Some(monitor)) = win.primary_monitor() {
        let m_pos = monitor.position();
        let m_size = monitor.size();
        let x = (m_pos.x + m_size.width as i32 - w - 24).max(m_pos.x + 12);
        let y = m_pos.y + 64;
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
}

/// Upper bound for the modular floating monitor (wide windows show a 3-column module grid).
const FLOATING_MAX_WIDTH: f64 = 960.0;
const FLOATING_MAX_HEIGHT: f64 = 900.0;

fn ensure_floating_window_on_screen(win: &tauri::WebviewWindow) {
    let Ok(pos) = win.outer_position() else {
        position_floating_window(win);
        return;
    };
    let size = win
        .outer_size()
        .unwrap_or(tauri::PhysicalSize::new(304, 248));
    let w = (size.width as i32).max(148);
    let h = (size.height as i32).max(44);
    let Ok(monitors) = win.available_monitors() else {
        return;
    };
    if monitors.is_empty() {
        return;
    }
    let visible_on_any = monitors.iter().any(|m| {
        let mp = m.position();
        let ms = m.size();
        let m_right = mp.x + ms.width as i32;
        let m_bottom = mp.y + ms.height as i32;
        let overlap_w = (pos.x + w).min(m_right) - pos.x.max(mp.x);
        let overlap_h = (pos.y + h).min(m_bottom) - pos.y.max(mp.y);
        overlap_w >= 48 && overlap_h >= 32
    });
    if !visible_on_any {
        position_floating_window(win);
    }
}

fn ensure_floating_window(app: &AppHandle) -> Option<tauri::WebviewWindow> {
    if let Some(existing) = app.get_webview_window(FLOATING_MONITOR_LABEL) {
        return Some(existing);
    }

    let builder = WebviewWindowBuilder::new(
        app,
        FLOATING_MONITOR_LABEL,
        WebviewUrl::App("index.html?view=floating".into()),
    )
    .title("TokenVane 实时悬浮窗")
    .inner_size(304.0, 248.0)
    .min_inner_size(148.0, 44.0)
    .max_inner_size(FLOATING_MAX_WIDTH, FLOATING_MAX_HEIGHT)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .resizable(true)
    .maximizable(false)
    .minimizable(false)
    .always_on_top(true)
    .visible_on_all_workspaces(cfg!(target_os = "macos"))
    .accept_first_mouse(true)
    .skip_taskbar(true)
    .visible(false)
    .on_page_load(|webview, payload| {
        if payload.event() != PageLoadEvent::Finished {
            return;
        }
        FLOATING_PAGE_READY.store(true, Ordering::SeqCst);
        if FLOATING_WANT_VISIBLE.load(Ordering::SeqCst) {
            let app = webview.app_handle();
            let shown = app
                .get_webview_window(FLOATING_MONITOR_LABEL)
                .is_some_and(|win| win.show().is_ok());
            if !shown {
                FLOATING_WANT_VISIBLE.store(false, Ordering::SeqCst);
                app.state::<AppState>().set_floating_visible(false);
                let _ = app.emit_to(FLOATING_MONITOR_LABEL, FLOATING_VISIBILITY_EVENT, false);
                persist_floating_window_preference(app, false);
            }
        }
    });

    FLOATING_PAGE_READY.store(false, Ordering::SeqCst);
    let win = builder.build().ok()?;
    position_floating_window(&win);
    apply_saved_theme_async(app, win.clone());
    Some(win)
}

/// Event telling the floating page whether it is on screen, so a hidden
/// (pre-created) window pauses its polling.
pub const FLOATING_VISIBILITY_EVENT: &str = "floating-visibility-changed";

/// Whether the floating monitor is meant to be on screen (also true while a
/// freshly built window waits for its first page load).
pub fn floating_window_wanted() -> bool {
    FLOATING_WANT_VISIBLE.load(Ordering::SeqCst)
}

/// Builds the floating window hidden, ahead of the first toggle. Creating a new
/// transparent WebView2 window makes Windows briefly repaint the already-visible
/// main window black; doing it during startup, before the workspace has painted,
/// keeps that flash out of sight and turns the first toggle into a plain `show()`.
pub fn prewarm_floating_window(app: &AppHandle) {
    let _ = ensure_floating_window(app);
}

pub fn set_floating_window_visible(app: &AppHandle, visible: bool) -> bool {
    if visible {
        FLOATING_WANT_VISIBLE.store(true, Ordering::SeqCst);
        let Some(win) = ensure_floating_window(app) else {
            FLOATING_WANT_VISIBLE.store(false, Ordering::SeqCst);
            app.state::<AppState>().set_floating_visible(false);
            let _ = app.emit_to(FLOATING_MONITOR_LABEL, FLOATING_VISIBILITY_EVENT, false);
            return false;
        };
        if !FLOATING_PAGE_READY.load(Ordering::SeqCst) {
            // Revealed by the page-load hook once the first paint is ready.
            app.state::<AppState>().set_floating_visible(true);
            let _ = app.emit_to(FLOATING_MONITOR_LABEL, FLOATING_VISIBILITY_EVENT, true);
            return true;
        }
        let shown = if win.is_visible().unwrap_or(false) {
            true
        } else {
            let _ = win.unminimize();
            ensure_floating_window_on_screen(&win);
            let _ = win.set_always_on_top(true);
            // Rely on `.show()` result directly instead of polling `is_visible()` synchronously,
            // which races Win32/WebView2 show transitions and previously persisted `false` to SQLite.
            win.show().is_ok()
        };
        if !shown {
            FLOATING_WANT_VISIBLE.store(false, Ordering::SeqCst);
        }
        app.state::<AppState>().set_floating_visible(shown);
        let _ = app.emit_to(FLOATING_MONITOR_LABEL, FLOATING_VISIBILITY_EVENT, shown);
        shown
    } else {
        FLOATING_WANT_VISIBLE.store(false, Ordering::SeqCst);
        app.state::<AppState>().set_floating_visible(false);
        let _ = app.emit_to(FLOATING_MONITOR_LABEL, FLOATING_VISIBILITY_EVENT, false);
        if let Some(win) = app.get_webview_window(FLOATING_MONITOR_LABEL) {
            let _ = win.hide();
        }
        false
    }
}

/// Read the persisted theme on the blocking pool and apply it to a freshly built
/// auxiliary window, keeping SQLite reads off the main (UI) thread.
fn apply_saved_theme_async(app: &AppHandle, win: tauri::WebviewWindow) {
    let storage = app.state::<AppState>().storage.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Ok(prefs) = storage.get_preferences() {
            let _ = win.set_theme(crate::commands::parse_tauri_theme(&prefs.theme));
            if win.label() != FLOATING_MONITOR_LABEL {
                let _ = win.set_background_color(Some(crate::commands::theme_canvas_color(
                    &prefs.theme,
                    Some(&win),
                )));
            }
        }
    });
}

fn persist_floating_window_preference(app: &AppHandle, visible: bool) {
    // Persist on the blocking pool: this runs from tray menu / window event
    // handlers on the main thread, and SQLite may wait on the writer lock.
    let storage = app.state::<AppState>().storage.clone();
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // Re-check latest desired visibility so an older failed show or toggle cannot overwrite
        // a newer user action.
        if FLOATING_WANT_VISIBLE.load(Ordering::SeqCst) != visible {
            return;
        }
        let Ok(mut prefs) = storage.get_preferences() else {
            return;
        };
        if prefs.floating_window_enabled == visible {
            return;
        }
        prefs.floating_window_enabled = visible;
        if storage.update_preferences(&prefs).is_ok() {
            if let Ok(updated) = storage.get_preferences() {
                let _ = app.emit("preferences-updated", &updated);
            }
        }
    });
}

pub fn set_floating_window_and_persist(app: &AppHandle, visible: bool) -> bool {
    let next = set_floating_window_visible(app, visible);
    persist_floating_window_preference(app, next);
    next
}

pub fn toggle_floating_window_with(app: &AppHandle, visible: Option<bool>) -> bool {
    let target = match visible {
        Some(v) => v,
        None => {
            let currently_visible = app
                .get_webview_window(FLOATING_MONITOR_LABEL)
                .is_some()
                && floating_window_wanted();
            !currently_visible
        }
    };
    set_floating_window_and_persist(app, target)
}

pub fn toggle_floating_window_internal(app: &AppHandle) -> bool {
    toggle_floating_window_with(app, None)
}

pub fn resize_floating_window_internal(
    app: &AppHandle,
    compact: bool,
    width: Option<f64>,
    height: Option<f64>,
) {
    if let Some(win) = app.get_webview_window(FLOATING_MONITOR_LABEL) {
        let (w, h) = match (width, height) {
            (Some(cw), Some(ch)) if cw.is_finite() && ch.is_finite() => {
                (cw.clamp(148.0, FLOATING_MAX_WIDTH), ch.clamp(44.0, FLOATING_MAX_HEIGHT))
            }
            _ if compact => (264.0, 48.0),
            _ => (304.0, 248.0),
        };
        let _ = win.set_size(LogicalSize::new(w, h));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: ScreenRect = ScreenRect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };

    #[test]
    fn tray_popup_opens_above_a_bottom_taskbar_click() {
        assert_eq!(
            tray_popup_origin(1000, 1060, 360, 480, Some(SCREEN)),
            (820, 1060 - 480 - TRAY_POPUP_GAP)
        );
    }

    #[test]
    fn tray_popup_opens_below_a_top_taskbar_click() {
        assert_eq!(
            tray_popup_origin(1000, 20, 360, 480, Some(SCREEN)),
            (820, 20 + TRAY_POPUP_GAP)
        );
    }

    #[test]
    fn tray_popup_is_clamped_inside_the_monitor_near_corners() {
        // Right-side taskbar near the bottom-right corner.
        let (x, y) = tray_popup_origin(1910, 1070, 360, 480, Some(SCREEN));
        assert_eq!(x, 1920 - 360 - TRAY_POPUP_GAP);
        assert!(y + 480 <= 1080);
        // Left-side taskbar on a secondary monitor with a negative origin.
        let left = ScreenRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let (x, _) = tray_popup_origin(-1910, 600, 360, 480, Some(left));
        assert_eq!(x, -1920 + TRAY_POPUP_GAP);
    }

    #[test]
    fn tray_popup_keeps_legacy_placement_without_monitor_info() {
        assert_eq!(tray_popup_origin(500, 900, 360, 480, None), (320, 408));
    }
}
