#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod commands;
#[cfg(target_os = "macos")]
mod refresh_rate;
pub mod state;
pub mod tray;
pub mod window_material;

use std::fs::OpenOptions;
use std::io::Write;

use chrono::Utc;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

use crate::state::{default_db_path, AppState};
use crate::tray::setup_tray;

fn log_startup_error(context: &str, err: &dyn std::fmt::Display) {
    eprintln!("{context}: {err}");
    if let Some(dir) = default_db_path().parent() {
        let _ = std::fs::create_dir_all(dir);
        let log_path = dir.join("startup-error.log");
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
            let _ = writeln!(file, "[{}] {context}: {err}", Utc::now().to_rfc3339());
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    // Before any other thread exists: CLI discovery and probes rely on the user's real PATH.
    #[cfg(target_os = "macos")]
    tokvane_collectors::hydrate_gui_path();

    let app_state = match AppState::initialize() {
        Ok(s) => s,
        Err(err) => {
            log_startup_error("TokenVane initialization failed", &err);
            return;
        }
    };

    let builder = tauri::Builder::default()
        // Must be registered first: a second launch (autostart + manual start, double-clicking
        // the shortcut) would otherwise run another collector against the same SQLite database,
        // add a duplicate tray icon and fail to bind the OTLP port. Focus the running instance.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            tray::show_main_window(app);
        }))
        .manage(app_state)
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            commands::get_bootstrap_state,
            commands::get_overview,
            commands::get_trends,
            commands::get_monthly,
            commands::get_models_pricing,
            commands::upsert_model_pricing_override,
            commands::delete_model_pricing_override,
            commands::recompute_all_costs,
            commands::sync_pricing_and_rate,
            commands::get_subscriptions,
            commands::upsert_subscription_plan,
            commands::set_subscription_plan_enabled,
            commands::delete_subscription_plan,
            commands::get_subscription_templates,
            commands::get_observed_rate_limits,
            commands::get_speed_latency,
            commands::get_tray_summary,
            commands::get_provider_configs,
            commands::update_provider_config,
            commands::get_ingestion_cursors,
            commands::trigger_scan_now,
            commands::set_provider_api_key,
            commands::delete_provider_api_key,
            commands::reconcile_provider_official_api,
            commands::get_preferences,
            commands::update_preferences,
            commands::save_background_image,
            commands::clear_background_image,
            commands::get_background_image_data_url,
            commands::export_monthly_report,
            commands::preview_sync_envelope_v1,
            commands::list_custom_provider_rules,
            commands::upsert_custom_provider_rule,
            commands::delete_custom_provider_rule,
            commands::test_custom_provider_sample_line,
            commands::get_provider_balances,
            commands::refresh_provider_balance,
            commands::launch_provider_cli_login,
            commands::start_provider_cli_login,
            commands::poll_provider_cli_login,
            commands::submit_provider_cli_login_code,
            commands::open_provider_cli_login_url,
            commands::cancel_provider_cli_login,
            commands::check_codex_cli_auth,
            commands::get_payg_accounts,
            commands::upsert_payg_account,
            commands::delete_payg_account,
            commands::list_devices,
            commands::get_sync_status,
            commands::save_cloud_sync_setup,
            commands::provision_cloud_sync_worker,
            commands::save_share_image,
            commands::get_sync_pairing_bundle,
            commands::inspect_sync_pairing_link,
            commands::connect_sync_pairing_link,
            commands::clear_sync_credentials,
            commands::trigger_cloud_sync_now,
            commands::get_remote_subscription_snapshots,
            commands::get_other_account_subscriptions,
            commands::open_main_workspace,
            commands::quit_application,
            commands::toggle_floating_window,
            commands::get_floating_window_visible,
            commands::set_floating_window_compact,
            commands::reveal_main_window,
            commands::set_window_material,
        ])
        .setup(|app| {
            // The main window is created see-through; paint it before anything can go wrong.
            if let Some(main) = app.get_webview_window("main") {
                window_material::refresh_main_background("system", &main);
            }
            window_material::watch_system_settings(app.handle());
            if let Err(err) = setup_tray(app.handle()) {
                log_startup_error("TokenVane tray setup failed", &err);
                return Err(err.into());
            }
            #[cfg(target_os = "macos")]
            if let Some(main) = app.get_webview_window("main") {
                refresh_rate::use_native_refresh_rate(&main);
            }
            let state = app.state::<AppState>();
            let initial_otlp = if let Ok(prefs) = state.storage.get_preferences() {
                state.set_minimize_to_tray(prefs.minimize_to_tray);
                commands::apply_theme_to_app(app.handle(), &prefs.theme);
                // On Windows, prewarm the hidden floating WebView2 ahead of the first toggle to
                // prevent a brief black flash on the main window. On macOS, skip prewarming when
                // disabled to save ~40-100 MB RAM and avoid startup CPU contention.
                let show_floating = prefs.floating_window_enabled;
                let handle = app.handle().clone();
                if show_floating {
                    tauri::async_runtime::spawn(async move {
                        let _ = tray::set_floating_window_visible(&handle, true);
                    });
                } else if cfg!(windows) {
                    tauri::async_runtime::spawn(async move {
                        tray::prewarm_floating_window(&handle);
                    });
                }
                if prefs.launch_at_startup {
                    let autostart_handle = app.handle().clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        if let Err(err) = autostart_handle.autolaunch().enable() {
                            tracing::warn!("Failed to re-sync autostart on startup: {err}");
                        }
                    });
                }
                Some((prefs.otlp_enabled, prefs.otlp_port))
            } else {
                None
            };
            state.start_background_services(app.handle().clone(), initial_otlp);
            // Safety fallback so the main window still reveals if WebView bootstrap stalls.
            let reveal_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                tray::reveal_main_window_once(&reveal_handle);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                match event {
                    WindowEvent::CloseRequested { api, .. } => {
                        let state = window.state::<AppState>();
                        let minimize = state.minimize_to_tray();
                        if minimize {
                            api.prevent_close();
                            tray::hide_main_window(window);
                            if state.set_main_visible(false) {
                                let _ = window
                                    .app_handle()
                                    .emit_to("main", tray::MAIN_VISIBILITY_EVENT, false);
                            }
                        } else if cfg!(target_os = "macos") {
                            // The pre-built floating window would otherwise keep a windowless app
                            // in the Dock that can no longer reopen its workspace.
                            window.app_handle().exit(0);
                        }
                    }
                    WindowEvent::Focused(true) => {
                        if window.is_visible().unwrap_or(false)
                            && !window.is_minimized().unwrap_or(false)
                        {
                            let state = window.state::<AppState>();
                            if state.set_main_visible(true) {
                                let _ = window
                                    .app_handle()
                                    .emit_to("main", tray::MAIN_VISIBILITY_EVENT, true);
                            }
                        }
                    }
                    WindowEvent::Resized(size) => {
                        let visible = size.width > 0
                            && size.height > 0
                            && window.is_visible().unwrap_or(false)
                            && !window.is_minimized().unwrap_or(false);
                        let state = window.state::<AppState>();
                        if state.set_main_visible(visible) {
                            let _ = window.app_handle().emit_to(
                                "main",
                                tray::MAIN_VISIBILITY_EVENT,
                                visible,
                            );
                        }
                    }
                    _ => {}
                }
            } else if window.label() == tray::FLOATING_MONITOR_LABEL {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = tray::set_floating_window_and_persist(window.app_handle(), false);
                }
            }
        });

    let app = match builder.build(tauri::generate_context!()) {
        Ok(a) => a,
        Err(err) => {
            log_startup_error("Failed to build TokenVane Tauri runtime", &err);
            return;
        }
    };

    app.run(|app_handle, event| match event {
        RunEvent::Exit => {
            let state = app_handle.state::<AppState>();
            state.shutdown_background_services();
        }
        // Dock icon click or relaunch from Finder while the workspace is hidden.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => tray::show_main_window(app_handle),
        _ => {}
    });
}
