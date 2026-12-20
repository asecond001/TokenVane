//! WKWebView renders at about 60 fps by default, even on 120 Hz ProMotion displays, which makes
//! pointer-driven chart updates look choppy next to native apps.

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, sel};
use objc2_foundation::{NSArray, NSString};
use tauri::WebviewWindow;

const NEAR_60_FPS_FEATURE: &str = "PreferPageRenderingUpdatesNear60FPSEnabled";

/// Let `window` render at the display's native refresh rate. Best effort: the switch is WebKit
/// SPI, so every selector is probed first and the default stays in place when one is missing.
pub fn use_native_refresh_rate(window: &WebviewWindow) {
    let result = window.with_webview(|webview| {
        // SAFETY: `inner` is the live WKWebView of this window, and Tauri runs this closure on
        // the main thread, where WebKit objects must be used.
        let applied = unsafe { disable_near_60_fps(webview.inner().cast()) };
        if !applied {
            tracing::info!("WebKit has no refresh rate switch; keeping its default frame rate");
        }
    });
    if let Err(err) = result {
        tracing::warn!("Failed to reach the main webview for its refresh rate: {err}");
    }
}

/// # Safety
/// `webview` must be null or point to a live `WKWebView`, and this must run on the main thread.
unsafe fn disable_near_60_fps(webview: *mut AnyObject) -> bool {
    let Some(webview) = webview.as_ref() else {
        return false;
    };
    let Some(preferences_class) = AnyClass::get(c"WKPreferences") else {
        return false;
    };
    let lists_features: Bool = msg_send![preferences_class, respondsToSelector: sel!(_features)];
    if !lists_features.as_bool() {
        return false;
    }

    let configuration: Retained<AnyObject> = msg_send![webview, configuration];
    let preferences: Retained<AnyObject> = msg_send![&*configuration, preferences];
    let can_set: Bool =
        msg_send![&*preferences, respondsToSelector: sel!(_setEnabled:forFeature:)];
    if !can_set.as_bool() {
        return false;
    }

    let features: Option<Retained<NSArray<AnyObject>>> = msg_send![preferences_class, _features];
    for feature in features.iter().flat_map(|list| list.iter()) {
        let has_key: Bool = msg_send![&*feature, respondsToSelector: sel!(key)];
        if !has_key.as_bool() {
            continue;
        }
        let key: Option<Retained<NSString>> = msg_send![&*feature, key];
        if key.is_some_and(|key| key.to_string() == NEAR_60_FPS_FEATURE) {
            let _: () = msg_send![&*preferences, _setEnabled: Bool::NO, forFeature: &*feature];
            return true;
        }
    }
    false
}
