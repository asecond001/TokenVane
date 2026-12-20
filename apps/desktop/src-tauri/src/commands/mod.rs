use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt;
use tokvane_collectors::providers::official_api::{
    reconcile_official_usage_api, OfficialApiReconcileResult,
};
use tokvane_collectors::quota_refresh::{activity_refresh_kind, QuotaRefreshKind};
use tokvane_collectors::{
    build_sync_pairing_uri, bump_provider_auth_epoch, clear_sync_credentials as clear_sync_creds,
    current_provider_auth_epoch, has_sync_credentials, is_cli_auth_pause_error,
    normalize_worker_url, parse_sync_pairing_link, provision_worker, refresh_provider_balance as collect_provider_balance,
    refresh_provider_balance_force as collect_provider_balance_force,
    set_sync_credentials as set_sync_creds, BalanceRefreshOutcome, CliLoginSessionState,
    CliLoginSessionStatus, CloudSyncProvisionRequest, CollectorError, CredentialManager,
    ProvisionStep, ScanReport, SyncRunReport, SyncStatusView, SYNC_BEARER_TOKEN_KEY,
    SYNC_E2EE_PASSPHRASE_KEY, worker_url_host,
};
use tokvane_core::account_quota::MergedSubscriptionSnapshot;
use tokvane_core::analytics::{
    export_monthly_csv, export_monthly_json, AnalyticsFilter, ModelStatsReport, MonthlyQuery,
    MonthlyReport, OverviewReport, SpeedLatencyReport, TraySummary, TrendsQuery, TrendsReport,
};
use tokvane_core::declarative::test_custom_rule_line;
use tokvane_core::domain::{
    AppPreferences, CatalogSyncResult, CustomProviderRule, CustomRuleTestResult, DeviceRecord,
    IngestionCursor, ModelPricingEntry, ObservedRateLimitWindow, PaygAccount, PaygAccountStatus,
    ProviderBalanceSnapshot, ProviderConfig, RemoteSubscriptionSnapshot, SubscriptionPlan,
    SubscriptionPlanTemplate, SyncEnvelopeV1,
};
use tokvane_core::subscription::SubscriptionPlanStatus;
use tokvane_core::sync_crypto::generate_kdf_salt_hex;
use tokvane_core::{CoreError, Storage};

use crate::state::AppState;
use crate::tray::{
    resize_floating_window_internal, set_floating_window_visible, show_main_window,
    toggle_floating_window_with, FLOATING_MONITOR_LABEL, TRAY_POPUP_LABEL,
};

const MAX_BG_IMAGE_BYTES: u64 = 15_728_640; // 15 MiB

pub fn parse_tauri_theme(theme: &str) -> Option<tauri::Theme> {
    match theme.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        _ => None,
    }
}

pub fn theme_canvas_color(theme: &str, win: Option<&tauri::WebviewWindow>) -> tauri::window::Color {
    const LIGHT: tauri::window::Color = tauri::window::Color(244, 245, 247, 255);
    const DARK: tauri::window::Color = tauri::window::Color(13, 16, 20, 255);
    match theme.trim().to_ascii_lowercase().as_str() {
        "light" => LIGHT,
        "dark" => DARK,
        _ => match win.and_then(|w| w.theme().ok()) {
            Some(tauri::Theme::Light) => LIGHT,
            _ => DARK,
        },
    }
}

pub fn apply_theme_to_app(app: &AppHandle, theme: &str) {
    let target = parse_tauri_theme(theme);
    app.set_theme(target);
    for label in ["main", TRAY_POPUP_LABEL, FLOATING_MONITOR_LABEL] {
        if let Some(win) = app.get_webview_window(label) {
            let _ = win.set_theme(target);
            if label != FLOATING_MONITOR_LABEL {
                let _ = win.set_background_color(Some(theme_canvas_color(theme, Some(&win))));
            }
        }
    }
}

fn managed_backgrounds_dir(state: &AppState) -> PathBuf {
    state
        .db_path
        .parent()
        .map(|p| p.join("backgrounds"))
        .unwrap_or_else(|| PathBuf::from("backgrounds"))
}

fn is_valid_managed_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains(':')
}

fn detect_image_format(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(("png", "image/png"))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("jpg", "image/jpeg"))
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("webp", "image/webp"))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(("gif", "image/gif"))
    } else if bytes.starts_with(b"BM") {
        Some(("bmp", "image/bmp"))
    } else {
        None
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn cleanup_backgrounds_dir(dir: &Path, keep_filename: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(keep) = keep_filename {
            if entry.file_name() == OsStr::new(keep) {
                continue;
            }
        }
        let _ = std::fs::remove_file(path);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct IpcError {
    pub code: String,
    pub message: String,
}

impl IpcError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl From<CoreError> for IpcError {
    fn from(err: CoreError) -> Self {
        let code = match err {
            CoreError::Sqlite(_) => "DB_ERROR",
            CoreError::Validation(_) => "VALIDATION_ERROR",
            CoreError::NotFound(_) => "NOT_FOUND",
            CoreError::Json(_) => "SERIALIZATION_ERROR",
            CoreError::Decimal(_) => "PRICING_MATH_ERROR",
            CoreError::TimeOverflow(_) => "TIME_ERROR",
        };
        Self::new(code, err.to_string())
    }
}

impl From<tokvane_collectors::CollectorError> for IpcError {
    fn from(err: tokvane_collectors::CollectorError) -> Self {
        Self::new("COLLECTOR_ERROR", err.to_string())
    }
}

/// Run a storage closure on Tauri's blocking thread pool.
///
/// Synchronous `#[tauri::command]` handlers execute on the main (UI) thread, so
/// any SQLite work there stalls window dragging, tray menus and repaints while a
/// query runs or waits on the writer lock. Every storage-backed command routes
/// through this helper instead.
async fn run_storage<T, F>(state: &AppState, f: F) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce(&Storage) -> Result<T, IpcError> + Send + 'static,
{
    let storage = state.storage.clone();
    run_blocking(move || f(&storage)).await
}

/// Run a blocking closure (SQLite, OS credential store, sync client status) on
/// Tauri's blocking thread pool instead of the main (UI) thread.
async fn run_blocking<T, F>(f: F) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, IpcError> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| IpcError::new("TASK_JOIN_ERROR", e.to_string()))?
}

#[derive(Debug, Clone, Serialize)]
pub struct BootstrapState {
    pub db_path: String,
    pub device: DeviceRecord,
    pub preferences: AppPreferences,
    pub providers: Vec<ProviderConfig>,
    pub collector_watching: bool,
    pub otlp_running: bool,
    pub otlp_port: Option<u16>,
    pub last_scan: Option<ScanReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportReportResult {
    pub path: Option<String>,
    pub content: String,
    pub bytes: usize,
}

fn sanitize_provider_configs_auth_pause(
    storage: &Storage,
    configs: Vec<ProviderConfig>,
    now_ms: i64,
) -> Vec<ProviderConfig> {
    let antigravity_local_active = configs.iter().any(|cfg| {
        cfg.provider_id == tokvane_core::domain::provider_ids::ANTIGRAVITY
            && (cfg.cli_auth_paused_reason.is_some()
                || cfg
                    .last_error
                    .as_deref()
                    .is_some_and(|e| is_cli_auth_pause_error(&cfg.provider_id, e)))
    }) && storage
        .has_active_local_antigravity_usage(now_ms)
        .unwrap_or(false);

    configs
        .into_iter()
        .map(|mut cfg| {
            if let Some(reason) = cfg.cli_auth_paused_reason.as_deref() {
                if !is_cli_auth_pause_error(&cfg.provider_id, reason) {
                    let _ = storage.set_cli_auth_paused_reason(&cfg.provider_id, None);
                    cfg.cli_auth_paused_reason = None;
                }
            }
            if cfg.provider_id == tokvane_core::domain::provider_ids::ANTIGRAVITY
                && antigravity_local_active
            {
                // Keep SQLite `cli_auth_paused_reason` intact so background `agy` polling stays
                // paused, while hiding the stale banner and clearing CLI-auth `last_error` when
                // local Antigravity usage collection is actively succeeding.
                cfg.cli_auth_paused_reason = None;
                if cfg
                    .last_error
                    .as_deref()
                    .is_some_and(|e| is_cli_auth_pause_error(&cfg.provider_id, e))
                {
                    let _ = storage.set_provider_sync_status(&cfg.provider_id, None, None);
                    cfg.last_error = None;
                }
            }
            cfg
        })
        .collect()
}

#[tauri::command]
pub async fn get_bootstrap_state(
    state: State<'_, AppState>,
) -> Result<BootstrapState, IpcError> {
    let now_ms = Utc::now().timestamp_millis();
    let (device, preferences, providers) = run_storage(&state, move |s| {
        let configs = sanitize_provider_configs_auth_pause(s, s.list_provider_configs()?, now_ms);
        Ok((s.local_device()?, s.get_preferences()?, configs))
    })
    .await?;
    let (otlp_running, otlp_port) = state.otlp_status();

    Ok(BootstrapState {
        db_path: state.db_path.to_string_lossy().to_string(),
        device,
        preferences,
        providers,
        collector_watching: state.coordinator.is_watching(),
        otlp_running,
        otlp_port,
        last_scan: state.coordinator.last_scan_report(),
    })
}

#[tauri::command]
pub async fn get_overview(
    state: State<'_, AppState>,
    filter: AnalyticsFilter,
) -> Result<OverviewReport, IpcError> {
    let now_ms = Utc::now().timestamp_millis();
    run_storage(&state, move |s| Ok(s.query_overview(&filter, now_ms)?)).await
}

#[tauri::command]
pub async fn get_trends(
    state: State<'_, AppState>,
    query: TrendsQuery,
) -> Result<TrendsReport, IpcError> {
    run_storage(&state, move |s| Ok(s.query_trends(&query)?)).await
}

#[tauri::command]
pub async fn get_monthly(
    state: State<'_, AppState>,
    query: MonthlyQuery,
) -> Result<MonthlyReport, IpcError> {
    run_storage(&state, move |s| Ok(s.query_monthly(&query)?)).await
}

#[tauri::command]
pub async fn get_models_pricing(
    state: State<'_, AppState>,
    filter: AnalyticsFilter,
) -> Result<ModelStatsReport, IpcError> {
    run_storage(&state, move |s| Ok(s.query_models_pricing(&filter)?)).await
}

#[tauri::command]
pub async fn upsert_model_pricing_override(
    state: State<'_, AppState>,
    mut entry: ModelPricingEntry,
    recompute_history: bool,
) -> Result<usize, IpcError> {
    entry.is_user_override = true;
    let updated = run_storage(&state, move |s| {
        s.upsert_model_pricing(&entry)?;
        if recompute_history {
            Ok(s.recompute_all_costs_and_rollups()?)
        } else {
            Ok(0)
        }
    })
    .await?;
    if recompute_history {
        state.sync_client.notify_local_change();
    }
    Ok(updated)
}

#[tauri::command]
pub async fn delete_model_pricing_override(
    state: State<'_, AppState>,
    model_pattern: String,
    recompute_history: bool,
) -> Result<usize, IpcError> {
    let updated = run_storage(&state, move |s| {
        s.delete_model_pricing_override(&model_pattern)?;
        if recompute_history {
            Ok(s.recompute_all_costs_and_rollups()?)
        } else {
            Ok(0)
        }
    })
    .await?;
    if recompute_history {
        state.sync_client.notify_local_change();
    }
    Ok(updated)
}

#[tauri::command]
pub async fn recompute_all_costs(state: State<'_, AppState>) -> Result<usize, IpcError> {
    let updated = run_storage(&state, |s| Ok(s.recompute_all_costs_and_rollups()?)).await?;
    state.sync_client.notify_local_change();
    Ok(updated)
}

#[tauri::command]
pub async fn sync_pricing_and_rate(
    app: AppHandle,
    state: State<'_, AppState>,
    force: bool,
) -> Result<CatalogSyncResult, IpcError> {
    state
        .run_catalog_sync(&app, force)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
pub async fn get_subscriptions(
    state: State<'_, AppState>,
) -> Result<Vec<SubscriptionPlanStatus>, IpcError> {
    let now_ms = Utc::now().timestamp_millis();
    run_storage(&state, move |s| Ok(s.query_subscriptions(now_ms)?)).await
}

#[tauri::command]
pub async fn upsert_subscription_plan(
    state: State<'_, AppState>,
    plan: SubscriptionPlan,
) -> Result<(), IpcError> {
    run_storage(&state, move |s| Ok(s.upsert_subscription_plan(&plan)?)).await?;
    state.sync_client.notify_local_change();
    Ok(())
}

#[tauri::command]
pub async fn set_subscription_plan_enabled(
    state: State<'_, AppState>,
    plan_id: String,
    enabled: bool,
) -> Result<(), IpcError> {
    run_storage(&state, move |s| {
        Ok(s.set_subscription_plan_enabled(&plan_id, enabled)?)
    })
    .await?;
    state.sync_client.notify_local_change();
    Ok(())
}

#[tauri::command]
pub async fn delete_subscription_plan(
    state: State<'_, AppState>,
    plan_id: String,
) -> Result<(), IpcError> {
    run_storage(&state, move |s| Ok(s.delete_subscription_plan(&plan_id)?)).await?;
    state.sync_client.notify_local_change();
    Ok(())
}

#[tauri::command]
pub async fn get_subscription_templates(
    state: State<'_, AppState>,
) -> Result<Vec<SubscriptionPlanTemplate>, IpcError> {
    let now_ms = Utc::now().timestamp_millis();
    run_storage(&state, move |s| Ok(s.query_subscription_templates(now_ms)?)).await
}

#[tauri::command]
pub async fn get_observed_rate_limits(
    state: State<'_, AppState>,
) -> Result<Vec<ObservedRateLimitWindow>, IpcError> {
    run_storage(&state, |s| Ok(s.list_observed_rate_limits()?)).await
}

#[tauri::command]
pub async fn get_speed_latency(
    state: State<'_, AppState>,
    filter: AnalyticsFilter,
) -> Result<SpeedLatencyReport, IpcError> {
    run_storage(&state, move |s| Ok(s.query_speed_latency(&filter)?)).await
}

#[tauri::command]
pub async fn get_tray_summary(
    state: State<'_, AppState>,
    tz_offset_minutes: i32,
) -> Result<TraySummary, IpcError> {
    let now_ms = Utc::now().timestamp_millis();
    run_storage(&state, move |s| {
        Ok(s.query_tray_summary(now_ms, tz_offset_minutes)?)
    })
    .await
}

#[tauri::command]
pub async fn get_provider_configs(
    state: State<'_, AppState>,
) -> Result<Vec<ProviderConfig>, IpcError> {
    let now_ms = Utc::now().timestamp_millis();
    run_storage(&state, move |s| {
        Ok(sanitize_provider_configs_auth_pause(
            s,
            s.list_provider_configs()?,
            now_ms,
        ))
    })
    .await
}

#[tauri::command]
pub async fn update_provider_config(
    state: State<'_, AppState>,
    config: ProviderConfig,
) -> Result<(), IpcError> {
    run_storage(&state, move |s| Ok(s.upsert_provider_config(&config)?)).await
}

#[tauri::command]
pub async fn get_ingestion_cursors(
    state: State<'_, AppState>,
) -> Result<Vec<IngestionCursor>, IpcError> {
    run_storage(&state, |s| Ok(s.list_cursors()?)).await
}

#[tauri::command]
pub async fn trigger_scan_now(state: State<'_, AppState>) -> Result<ScanReport, IpcError> {
    let coord = state.coordinator.clone();
    let report = tauri::async_runtime::spawn_blocking(move || coord.scan_now())
        .await
        .map_err(|e| IpcError::new("TASK_JOIN_ERROR", e.to_string()))?
        .map_err(IpcError::from)?;
    if report.events_inserted > 0 || report.rate_limits_updated > 0 {
        state.sync_client.notify_local_change();
    }
    Ok(report)
}

#[tauri::command]
pub async fn set_provider_api_key(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: String,
    api_key: String,
    verify_immediately: Option<bool>,
) -> Result<(), IpcError> {
    let credentials = Arc::clone(&state.credentials);
    let storage = state.storage.clone();
    let pid = provider_id.trim().to_ascii_lowercase();
    let key_owned = api_key.clone();
    let key_epoch = run_blocking(move || {
        credentials.set_api_key(&pid, &key_owned)?;
        storage.set_provider_has_credential(&pid, true)?;
        storage.reset_auto_subscription_dismissal(&pid)?;
        storage.set_cli_auth_paused_reason(&pid, None)?;
        Ok(bump_provider_auth_epoch(&pid))
    })
    .await?;

    let normalized_pid = provider_id.trim().to_ascii_lowercase();
    let mut verify_err: Option<IpcError> = None;
    if activity_refresh_kind(&normalized_pid) == Some(QuotaRefreshKind::OfficialApiKey) {
        match collect_provider_balance_force(
            &state.storage,
            &normalized_pid,
            state.credentials.as_ref(),
        )
        .await
        {
            Ok(outcome) => {
                if current_provider_auth_epoch(&normalized_pid) == key_epoch {
                    let _ = state.storage.set_provider_sync_status(
                        &normalized_pid,
                        Some(outcome.snapshot.fetched_at_ms),
                        None,
                    );
                    if outcome.rate_limits_updated > 0
                        || !outcome.snapshot.currency.eq_ignore_ascii_case("QUOTA")
                    {
                        state.sync_client.notify_local_change();
                    }
                } else if verify_immediately.unwrap_or(false) {
                    verify_err = Some(IpcError::new(
                        "AUTH_VERIFICATION_SUPERSEDED",
                        "密钥状态已更新，请重新验证",
                    ));
                }
            }
            Err(err) => {
                if current_provider_auth_epoch(&normalized_pid) == key_epoch {
                    let _ = state.storage.set_provider_sync_status(
                        &normalized_pid,
                        None,
                        Some(&err.to_string()),
                    );
                    if verify_immediately.unwrap_or(false) {
                        verify_err = Some(IpcError::from(err));
                    }
                } else if verify_immediately.unwrap_or(false) {
                    verify_err = Some(IpcError::new(
                        "AUTH_VERIFICATION_SUPERSEDED",
                        "密钥状态已更新，请重新验证",
                    ));
                }
            }
        }
    }

    let _ = app.emit("usage-updated", &normalized_pid);
    if let Some(err) = verify_err {
        return Err(err);
    }
    Ok(())
}

#[tauri::command]
pub async fn delete_provider_api_key(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: String,
) -> Result<(), IpcError> {
    let credentials = Arc::clone(&state.credentials);
    let storage = state.storage.clone();
    let pid = provider_id.trim().to_ascii_lowercase();
    let emit_pid = pid.clone();
    run_blocking(move || {
        credentials.delete_api_key(&pid)?;
        storage.set_provider_has_credential(&pid, false)?;
        storage.clear_provider_api_artifacts(&pid)?;
        let _ = storage.set_cli_auth_paused_reason(&pid, None);
        let _ = storage.set_provider_sync_status(&pid, None, None);
        bump_provider_auth_epoch(&pid);
        Ok(())
    })
    .await?;
    let _ = app.emit("usage-updated", &emit_pid);
    state.sync_client.notify_local_change();
    Ok(())
}

#[tauri::command]
pub async fn reconcile_provider_official_api(
    state: State<'_, AppState>,
    provider_id: String,
    lookback_days: i64,
) -> Result<OfficialApiReconcileResult, IpcError> {
    reconcile_official_usage_api(&provider_id, state.credentials.as_ref(), lookback_days)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
pub async fn get_preferences(state: State<'_, AppState>) -> Result<AppPreferences, IpcError> {
    run_storage(&state, |s| Ok(s.get_preferences()?)).await
}

#[tauri::command]
pub async fn update_preferences(
    app: AppHandle,
    state: State<'_, AppState>,
    prefs: AppPreferences,
) -> Result<AppPreferences, IpcError> {
    let to_save = prefs.clone();
    let (previous_theme, previous_device_name) = run_storage(&state, move |s| {
        let previous = s.get_preferences().ok();
        let prev_theme = previous.as_ref().map(|p| p.theme.clone());
        let prev_name = previous.map(|p| p.device_display_name);
        s.update_preferences(&to_save)?;
        Ok((prev_theme, prev_name))
    })
    .await?;

    if let Err(err) = state
        .sync_otlp_listener_async(prefs.otlp_enabled, prefs.otlp_port)
        .await
    {
        return Err(IpcError::new("OTLP_ERROR", err));
    }

    let autolaunch = app.autolaunch();
    let autostart_res = if prefs.launch_at_startup {
        autolaunch.enable()
    } else {
        autolaunch.disable()
    };
    if let Err(err) = autostart_res {
        tracing::warn!("Autostart update warning: {err}");
    }

    let updated = run_storage(&state, |s| Ok(s.get_preferences()?)).await?;
    if previous_device_name.as_deref() != Some(updated.device_display_name.as_str()) {
        state.sync_client.notify_force_push();
    } else {
        state.sync_client.notify_local_change();
    }
    // Re-applying an unchanged native theme repaints every window on Windows
    // (a visible black flash), so only push it when the theme actually changed.
    if previous_theme.as_deref() != Some(updated.theme.as_str()) {
        apply_theme_to_app(&app, &updated.theme);
    }
    set_floating_window_visible(&app, updated.floating_window_enabled);
    let _ = app.emit("preferences-updated", &updated);
    Ok(updated)
}

#[tauri::command]
pub async fn import_background_image(
    app: AppHandle,
    state: State<'_, AppState>,
    source_path: String,
) -> Result<String, IpcError> {
    let storage = state.storage.clone();
    let bg_dir = managed_backgrounds_dir(&state);
    let (filename, updated) = run_blocking(move || {
        import_background_image_blocking(&storage, &bg_dir, &source_path)
    })
    .await?;
    let _ = app.emit("preferences-updated", &updated);
    Ok(filename)
}

fn import_background_image_blocking(
    storage: &Storage,
    bg_dir: &Path,
    source_path: &str,
) -> Result<(String, AppPreferences), IpcError> {
    let trimmed = source_path.trim();
    if trimmed.is_empty() {
        return Err(IpcError::new(
            "INVALID_PATH",
            "Source image path cannot be empty.",
        ));
    }

    let src = PathBuf::from(trimmed);
    let meta = std::fs::metadata(&src).map_err(|e| {
        IpcError::new(
            "BG_IO_ERROR",
            format!("Failed to inspect selected image: {e}"),
        )
    })?;
    if !meta.is_file() {
        return Err(IpcError::new(
            "INVALID_PATH",
            "Selected background path is not a file.",
        ));
    }
    if meta.len() == 0 || meta.len() > MAX_BG_IMAGE_BYTES {
        return Err(IpcError::new(
            "INVALID_IMAGE_SIZE",
            "Background image size must be between 1 byte and 15 MiB.",
        ));
    }

    let bytes = std::fs::read(&src).map_err(|e| {
        IpcError::new("BG_IO_ERROR", format!("Failed to read background image: {e}"))
    })?;
    if bytes.is_empty() || (bytes.len() as u64) > MAX_BG_IMAGE_BYTES {
        return Err(IpcError::new(
            "INVALID_IMAGE_SIZE",
            "Background image size must be between 1 byte and 15 MiB.",
        ));
    }

    let (ext, _mime) = detect_image_format(&bytes).ok_or_else(|| {
        IpcError::new(
            "UNSUPPORTED_IMAGE_FORMAT",
            "Supported background image formats: PNG, JPEG, WEBP, GIF, BMP.",
        )
    })?;

    std::fs::create_dir_all(bg_dir).map_err(|e| {
        IpcError::new(
            "BG_IO_ERROR",
            format!("Failed to create backgrounds directory: {e}"),
        )
    })?;

    let filename = format!("wallpaper_{}.{}", Utc::now().timestamp_millis(), ext);
    let dest_path = bg_dir.join(&filename);
    std::fs::write(&dest_path, &bytes).map_err(|e| {
        IpcError::new(
            "BG_IO_ERROR",
            format!("Failed to save background image copy: {e}"),
        )
    })?;

    cleanup_backgrounds_dir(bg_dir, Some(&filename));

    let mut prefs = storage.get_preferences()?;
    prefs.bg_mode = "image".to_string();
    prefs.bg_image_path = Some(filename.clone());
    storage.update_preferences(&prefs)?;

    let updated = storage.get_preferences()?;
    Ok((filename, updated))
}

#[tauri::command]
pub async fn clear_background_image(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), IpcError> {
    let storage = state.storage.clone();
    let bg_dir = managed_backgrounds_dir(&state);
    let updated = run_blocking(move || {
        cleanup_backgrounds_dir(&bg_dir, None);

        let mut prefs = storage.get_preferences()?;
        prefs.bg_image_path = None;
        if prefs.bg_mode == "image" {
            prefs.bg_mode = "none".to_string();
        }
        storage.update_preferences(&prefs)?;
        Ok(storage.get_preferences()?)
    })
    .await?;
    let _ = app.emit("preferences-updated", &updated);
    Ok(())
}

#[tauri::command]
pub async fn get_background_image_data_url(
    state: State<'_, AppState>,
) -> Result<Option<String>, IpcError> {
    let storage = state.storage.clone();
    let bg_dir = managed_backgrounds_dir(&state);
    run_blocking(move || background_image_data_url_blocking(&storage, &bg_dir)).await
}

fn background_image_data_url_blocking(
    storage: &Storage,
    bg_dir: &Path,
) -> Result<Option<String>, IpcError> {
    let prefs = storage.get_preferences()?;
    let Some(filename) = prefs
        .bg_image_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };

    if !is_valid_managed_filename(filename) {
        return Err(IpcError::new(
            "INVALID_PATH",
            "Invalid managed background image filename.",
        ));
    }

    let full_path = bg_dir.join(filename);
    let bytes = match std::fs::read(&full_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(IpcError::new(
                "BG_IO_ERROR",
                format!("Failed to read background image: {e}"),
            ))
        }
    };

    if bytes.is_empty() || (bytes.len() as u64) > MAX_BG_IMAGE_BYTES {
        return Ok(None);
    }
    let Some((_, mime)) = detect_image_format(&bytes) else {
        return Ok(None);
    };

    Ok(Some(format!(
        "data:{mime};base64,{}",
        encode_base64(&bytes)
    )))
}

#[tauri::command]
pub async fn export_monthly_report(
    state: State<'_, AppState>,
    query: MonthlyQuery,
    format: String,
    save_path: Option<String>,
) -> Result<ExportReportResult, IpcError> {
    run_storage(&state, move |s| {
        export_monthly_report_blocking(s, &query, &format, save_path)
    })
    .await
}

fn export_monthly_report_blocking(
    storage: &Storage,
    query: &MonthlyQuery,
    format: &str,
    save_path: Option<String>,
) -> Result<ExportReportResult, IpcError> {
    let report = storage.query_monthly(query)?;
    let content = if format.eq_ignore_ascii_case("json") {
        export_monthly_json(&report)?
    } else {
        export_monthly_csv(&report)
    };

    let bytes = content.len();
    if let Some(ref target) = save_path {
        std::fs::write(target, content.as_bytes())
            .map_err(|e| IpcError::new("EXPORT_IO_ERROR", format!("Failed to write export: {e}")))?;
    }

    Ok(ExportReportResult {
        path: save_path,
        content,
        bytes,
    })
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const MAX_SHARE_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Writes the share-receipt PNG rendered by the frontend to a user-chosen path.
#[tauri::command]
pub async fn save_share_image(save_path: String, bytes: Vec<u8>) -> Result<u64, IpcError> {
    run_blocking(move || save_share_image_blocking(Path::new(&save_path), &bytes)).await
}

fn save_share_image_blocking(target: &Path, bytes: &[u8]) -> Result<u64, IpcError> {
    let is_png = target
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
    if !is_png {
        return Err(IpcError::new("VALIDATION_ERROR", "请保存为 .png 文件"));
    }
    if bytes.len() > MAX_SHARE_IMAGE_BYTES || !bytes.starts_with(&PNG_SIGNATURE) {
        return Err(IpcError::new("VALIDATION_ERROR", "图片数据无效"));
    }
    std::fs::write(target, bytes)
        .map_err(|e| IpcError::new("EXPORT_IO_ERROR", format!("保存图片失败: {e}")))?;
    Ok(bytes.len() as u64)
}

#[tauri::command]
pub async fn preview_sync_envelope_v1(
    state: State<'_, AppState>,
    since_watermark_ms: i64,
) -> Result<SyncEnvelopeV1, IpcError> {
    let now_ms = Utc::now().timestamp_millis();
    run_storage(&state, move |s| {
        Ok(s.build_sync_envelope_v1(since_watermark_ms, now_ms)?)
    })
    .await
}

#[tauri::command]
pub async fn list_custom_provider_rules(
    state: State<'_, AppState>,
) -> Result<Vec<CustomProviderRule>, IpcError> {
    run_storage(&state, |s| Ok(s.list_custom_provider_rules()?)).await
}

#[tauri::command]
pub async fn upsert_custom_provider_rule(
    state: State<'_, AppState>,
    rule: CustomProviderRule,
) -> Result<Vec<CustomProviderRule>, IpcError> {
    run_storage(&state, move |s| {
        s.upsert_custom_provider_rule(&rule)?;
        Ok(s.list_custom_provider_rules()?)
    })
    .await
}

#[tauri::command]
pub async fn delete_custom_provider_rule(
    state: State<'_, AppState>,
    rule_id: String,
) -> Result<Vec<CustomProviderRule>, IpcError> {
    run_storage(&state, move |s| {
        s.delete_custom_provider_rule(&rule_id)?;
        Ok(s.list_custom_provider_rules()?)
    })
    .await
}

#[tauri::command]
pub async fn test_custom_provider_sample_line(
    state: State<'_, AppState>,
    rule: CustomProviderRule,
    sample_line: String,
) -> Result<CustomRuleTestResult, IpcError> {
    run_storage(&state, move |s| {
        let catalog = s.list_model_pricing()?;
        Ok(test_custom_rule_line(&rule, &sample_line, &catalog))
    })
    .await
}

#[tauri::command]
pub async fn get_provider_balances(
    state: State<'_, AppState>,
) -> Result<Vec<ProviderBalanceSnapshot>, IpcError> {
    run_storage(&state, |s| Ok(s.list_provider_balances()?)).await
}

#[tauri::command]
pub async fn get_payg_accounts(
    state: State<'_, AppState>,
    tz_offset_minutes: Option<i32>,
) -> Result<Vec<PaygAccountStatus>, IpcError> {
    let now_ms = Utc::now().timestamp_millis();
    let tz = tz_offset_minutes.unwrap_or(480);
    run_storage(&state, move |s| Ok(s.query_payg_accounts(now_ms, tz)?)).await
}

#[tauri::command]
pub async fn upsert_payg_account(
    app: AppHandle,
    state: State<'_, AppState>,
    account: PaygAccount,
) -> Result<(), IpcError> {
    let account_id = account.account_id.clone();
    run_storage(&state, move |s| Ok(s.upsert_payg_account(&account)?)).await?;
    state.sync_client.notify_local_change();
    let _ = app.emit("usage-updated", &account_id);
    Ok(())
}

#[tauri::command]
pub async fn delete_payg_account(
    app: AppHandle,
    state: State<'_, AppState>,
    account_id: String,
) -> Result<(), IpcError> {
    let id = account_id.clone();
    run_storage(&state, move |s| Ok(s.delete_payg_account(&id)?)).await?;
    state.sync_client.notify_local_change();
    let _ = app.emit("usage-updated", &account_id);
    Ok(())
}

#[tauri::command]
pub async fn refresh_provider_balance(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: String,
) -> Result<BalanceRefreshOutcome, IpcError> {
    let normalized_provider = provider_id.trim().to_ascii_lowercase();
    if normalized_provider == "antigravity" || normalized_provider == "claude_code" {
        let _ = state
            .storage
            .reset_auto_subscription_dismissal(&normalized_provider);
    }
    if normalized_provider == "claude_code" {
        // Explicit user sync re-checks the subscription tier instead of reusing the 6h cache.
        tokvane_collectors::providers::claude_cli::invalidate_claude_auth_cache();
    }
    if normalized_provider == "antigravity" {
        // Explicit user sync retries immediately instead of waiting out the failure backoff.
        tokvane_collectors::providers::antigravity::reset_agy_probe_backoff();
    }

    let previous_auth_pause = state
        .storage
        .get_cli_auth_paused_reason(&normalized_provider)
        .ok()
        .flatten();
    let was_auth_paused = previous_auth_pause.is_some();
    let _ = state
        .storage
        .set_cli_auth_paused_reason(&normalized_provider, None);
    let req_epoch = bump_provider_auth_epoch(&normalized_provider);

    let refresh_res = if was_auth_paused {
        collect_provider_balance_force(
            &state.storage,
            &normalized_provider,
            state.credentials.as_ref(),
        )
        .await
    } else {
        collect_provider_balance(
            &state.storage,
            &normalized_provider,
            state.credentials.as_ref(),
        )
        .await
    };

    let outcome = match refresh_res {
        Ok(out) => out,
        Err(err) => {
            if current_provider_auth_epoch(&normalized_provider) == req_epoch {
                let msg = err.to_string();
                if is_cli_auth_pause_error(&normalized_provider, &msg) {
                    let _ = app.emit("usage-updated", "cli_auth_paused");
                } else if !matches!(err, CollectorError::Credential(_)) {
                    if let Some(prev) = previous_auth_pause
                        .as_deref()
                        .filter(|p| is_cli_auth_pause_error(&normalized_provider, p))
                    {
                        let _ = state
                            .storage
                            .set_cli_auth_paused_reason(&normalized_provider, Some(prev));
                    }
                }
            }
            return Err(IpcError::from(err));
        }
    };
    if !outcome.from_cache && current_provider_auth_epoch(&normalized_provider) == req_epoch {
        let _ = state.storage.set_provider_sync_status(
            &normalized_provider,
            Some(outcome.snapshot.fetched_at_ms),
            None,
        );
        let _ = app.emit("usage-updated", &outcome);
        if outcome.rate_limits_updated > 0
            || !outcome.snapshot.currency.eq_ignore_ascii_case("QUOTA")
        {
            state.sync_client.notify_local_change();
        }
    }
    Ok(outcome)
}

/// Opens the provider's official CLI login flow in a system terminal.
///
/// Async so the SQLite write and CLI binary lookup run on the blocking pool rather than the main
/// (UI) thread that synchronous commands are dispatched on.
#[tauri::command]
pub async fn launch_provider_cli_login(
    state: State<'_, AppState>,
    provider_id: String,
) -> Result<String, IpcError> {
    let storage = state.storage.clone();
    run_blocking(move || launch_provider_cli_login_blocking(&storage, &provider_id)).await
}

fn validate_cli_binary_path(program: &str) -> Result<(), IpcError> {
    if program.trim().is_empty() || program.chars().any(|c| c.is_control()) {
        return Err(IpcError::new(
            "CLI_LOGIN_UNAVAILABLE",
            "CLI 启动路径格式无效",
        ));
    }
    Ok(())
}

#[allow(dead_code)]
fn validate_windows_cmd_shim_path(program: &str) -> Result<(), IpcError> {
    validate_cli_binary_path(program)?;
    if program
        .chars()
        .any(|c| matches!(c, '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"' | ';' | '`'))
    {
        return Err(IpcError::new(
            "CLI_LOGIN_UNAVAILABLE",
            "CLI 启动路径包含不允许的脚本字符",
        ));
    }
    Ok(())
}

#[allow(dead_code)]
fn format_macos_terminal_command(program: &str, cli_args: &[&str]) -> String {
    let quoted_prog = format!("'{}'", program.replace('\'', "'\\''"));
    if cli_args.is_empty() {
        quoted_prog
    } else {
        let quoted_args: Vec<String> = cli_args
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "'\\''")))
            .collect();
        format!("{quoted_prog} {}", quoted_args.join(" "))
    }
}

fn launch_provider_cli_login_blocking(
    storage: &Storage,
    provider_id: &str,
) -> Result<String, IpcError> {
    let trimmed = provider_id.trim().to_ascii_lowercase();
    let _ = storage.reset_auto_subscription_dismissal(&trimmed);

    let (program, cli_args): (String, Vec<&'static str>) = match trimmed.as_str() {
        "antigravity" => {
            let bin = tokvane_collectors::providers::antigravity::resolve_agy_cli_binary()
                .map(|p| p.to_string_lossy().into_owned())
                .ok_or_else(|| {
                    IpcError::new(
                        "CLI_LOGIN_UNAVAILABLE",
                        tokvane_collectors::providers::antigravity::AGY_CLI_MISSING_MESSAGE,
                    )
                })?;
            tokvane_collectors::providers::antigravity::reset_agy_probe_backoff();
            let _ = storage.set_cli_auth_paused_reason("antigravity", None);
            (bin, Vec::new())
        }
        "codex" => {
            let bin = tokvane_collectors::providers::codex::resolve_codex_cli_binary()
                .map(|p| p.to_string_lossy().into_owned())
                .ok_or_else(|| {
                    IpcError::new("CLI_LOGIN_UNAVAILABLE", "请先安装官方 Codex CLI（codex）")
                })?;
            let _ = storage.set_cli_auth_paused_reason("codex", None);
            (bin, vec!["login"])
        }
        "claude_code" => {
            let bin = tokvane_collectors::providers::claude_cli::resolve_claude_cli_binary()
                .map(|p| p.to_string_lossy().into_owned())
                .ok_or_else(|| {
                    IpcError::new("CLI_LOGIN_UNAVAILABLE", "请先安装官方 Claude Code CLI（claude）")
                })?;
            tokvane_collectors::providers::claude_cli::invalidate_claude_auth_cache();
            let _ = storage.set_cli_auth_paused_reason("claude_code", None);
            (bin, vec!["auth", "login", "--claudeai"])
        }
        _ => {
            return Err(IpcError::new(
                "UNSUPPORTED_LOGIN",
                "该提供商请使用 API 密钥方式接入",
            ))
        }
    };

    validate_cli_binary_path(&program)?;
    bump_provider_auth_epoch(&trimmed);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

        let is_cmd_shim = Path::new(&program)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));

        let mut cmd = if is_cmd_shim {
            validate_windows_cmd_shim_path(&program)?;
            let mut c = std::process::Command::new("cmd.exe");
            c.args(["/d", "/c", &program]).args(&cli_args);
            c
        } else {
            let mut c = std::process::Command::new(&program);
            c.args(&cli_args);
            c
        };
        cmd.creation_flags(CREATE_NEW_CONSOLE).spawn().map_err(|e| {
            IpcError::new(
                "CLI_LOGIN_SPAWN_ERROR",
                format!("启动系统终端登录窗口失败: {e}"),
            )
        })?;
    }

    #[cfg(target_os = "macos")]
    {
        let full_cmd = format_macos_terminal_command(&program, &cli_args);
        let escaped = full_cmd.replace('\\', "\\\\").replace('"', "\\\"");
        let osa_script = format!("tell application \"Terminal\" to do script \"{escaped}\"");
        std::process::Command::new("osascript")
            .args(["-e", &osa_script])
            .spawn()
            .map_err(|e| {
                IpcError::new(
                    "CLI_LOGIN_SPAWN_ERROR",
                    format!("启动系统终端登录窗口失败: {e}"),
                )
            })?;
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let mut cmd = std::process::Command::new("x-terminal-emulator");
        cmd.arg("-e").arg(&program);
        for arg in &cli_args {
            cmd.arg(arg);
        }
        cmd.spawn().map_err(|e| {
            IpcError::new(
                "CLI_LOGIN_SPAWN_ERROR",
                format!("启动系统终端登录窗口失败: {e}"),
            )
        })?;
    }

    Ok("已在系统终端打开登录窗口，完成授权后点击同步即可".to_string())
}

#[tauri::command]
pub async fn start_provider_cli_login(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: String,
) -> Result<CliLoginSessionStatus, IpcError> {
    let manager = Arc::clone(&state.cli_login_manager);
    let pid = provider_id.trim().to_ascii_lowercase();
    let pid_spawn = pid.clone();
    let status =
        run_blocking(move || manager.start_session(&pid_spawn).map_err(IpcError::from)).await?;
    if status.state == CliLoginSessionState::Succeeded {
        finalize_provider_login_success(&app, &state, &pid).await;
    }
    Ok(status)
}

#[tauri::command]
pub async fn poll_provider_cli_login(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: String,
    session_id: String,
) -> Result<CliLoginSessionStatus, IpcError> {
    let manager = Arc::clone(&state.cli_login_manager);
    let pid = provider_id.trim().to_ascii_lowercase();
    let pid_poll = pid.clone();
    let status = run_blocking(move || {
        manager
            .poll_session(&pid_poll, &session_id)
            .map_err(IpcError::from)
    })
    .await?;
    if status.state == CliLoginSessionState::Succeeded {
        finalize_provider_login_success(&app, &state, &pid).await;
    }
    Ok(status)
}

#[tauri::command]
pub async fn submit_provider_cli_login_code(
    app: AppHandle,
    state: State<'_, AppState>,
    provider_id: String,
    session_id: String,
    code: String,
) -> Result<CliLoginSessionStatus, IpcError> {
    let manager = Arc::clone(&state.cli_login_manager);
    let pid = provider_id.trim().to_ascii_lowercase();
    let pid_submit = pid.clone();
    let status = run_blocking(move || {
        manager
            .submit_code(&pid_submit, &session_id, &code)
            .map_err(IpcError::from)
    })
    .await?;
    if status.state == CliLoginSessionState::Succeeded {
        finalize_provider_login_success(&app, &state, &pid).await;
    }
    Ok(status)
}

#[tauri::command]
pub async fn open_provider_cli_login_url(
    state: State<'_, AppState>,
    provider_id: String,
) -> Result<String, IpcError> {
    let manager = Arc::clone(&state.cli_login_manager);
    let pid = provider_id.trim().to_ascii_lowercase();
    run_blocking(move || manager.open_active_url(&pid).map_err(IpcError::from)).await
}

#[tauri::command]
pub async fn cancel_provider_cli_login(
    state: State<'_, AppState>,
    provider_id: Option<String>,
) -> Result<(), IpcError> {
    let manager = Arc::clone(&state.cli_login_manager);
    run_blocking(move || {
        manager.cancel(provider_id.as_deref());
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn check_codex_cli_auth(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, IpcError> {
    let req_epoch = bump_provider_auth_epoch("codex");
    match tokvane_collectors::providers::codex::check_codex_cli_auth_status().await {
        Ok(Some(true)) => {
            if current_provider_auth_epoch("codex") == req_epoch {
                let _ = state.storage.set_cli_auth_paused_reason("codex", None);
                let _ = state.storage.set_provider_sync_status("codex", None, None);
                let _ = app.emit("usage-updated", "codex_auth_checked");
            }
            Ok(true)
        }
        Ok(Some(false)) => {
            let reason = "Codex CLI 登录已失效，请在应用内重新登录并完成授权";
            if current_provider_auth_epoch("codex") == req_epoch {
                let _ = state
                    .storage
                    .set_cli_auth_paused_reason("codex", Some(reason));
                let _ = state
                    .storage
                    .set_provider_sync_status("codex", None, Some(reason));
                let _ = app.emit("usage-updated", "cli_auth_paused");
            }
            Err(IpcError::new("COLLECTOR_ERROR", reason))
        }
        Ok(None) => Ok(false),
        Err(err) => Err(IpcError::from(err)),
    }
}

async fn finalize_provider_login_success(
    app: &AppHandle,
    state: &State<'_, AppState>,
    provider_id: &str,
) {
    let pid = provider_id.trim().to_ascii_lowercase();
    if pid == "antigravity" {
        tokvane_collectors::providers::antigravity::reset_agy_probe_backoff();
    } else if pid == "claude_code" {
        tokvane_collectors::providers::claude_cli::invalidate_claude_auth_cache();
    }

    let storage = state.storage.clone();
    let pid_clear = pid.clone();
    let login_epoch = run_blocking(move || {
        let _ = storage.reset_auto_subscription_dismissal(&pid_clear);
        let _ = storage.set_cli_auth_paused_reason(&pid_clear, None);
        let _ = storage.set_provider_sync_status(&pid_clear, None, None);
        Ok(bump_provider_auth_epoch(&pid_clear))
    })
    .await
    .unwrap_or_else(|_| bump_provider_auth_epoch(&pid));

    if pid == "antigravity" || pid == "claude_code" {
        match collect_provider_balance_force(&state.storage, &pid, state.credentials.as_ref()).await
        {
            Ok(outcome) => {
                if current_provider_auth_epoch(&pid) == login_epoch {
                    let _ = state.storage.set_provider_sync_status(
                        &pid,
                        Some(outcome.snapshot.fetched_at_ms),
                        None,
                    );
                    state.sync_client.notify_local_change();
                }
            }
            Err(err) => {
                tracing::debug!("Post-login {pid} balance refresh warning: {err}");
            }
        }
    } else if pid == "codex" {
        let coord = state.coordinator.clone();
        if let Ok(report) = run_blocking(move || coord.scan_now().map_err(IpcError::from)).await
        {
            if report.events_inserted > 0 || report.rate_limits_updated > 0 {
                state.sync_client.notify_local_change();
            }
        }
    }

    let _ = app.emit("usage-updated", format!("{pid}_login_succeeded"));
}

#[tauri::command]
pub async fn list_devices(state: State<'_, AppState>) -> Result<Vec<DeviceRecord>, IpcError> {
    run_storage(&state, |s| Ok(s.list_devices()?)).await
}

#[tauri::command]
pub async fn get_sync_status(state: State<'_, AppState>) -> Result<SyncStatusView, IpcError> {
    let sync_client = state.sync_client.clone();
    run_blocking(move || sync_client.status_view().map_err(IpcError::from)).await
}

fn resolve_missing_e2ee_salt(
    storage: &Storage,
    e2ee_enabled: bool,
) -> Result<Option<String>, IpcError> {
    if !e2ee_enabled {
        return Ok(None);
    }
    let current = storage.get_sync_config_state().map_err(IpcError::from)?;
    if current
        .e2ee_kdf_salt_hex
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        Ok(Some(generate_kdf_salt_hex().map_err(IpcError::from)?))
    } else {
        Ok(None)
    }
}

#[tauri::command]
pub async fn update_sync_config(
    state: State<'_, AppState>,
    enabled: bool,
    worker_url: Option<String>,
    e2ee_enabled: bool,
) -> Result<SyncStatusView, IpcError> {
    let storage = state.storage.clone();
    let sync_client = state.sync_client.clone();
    let guard = sync_client.lock_configuration().await;
    run_blocking(move || {
        let _guard = guard;
        let salt = resolve_missing_e2ee_salt(&storage, e2ee_enabled)?;
        storage
            .update_sync_config_state(
                enabled,
                worker_url.as_deref(),
                e2ee_enabled,
                salt.as_deref(),
            )
            .map_err(IpcError::from)?;
        sync_client.reconfigure();
        sync_client.status_view().map_err(IpcError::from)
    })
    .await
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncPairingBundle {
    pub pairing_uri: String,
    pub pairing_json: String,
    pub worker_url: String,
    pub e2ee_enabled: bool,
    pub includes_passphrase: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CloudSyncProvisionInput {
    pub mode: String,
    pub worker_name: Option<String>,
    pub bearer_token: Option<String>,
    pub e2ee_enabled: bool,
    pub e2ee_passphrase: Option<String>,
    pub cf_api_token: Option<String>,
    pub cf_account_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CloudSyncProvisionResult {
    pub mode: String,
    pub worker_name: String,
    pub worker_url: String,
    pub bearer_token: String,
    pub e2ee_passphrase: Option<String>,
    pub initial_sync_ok: bool,
    pub status: SyncStatusView,
    pub pairing: SyncPairingBundle,
}

#[derive(Debug, Clone, Serialize)]
struct SyncPairingJsonPayload<'a> {
    v: u32,
    url: &'a str,
    token: &'a str,
    e2ee: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<&'a str>,
}

#[tauri::command]
pub async fn save_cloud_sync_setup(
    state: State<'_, AppState>,
    enabled: bool,
    worker_url: Option<String>,
    bearer_token: Option<String>,
    e2ee_enabled: bool,
    e2ee_passphrase: Option<String>,
) -> Result<SyncStatusView, IpcError> {
    let storage = state.storage.clone();
    let credentials = Arc::clone(&state.credentials);
    let sync_client = state.sync_client.clone();
    let guard = sync_client.lock_configuration().await;
    run_blocking(move || {
    let _guard = guard;
    let normalized_url = match worker_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(normalize_worker_url(Some(raw)).map_err(IpcError::from)?),
        None => {
            if enabled {
                return Err(IpcError::new(
                    "VALIDATION_ERROR",
                    "请填写 Worker 服务地址",
                ));
            }
            None
        }
    };

    set_sync_creds(
        credentials.as_ref(),
        bearer_token.as_deref(),
        e2ee_passphrase.as_deref(),
    )
    .map_err(IpcError::from)?;

    let (has_bearer, has_passphrase) =
        has_sync_credentials(credentials.as_ref()).map_err(IpcError::from)?;
    if enabled && !has_bearer {
        return Err(IpcError::new(
            "VALIDATION_ERROR",
            "请填写或生成访问令牌 (SYNC_TOKEN)",
        ));
    }
    if enabled && e2ee_enabled && !has_passphrase {
        return Err(IpcError::new(
            "VALIDATION_ERROR",
            "开启端到端加密时请填写或生成加密口令",
        ));
    }

    let salt = resolve_missing_e2ee_salt(&storage, e2ee_enabled)?;

    storage
        .update_sync_config_state(
            enabled,
            normalized_url.as_deref(),
            e2ee_enabled,
            salt.as_deref(),
        )
        .map_err(IpcError::from)?;
    sync_client.reconfigure();
    sync_client.status_view().map_err(IpcError::from)
    })
    .await
}

fn build_sync_pairing_bundle(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    include_passphrase: bool,
) -> Result<SyncPairingBundle, IpcError> {
    let cfg = storage
        .get_sync_config_state()
        .map_err(IpcError::from)?;
    let worker_url = normalize_worker_url(cfg.worker_url.as_deref()).map_err(|_| {
        IpcError::new("VALIDATION_ERROR", "请先填写并保存 Worker 服务地址")
    })?;
    let bearer_token = credentials
        .get_api_key(SYNC_BEARER_TOKEN_KEY)
        .map_err(IpcError::from)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| IpcError::new("VALIDATION_ERROR", "请先填写或生成访问令牌 (SYNC_TOKEN)"))?;

    let passphrase = if cfg.e2ee_enabled && include_passphrase {
        credentials
            .get_api_key(SYNC_E2EE_PASSPHRASE_KEY)
            .map_err(IpcError::from)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let includes_passphrase = passphrase.is_some();
    let pairing_uri = build_sync_pairing_uri(
        &worker_url,
        &bearer_token,
        cfg.e2ee_enabled,
        passphrase.as_deref(),
    )
    .map_err(IpcError::from)?;

    let pairing_json = serde_json::to_string(&SyncPairingJsonPayload {
        v: 1,
        url: &worker_url,
        token: &bearer_token,
        e2ee: cfg.e2ee_enabled,
        key: passphrase.as_deref(),
    })
    .map_err(|e| IpcError::new("SERIALIZATION_ERROR", e.to_string()))?;

    Ok(SyncPairingBundle {
        pairing_uri,
        pairing_json,
        worker_url,
        e2ee_enabled: cfg.e2ee_enabled,
        includes_passphrase,
    })
}

#[tauri::command]
pub async fn get_sync_pairing_bundle(
    state: State<'_, AppState>,
    include_passphrase: bool,
) -> Result<SyncPairingBundle, IpcError> {
    let storage = state.storage.clone();
    let credentials = Arc::clone(&state.credentials);
    run_blocking(move || {
        build_sync_pairing_bundle(&storage, credentials.as_ref(), include_passphrase)
    })
    .await
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncPairingPreview {
    pub link: String,
    pub worker_host: String,
    /// Set when connecting would move this device away from a different configured Worker.
    pub replaces_worker_host: Option<String>,
    /// Set when this device syncs encrypted now but the link would switch it to plain uploads.
    pub disables_e2ee: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncPairingConnectResult {
    pub status: SyncStatusView,
    pub initial_sync_error: Option<String>,
}

/// Show pairing problems as plain text, without the collector error category prefix.
fn pairing_error(err: CollectorError) -> IpcError {
    match err {
        CollectorError::Compliance(message) => IpcError::new("VALIDATION_ERROR", message),
        other => IpcError::from(other),
    }
}

/// Validate a pairing link copied from another device without changing anything.
/// Reads the system clipboard when `link` is omitted.
#[tauri::command]
pub async fn inspect_sync_pairing_link(
    state: State<'_, AppState>,
    link: Option<String>,
) -> Result<SyncPairingPreview, IpcError> {
    let storage = state.storage.clone();
    run_blocking(move || {
        let link = match link {
            Some(link) => link,
            None => arboard::Clipboard::new()
                .and_then(|mut clipboard| clipboard.get_text())
                .map_err(|err| match err {
                    arboard::Error::ContentNotAvailable => IpcError::new(
                        "CLIPBOARD_EMPTY",
                        "剪贴板中没有配对链接，请先在已同步的设备上复制",
                    ),
                    _ => IpcError::new(
                        "CLIPBOARD_UNAVAILABLE",
                        "无法读取剪贴板，请重试，或将链接粘贴到「连接已有 Worker」的服务地址栏",
                    ),
                })?,
        };
        let pairing = parse_sync_pairing_link(&link).map_err(pairing_error)?;
        let cfg = storage.get_sync_config_state().map_err(IpcError::from)?;
        let disables_e2ee = cfg.enabled && cfg.e2ee_enabled && !pairing.e2ee_enabled;
        let replaces_worker_host = cfg
            .worker_url
            .filter(|current| cfg.enabled && *current != pairing.worker_url)
            .map(|current| worker_url_host(&current));
        Ok(SyncPairingPreview {
            worker_host: pairing.worker_host(),
            replaces_worker_host,
            disables_e2ee,
            link,
        })
    })
    .await
}

/// Connect this device to an existing Worker from a pairing link and run the first sync.
#[tauri::command]
pub async fn connect_sync_pairing_link(
    app: AppHandle,
    state: State<'_, AppState>,
    link: String,
) -> Result<SyncPairingConnectResult, IpcError> {
    let pairing = parse_sync_pairing_link(&link).map_err(pairing_error)?;
    state
        .sync_client
        .connect_pairing(pairing)
        .await
        .map_err(pairing_error)?;
    let initial_sync_error = match state.sync_client.trigger_now().await {
        Ok(report) => {
            let _ = app.emit("usage-updated", &report);
            None
        }
        Err(err) => Some(pairing_error(err).message),
    };
    let sync_client = state.sync_client.clone();
    let status =
        run_blocking(move || sync_client.status_view().map_err(IpcError::from)).await?;
    Ok(SyncPairingConnectResult {
        status,
        initial_sync_error,
    })
}

#[tauri::command]
pub async fn provision_cloud_sync_worker(
    app: AppHandle,
    state: State<'_, AppState>,
    input: CloudSyncProvisionInput,
) -> Result<CloudSyncProvisionResult, IpcError> {
    let req = CloudSyncProvisionRequest {
        mode: input.mode,
        worker_name: input.worker_name,
        bearer_token: input.bearer_token,
        e2ee_enabled: input.e2ee_enabled,
        e2ee_passphrase: input.e2ee_passphrase,
        cf_api_token: input.cf_api_token,
        cf_account_id: input.cf_account_id,
    };
    let progress_app = app.clone();
    let report_progress = move |step: ProvisionStep| {
        let _ = progress_app.emit("cloud-sync-provision-progress", step);
    };
    let artifacts = provision_worker(state.credentials.as_ref(), &req, &report_progress)
        .await
        .map_err(IpcError::from)?;

    {
        let credentials = Arc::clone(&state.credentials);
        let storage = state.storage.clone();
        let sync_client = state.sync_client.clone();
        let bearer_token = artifacts.bearer_token.clone();
        let passphrase = artifacts.e2ee_passphrase.clone();
        let worker_url = artifacts.worker_url.clone();
        let e2ee_enabled = req.e2ee_enabled;
        let guard = sync_client.lock_configuration().await;
        run_blocking(move || {
            let _guard = guard;
            set_sync_creds(credentials.as_ref(), Some(&bearer_token), passphrase.as_deref())
                .map_err(IpcError::from)?;
            let salt = resolve_missing_e2ee_salt(&storage, e2ee_enabled)?;
            storage
                .update_sync_config_state(true, Some(&worker_url), e2ee_enabled, salt.as_deref())
                .map_err(IpcError::from)?;
            storage
                .request_full_rollup_push(Utc::now().timestamp_millis())
                .map_err(IpcError::from)?;
            sync_client.reconfigure();
            Ok(())
        })
        .await?;
    }

    // New workers.dev subdomains can take a moment for global edge routing propagation.
    report_progress(ProvisionStep::InitialSync);
    let mut initial_sync_ok = false;
    for backoff_ms in [0u64, 700, 1400] {
        if backoff_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
        }
        if let Ok(report) = state.sync_client.trigger_now().await {
            initial_sync_ok = true;
            if report.applied_hourly_buckets > 0
                || report.deleted_hourly_buckets > 0
                || report.applied_subscriptions > 0
            {
                let _ = app.emit("usage-updated", &report);
            }
            break;
        }
    }
    if !initial_sync_ok {
        let _ = state
            .storage
            .record_sync_error(None, Utc::now().timestamp_millis());
    }

    let status = state.sync_client.status_view().map_err(IpcError::from)?;
    let pairing = {
        let storage = state.storage.clone();
        let credentials = Arc::clone(&state.credentials);
        let include_passphrase = req.e2ee_enabled;
        run_blocking(move || {
            build_sync_pairing_bundle(&storage, credentials.as_ref(), include_passphrase)
        })
        .await?
    };

    Ok(CloudSyncProvisionResult {
        mode: artifacts.mode,
        worker_name: artifacts.worker_name,
        worker_url: artifacts.worker_url,
        bearer_token: artifacts.bearer_token,
        e2ee_passphrase: artifacts.e2ee_passphrase,
        initial_sync_ok,
        status,
        pairing,
    })
}

#[tauri::command]
pub async fn set_sync_credentials(
    state: State<'_, AppState>,
    bearer_token: Option<String>,
    e2ee_passphrase: Option<String>,
) -> Result<SyncStatusView, IpcError> {
    let credentials = Arc::clone(&state.credentials);
    let sync_client = state.sync_client.clone();
    run_blocking(move || {
        set_sync_creds(
            credentials.as_ref(),
            bearer_token.as_deref(),
            e2ee_passphrase.as_deref(),
        )
        .map_err(IpcError::from)?;
        sync_client.reconfigure();
        sync_client.status_view().map_err(IpcError::from)
    })
    .await
}

#[tauri::command]
pub async fn clear_sync_credentials(
    state: State<'_, AppState>,
) -> Result<SyncStatusView, IpcError> {
    let credentials = Arc::clone(&state.credentials);
    let sync_client = state.sync_client.clone();
    run_blocking(move || {
        clear_sync_creds(credentials.as_ref()).map_err(IpcError::from)?;
        sync_client.reconfigure();
        sync_client.status_view().map_err(IpcError::from)
    })
    .await
}

#[tauri::command]
pub async fn trigger_cloud_sync_now(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<SyncRunReport, IpcError> {
    let report = state
        .sync_client
        .trigger_now()
        .await
        .map_err(IpcError::from)?;
    if report.applied_hourly_buckets > 0
        || report.deleted_hourly_buckets > 0
        || report.applied_subscriptions > 0
    {
        let _ = app.emit("usage-updated", &report);
    }
    Ok(report)
}

#[tauri::command]
pub async fn get_remote_subscription_snapshots(
    state: State<'_, AppState>,
) -> Result<Vec<RemoteSubscriptionSnapshot>, IpcError> {
    run_storage(&state, |s| Ok(s.list_remote_subscription_snapshots()?)).await
}

/// Quotas of accounts that only other devices use, one row per account and window.
#[tauri::command]
pub async fn get_other_account_subscriptions(
    state: State<'_, AppState>,
) -> Result<Vec<MergedSubscriptionSnapshot>, IpcError> {
    run_storage(&state, |s| {
        Ok(s.list_other_account_subscriptions(Utc::now().timestamp_millis())?)
    })
    .await
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceNavigatePayload {
    pub page: Option<String>,
    pub provider_id: Option<String>,
}

#[tauri::command]
pub fn open_main_workspace(
    app: AppHandle,
    page: Option<String>,
    provider_id: Option<String>,
) {
    show_main_window(&app);
    if page.is_some() || provider_id.is_some() {
        let _ = app.emit(
            "navigate-workspace",
            WorkspaceNavigatePayload { page, provider_id },
        );
    }
}

#[tauri::command]
pub fn quit_application(app: AppHandle, state: State<'_, AppState>) {
    state.shutdown_background_services();
    app.exit(0);
}

#[tauri::command]
pub async fn toggle_floating_window(app: AppHandle, visible: Option<bool>) -> bool {
    toggle_floating_window_with(&app, visible)
}

#[tauri::command]
pub async fn get_floating_window_visible(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<bool, IpcError> {
    if app.get_webview_window(FLOATING_MONITOR_LABEL).is_some() {
        // The window may exist hidden (pre-created at startup) or be waiting for
        // its first page load before showing, so report the intended state.
        return Ok(crate::tray::floating_window_wanted());
    }
    run_storage(&state, |s| {
        Ok(s.get_preferences()
            .map(|p| p.floating_window_enabled)
            .unwrap_or(false))
    })
    .await
}

#[tauri::command]
pub fn set_floating_window_compact(
    app: AppHandle,
    compact: bool,
    width: Option<f64>,
    height: Option<f64>,
) {
    resize_floating_window_internal(&app, compact, width, height);
}

#[tauri::command]
pub fn reveal_main_window(app: AppHandle) {
    crate::tray::reveal_main_window_once(&app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_image_save_requires_png_extension_and_signature() {
        let dir = std::env::temp_dir().join(format!("tokenvane-share-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut png = PNG_SIGNATURE.to_vec();
        png.extend_from_slice(b"IHDR-demo");

        let ok_path = dir.join("receipt.PNG");
        let written = save_share_image_blocking(&ok_path, &png).expect("valid png saves");
        assert_eq!(written, png.len() as u64);
        assert_eq!(std::fs::read(&ok_path).expect("read back"), png);

        assert!(save_share_image_blocking(&dir.join("receipt.txt"), &png).is_err());
        assert!(save_share_image_blocking(&dir.join("bad.png"), b"not a png").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn theme_parsing_handles_dark_light_and_system() {
        assert_eq!(parse_tauri_theme("dark"), Some(tauri::Theme::Dark));
        assert_eq!(parse_tauri_theme(" LIGHT "), Some(tauri::Theme::Light));
        assert_eq!(parse_tauri_theme("system"), None);
        assert_eq!(parse_tauri_theme("auto"), None);
    }

    #[test]
    fn theme_canvas_color_maps_light_and_dark() {
        assert_eq!(
            theme_canvas_color("light", None),
            tauri::window::Color(244, 245, 247, 255)
        );
        assert_eq!(
            theme_canvas_color("LIGHT", None),
            tauri::window::Color(244, 245, 247, 255)
        );
        assert_eq!(
            theme_canvas_color("dark", None),
            tauri::window::Color(13, 16, 20, 255)
        );
        assert_eq!(
            theme_canvas_color("system", None),
            tauri::window::Color(13, 16, 20, 255)
        );
    }

    #[test]
    fn managed_filename_validation_blocks_path_traversal() {
        assert!(is_valid_managed_filename("wallpaper_1760000000000.png"));
        assert!(!is_valid_managed_filename(""));
        assert!(!is_valid_managed_filename("../wallpaper.png"));
        assert!(!is_valid_managed_filename("sub/wallpaper.png"));
        assert!(!is_valid_managed_filename("sub\\wallpaper.png"));
        assert!(!is_valid_managed_filename("C:wallpaper.png"));
    }

    #[test]
    fn image_magic_bytes_detect_supported_formats_and_reject_invalid() {
        assert_eq!(
            detect_image_format(b"\x89PNG\r\n\x1a\nxxxx"),
            Some(("png", "image/png"))
        );
        assert_eq!(
            detect_image_format(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(("jpg", "image/jpeg"))
        );
        assert_eq!(
            detect_image_format(b"RIFF\x00\x00\x00\x00WEBP"),
            Some(("webp", "image/webp"))
        );
        assert_eq!(
            detect_image_format(b"GIF89axxx"),
            Some(("gif", "image/gif"))
        );
        assert_eq!(detect_image_format(b"BM\x00\x00"), Some(("bmp", "image/bmp")));
        assert_eq!(detect_image_format(b"<svg></svg>"), None);
    }

    #[test]
    fn base64_encoder_matches_rfc4648_test_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn terminal_login_path_validation_and_quoting_block_shell_metachars() {
        assert!(validate_cli_binary_path("C:\\Program Files\\codex\\codex.exe").is_ok());
        assert!(validate_cli_binary_path("").is_err());
        assert!(validate_cli_binary_path("codex\nwhoami").is_err());

        assert!(validate_windows_cmd_shim_path("C:\\Users\\dev\\AppData\\Roaming\\npm\\claude.cmd").is_ok());
        assert!(validate_windows_cmd_shim_path("C:\\tmp\\evil&whoami.cmd").is_err());
        assert!(validate_windows_cmd_shim_path("C:\\tmp\\evil|calc.cmd").is_err());

        assert_eq!(
            format_macos_terminal_command("/opt/homebrew/bin/codex", &["login"]),
            "'/opt/homebrew/bin/codex' 'login'"
        );
        assert_eq!(
            format_macos_terminal_command("/Applications/O'Reilly/codex", &["login"]),
            "'/Applications/O'\\''Reilly/codex' 'login'"
        );
    }

    #[test]
    fn sanitize_provider_configs_hides_antigravity_cli_auth_pause_while_local_usage_is_active_and_keeps_db_gate() {
        use tokvane_core::domain::{compute_event_id, provider_ids, NormalizedUsageEvent, ProviderBalanceSnapshot};
        const DAY_MS: i64 = 86_400_000;

        let now_ms = 1_797_600_000_000i64;
        let auth_msg = "Compliance or configuration error: Antigravity CLI 登录已失效，请在应用内重新登录并完成授权";
        let claude_auth_msg = "Claude Code 待登录";
        let kimi_auth_msg = "kimi_code 官方接口返回 HTTP 401: invalid_authentication_error";

        let make_event = |provider_id: &str, device_id: &str, ts_ms: i64| NormalizedUsageEvent {
            event_id: compute_event_id(provider_id, "sess-1", &ts_ms.to_string(), ts_ms),
            device_id: device_id.to_string(),
            provider_id: provider_id.to_string(),
            session_id: "sess-1".to_string(),
            project_label: "proj".to_string(),
            model_id: if provider_id == provider_ids::ANTIGRAVITY {
                "gemini-4-carbon".to_string()
            } else {
                "claude-sonnet-4-5".to_string()
            },
            timestamp_ms: ts_ms,
            input_tokens: 1_000,
            output_tokens: 200,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(200.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        };

        // 1. Active local Antigravity usage hides UI pause & clears CLI-auth last_error while keeping DB gate.
        let storage = Storage::open_in_memory().expect("in-memory db");
        let dev = storage.local_device().expect("local device");
        storage
            .set_cli_auth_paused_reason(provider_ids::ANTIGRAVITY, Some(auth_msg))
            .expect("seed agy pause");
        storage
            .set_provider_sync_status(provider_ids::ANTIGRAVITY, Some(now_ms - 60_000), Some(auth_msg))
            .expect("seed agy cli-auth last_error");
        storage
            .set_cli_auth_paused_reason(provider_ids::CLAUDE_CODE, Some(claude_auth_msg))
            .expect("seed claude pause");
        storage
            .set_cli_auth_paused_reason(provider_ids::KIMI_CODE, Some(kimi_auth_msg))
            .expect("seed kimi pause");
        storage
            .ingest_events_with_cursor(
                &[
                    make_event(provider_ids::ANTIGRAVITY, &dev.device_id, now_ms - 30_000),
                    make_event(provider_ids::CLAUDE_CODE, &dev.device_id, now_ms - 30_000),
                ],
                None,
                &[],
            )
            .expect("ingest local events");

        let sanitized =
            sanitize_provider_configs_auth_pause(&storage, storage.list_provider_configs().expect("list"), now_ms);
        let ag_cfg = sanitized
            .iter()
            .find(|c| c.provider_id == provider_ids::ANTIGRAVITY)
            .expect("ag cfg");
        assert_eq!(ag_cfg.cli_auth_paused_reason, None);
        assert_eq!(ag_cfg.last_error, None);
        // SQLite pause flag remains intact so background polling stays paused.
        assert_eq!(
            storage
                .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
                .expect("read db pause")
                .as_deref(),
            Some(auth_msg)
        );
        // Other providers remain unaffected even when local events exist.
        assert_eq!(
            sanitized
                .iter()
                .find(|c| c.provider_id == provider_ids::CLAUDE_CODE)
                .and_then(|c| c.cli_auth_paused_reason.as_deref()),
            Some(claude_auth_msg)
        );
        assert_eq!(
            sanitized
                .iter()
                .find(|c| c.provider_id == provider_ids::KIMI_CODE)
                .and_then(|c| c.cli_auth_paused_reason.as_deref()),
            Some(kimi_auth_msg)
        );

        // 2. Non-CLI-auth last_error (e.g. local parse error) is NOT cleared.
        let parse_err = "[antigravity] transcript.jsonl: invalid UTF-8";
        storage
            .set_provider_sync_status(provider_ids::ANTIGRAVITY, None, Some(parse_err))
            .expect("seed non-auth error");
        let sanitized_parse =
            sanitize_provider_configs_auth_pause(&storage, storage.list_provider_configs().expect("list"), now_ms);
        let ag_parse = sanitized_parse
            .iter()
            .find(|c| c.provider_id == provider_ids::ANTIGRAVITY)
            .expect("ag cfg");
        assert_eq!(ag_parse.cli_auth_paused_reason, None);
        assert_eq!(ag_parse.last_error.as_deref(), Some(parse_err));

        // 3. When no active local Antigravity usage exists (only stale >24h balance), pause stays visible.
        let stale_storage = Storage::open_in_memory().expect("stale db");
        stale_storage
            .upsert_provider_balance(&ProviderBalanceSnapshot {
                provider_id: provider_ids::ANTIGRAVITY.to_string(),
                currency: "QUOTA".to_string(),
                total_balance_micro: None,
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: now_ms - 3 * DAY_MS,
            })
            .expect("seed stale balance");
        stale_storage
            .set_cli_auth_paused_reason(provider_ids::ANTIGRAVITY, Some(auth_msg))
            .expect("seed stale pause");
        let sanitized_stale = sanitize_provider_configs_auth_pause(
            &stale_storage,
            stale_storage.list_provider_configs().expect("list stale"),
            now_ms,
        );
        assert_eq!(
            sanitized_stale
                .iter()
                .find(|c| c.provider_id == provider_ids::ANTIGRAVITY)
                .and_then(|c| c.cli_auth_paused_reason.as_deref()),
            Some(auth_msg)
        );
    }
}
