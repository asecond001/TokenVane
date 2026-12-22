use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, watch, Notify};
use tokvane_collectors::quota_refresh::{
    activity_refresh_kind, ActivityRefreshThrottle, QuotaRefreshKind,
};
use tokvane_collectors::{
    start_loopback_otlp_server, sync_catalog_and_rate, CliLoginSessionManager,
    CollectorCoordinator, CredentialManager, OsKeyringStore, OtlpServerHandle, SyncClientHandle,
};
use tokvane_core::domain::{provider_ids, CatalogSyncResult, ProviderConfig};
use tokvane_core::{CoreResult, Storage};

/// Resolve `%LOCALAPPDATA%\TokenVane\tokenvane.db`, copying the legacy
/// `%LOCALAPPDATA%\TokenTracker\tokentracker.db` (and its backgrounds) on first run. Other
/// platforms never shipped the legacy app and use `tokenvane_data_dir()` directly.
pub fn default_db_path() -> PathBuf {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        let target_dir = base.join("TokenVane");
        let target_db = target_dir.join("tokenvane.db");
        if !target_db.exists() {
            let legacy_dir = base.join("TokenTracker");
            let legacy_db = legacy_dir.join("tokentracker.db");
            if legacy_db.is_file() {
                let _ = std::fs::create_dir_all(&target_dir);
                let _ = std::fs::copy(&legacy_db, &target_db);
                let legacy_bg = legacy_dir.join("backgrounds");
                let target_bg = target_dir.join("backgrounds");
                if legacy_bg.is_dir() && !target_bg.exists() {
                    let _ = std::fs::create_dir_all(&target_bg);
                    if let Ok(entries) = std::fs::read_dir(&legacy_bg) {
                        for entry in entries.flatten() {
                            let src = entry.path();
                            if src.is_file() {
                                let _ = std::fs::copy(&src, target_bg.join(entry.file_name()));
                            }
                        }
                    }
                }
            }
        }
        return target_db;
    }
    tokvane_collectors::providers::tokenvane_data_dir()
        .unwrap_or_default()
        .join("tokenvane.db")
}

/// Shared Tauri managed application state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct WindowVisibilityState {
    main: bool,
    floating: bool,
    tray: bool,
}

impl WindowVisibilityState {
    fn any_visible(self) -> bool {
        self.main || self.floating || self.tray
    }
}

pub struct AppState {
    pub db_path: PathBuf,
    pub storage: Storage,
    pub coordinator: CollectorCoordinator,
    pub credentials: Arc<dyn CredentialManager>,
    pub otlp_handle: Mutex<Option<OtlpServerHandle>>,
    pub watcher_shutdown_tx: Mutex<Option<watch::Sender<bool>>>,
    pub catalog_sync_lock: Arc<tokio::sync::Mutex<()>>,
    pub sync_client: SyncClientHandle,
    pub cli_login_manager: Arc<CliLoginSessionManager>,
    pub minimize_to_tray: AtomicBool,
    visibility: Mutex<WindowVisibilityState>,
}

impl AppState {
    pub fn initialize() -> Result<Self, String> {
        let db_path = default_db_path();
        let storage = Storage::open_file(&db_path)
            .map_err(|e| format!("Failed to open TokenVane SQLite database: {e}"))?;
        let coordinator = CollectorCoordinator::new(storage.clone());
        let credentials: Arc<dyn CredentialManager> = Arc::new(OsKeyringStore::new());
        let sync_client = SyncClientHandle::new(storage.clone(), Arc::clone(&credentials))
            .map_err(|e| format!("Failed to initialize cloud sync client: {e}"))?;

        Ok(Self {
            db_path,
            storage,
            coordinator,
            credentials,
            otlp_handle: Mutex::new(None),
            watcher_shutdown_tx: Mutex::new(None),
            catalog_sync_lock: Arc::new(tokio::sync::Mutex::new(())),
            sync_client,
            cli_login_manager: Arc::new(CliLoginSessionManager::new()),
            minimize_to_tray: AtomicBool::new(true),
            visibility: Mutex::new(WindowVisibilityState::default()),
        })
    }

    pub fn set_minimize_to_tray(&self, value: bool) {
        self.minimize_to_tray.store(value, Ordering::Relaxed);
    }

    pub fn minimize_to_tray(&self) -> bool {
        self.minimize_to_tray.load(Ordering::Relaxed)
    }

    fn update_visibility(&self, update: impl FnOnce(&mut WindowVisibilityState) -> bool) -> bool {
        let mut guard = self
            .visibility
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let changed = update(&mut guard);
        if changed {
            // Compute and publish under the mutex so interleaved window threads cannot reorder
            // `set_viewing(false)` after a newer `set_viewing(true)`.
            self.sync_client.set_viewing(guard.any_visible());
        }
        changed
    }

    /// Update main-window visibility and return `true` only when the state actually changed.
    pub fn set_main_visible(&self, visible: bool) -> bool {
        self.update_visibility(|v| {
            let changed = v.main != visible;
            v.main = visible;
            changed
        })
    }

    pub fn set_floating_visible(&self, visible: bool) {
        let _ = self.update_visibility(|v| {
            let changed = v.floating != visible;
            v.floating = visible;
            changed
        });
    }

    pub fn set_tray_visible(&self, visible: bool) {
        let _ = self.update_visibility(|v| {
            let changed = v.tray != visible;
            v.tray = visible;
            changed
        });
    }

    pub async fn run_catalog_sync(&self, app: &AppHandle, force: bool) -> CoreResult<CatalogSyncResult> {
        run_catalog_sync_shared(
            &self.storage,
            &self.catalog_sync_lock,
            &self.sync_client,
            app,
            force,
        )
        .await
    }

    pub fn start_background_services(
        &self,
        app_handle: AppHandle,
        initial_otlp: Option<(bool, u16)>,
    ) {
        let (tx, rx) = watch::channel(false);
        let mut catalog_rx = tx.subscribe();
        let mut quota_rx = tx.subscribe();
        let activity_shutdown_rx = tx.subscribe();
        let (activity_tx, activity_rx) = mpsc::unbounded_channel::<Vec<String>>();
        let quota_throttle = Arc::new(Mutex::new(ActivityRefreshThrottle::new()));
        let quota_finish_notify = Arc::new(Notify::new());
        let watcher_app = app_handle.clone();
        let coord = self.coordinator.clone();
        let sync_for_watcher = self.sync_client.clone();
        tauri::async_runtime::spawn(async move {
            coord
                .run_background_watcher_with_hook(rx, move |report| {
                    if report.events_inserted > 0 || report.rate_limits_updated > 0 {
                        let _ = watcher_app.emit("usage-updated", report);
                        sync_for_watcher.notify_local_change();
                    }
                    if !report.active_providers.is_empty() {
                        let _ = activity_tx.send(report.active_providers.clone());
                    }
                })
                .await;
        });

        tauri::async_runtime::spawn(run_activity_quota_refresher(
            self.storage.clone(),
            Arc::clone(&self.credentials),
            app_handle.clone(),
            self.sync_client.clone(),
            Arc::clone(&quota_throttle),
            Arc::clone(&quota_finish_notify),
            activity_rx,
            activity_shutdown_rx,
        ));

        let sync_client = self.sync_client.clone();
        let sync_app = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            sync_client.start_background(move |report| {
                let _ = sync_app.emit("usage-updated", report);
            });
        });

        let quota_storage = self.storage.clone();
        let quota_creds = Arc::clone(&self.credentials);
        let quota_app = app_handle.clone();
        let quota_sync = self.sync_client.clone();
        let periodic_throttle = Arc::clone(&quota_throttle);
        let periodic_finish_notify = Arc::clone(&quota_finish_notify);
        tauri::async_runtime::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(4)) => {}
                _ = quota_rx.changed() => {
                    return;
                }
            }

            poll_configured_provider_apis(
                &quota_storage,
                quota_creds.as_ref(),
                &quota_app,
                &quota_sync,
                &periodic_throttle,
                &periodic_finish_notify,
            )
            .await;

            let mut interval = tokio::time::interval(Duration::from_secs(300));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        poll_configured_provider_apis(
                            &quota_storage,
                            quota_creds.as_ref(),
                            &quota_app,
                            &quota_sync,
                            &periodic_throttle,
                            &periodic_finish_notify,
                        )
                        .await;
                    }
                    _ = quota_rx.changed() => {
                        if *quota_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        let sync_storage = self.storage.clone();
        let sync_lock = self.catalog_sync_lock.clone();
        let catalog_sync_client = self.sync_client.clone();
        let catalog_app_handle = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                _ = catalog_rx.changed() => {
                    return;
                }
            }

            let _ = run_catalog_sync_shared(
                &sync_storage,
                &sync_lock,
                &catalog_sync_client,
                &catalog_app_handle,
                false,
            )
            .await;

            let mut interval = tokio::time::interval(Duration::from_secs(6 * 3_600));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Consume immediate initial tick since startup sync just ran
            interval.tick().await;

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let _ = run_catalog_sync_shared(
                            &sync_storage,
                            &sync_lock,
                            &catalog_sync_client,
                            &catalog_app_handle,
                            false,
                        )
                        .await;
                    }
                    _ = catalog_rx.changed() => {
                        if *catalog_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        if let Ok(mut guard) = self.watcher_shutdown_tx.lock() {
            *guard = Some(tx);
        }

        if let Some((true, otlp_port)) = initial_otlp {
            let otlp_app = app_handle;
            tauri::async_runtime::spawn(async move {
                let state = otlp_app.state::<AppState>();
                if let Err(err) = state.sync_otlp_listener_async(true, otlp_port).await {
                    tracing::warn!("OTLP listener startup warning: {err}");
                }
            });
        }
    }

    /// Synchronize the loopback OTLP listener from a non-Tokio thread (such as `.setup`).
    pub fn sync_otlp_listener_blocking(
        &self,
        enabled: bool,
        port: u16,
    ) -> Result<Option<u16>, String> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(
                "sync_otlp_listener_blocking cannot run inside an active Tokio runtime".to_string(),
            );
        }
        tauri::async_runtime::block_on(self.sync_otlp_listener_async(enabled, port))
    }

    /// Synchronize the loopback OTLP listener asynchronously without holding locks across `.await`.
    pub async fn sync_otlp_listener_async(
        &self,
        enabled: bool,
        port: u16,
    ) -> Result<Option<u16>, String> {
        let existing_to_stop = {
            let mut guard = self
                .otlp_handle
                .lock()
                .map_err(|_| "OTLP handle lock poisoned".to_string())?;
            if let Some(existing) = guard.take() {
                if enabled && existing.port == port {
                    let active_port = existing.port;
                    *guard = Some(existing);
                    return Ok(Some(active_port));
                }
                Some(existing)
            } else {
                None
            }
        };

        if let Some(existing) = existing_to_stop {
            existing.stop().await;
        }

        if !enabled {
            return Ok(None);
        }

        let handle = start_loopback_otlp_server(self.storage.clone(), port)
            .await
            .map_err(|e| format!("Failed to start loopback OTLP server on 127.0.0.1:{port}: {e}"))?;

        let actual_port = handle.port;
        let mut guard = self
            .otlp_handle
            .lock()
            .map_err(|_| "OTLP handle lock poisoned".to_string())?;
        *guard = Some(handle);
        Ok(Some(actual_port))
    }

    pub fn otlp_status(&self) -> (bool, Option<u16>) {
        match self.otlp_handle.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(h) => (true, Some(h.port)),
                None => (false, None),
            },
            Err(_) => (false, None),
        }
    }

    pub fn shutdown_background_services(&self) {
        self.cli_login_manager.cancel(None);
        self.sync_client.shutdown();
        if let Ok(mut guard) = self.watcher_shutdown_tx.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(true);
            }
        }
        if let Ok(mut guard) = self.otlp_handle.lock() {
            if let Some(handle) = guard.take() {
                handle.signal_shutdown();
            }
        }
    }
}

pub async fn run_catalog_sync_shared(
    storage: &Storage,
    lock: &tokio::sync::Mutex<()>,
    sync_client: &SyncClientHandle,
    app: &AppHandle,
    force: bool,
) -> CoreResult<CatalogSyncResult> {
    let _guard = lock.lock().await;
    let res = sync_catalog_and_rate(storage, force).await?;
    if res.rate_updated || res.subscriptions_updated {
        if let Ok(prefs) = storage.get_preferences() {
            let _ = app.emit("preferences-updated", &prefs);
        }
    }
    if res.rate_updated || res.pricing_updated || res.subscriptions_updated {
        let _ = app.emit("usage-updated", &res);
    }
    if res.recomputed_events_count > 0 {
        sync_client.notify_local_change();
    }
    Ok(res)
}

async fn poll_configured_provider_apis(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    app: &AppHandle,
    sync_client: &SyncClientHandle,
    throttle: &Arc<Mutex<ActivityRefreshThrottle>>,
    finish_notify: &Arc<Notify>,
) {
    let allow_background_cli = storage
        .get_preferences()
        .map(|p| p.background_cli_quota_poll)
        .unwrap_or(true);
    let fullscreen_busy = tokvane_collectors::is_fullscreen_busy();
    let Ok(configs) = storage.list_provider_configs() else {
        return;
    };
    let mut any_updated = false;
    let mut any_rate_limits = false;

    for cfg in configs {
        if cfg.provider_id == provider_ids::CODEX {
            if codex_background_auth_check_eligible(storage, &cfg, allow_background_cli, fullscreen_busy)
            {
                let start_epoch = tokvane_collectors::current_provider_auth_epoch(provider_ids::CODEX);
                match tokvane_collectors::providers::codex::check_codex_cli_auth_status().await {
                    Ok(Some(false)) => {
                        if tokvane_collectors::current_provider_auth_epoch(provider_ids::CODEX)
                            == start_epoch
                        {
                            let reason = "Codex CLI 登录已失效，请在应用内重新登录并完成授权";
                            let _ =
                                storage.set_cli_auth_paused_reason(provider_ids::CODEX, Some(reason));
                            let _ = storage.set_provider_sync_status(
                                provider_ids::CODEX,
                                None,
                                Some(reason),
                            );
                            let _ = app.emit("usage-updated", "cli_auth_paused");
                        }
                    }
                    Ok(Some(true)) => {
                        if tokvane_collectors::current_provider_auth_epoch(provider_ids::CODEX)
                            == start_epoch
                            && cfg.last_error.as_deref().is_some_and(|e| {
                                tokvane_collectors::is_cli_auth_pause_error(provider_ids::CODEX, e)
                            })
                        {
                            let _ = storage.set_provider_sync_status(provider_ids::CODEX, None, None);
                            any_updated = true;
                        }
                    }
                    Ok(None) | Err(_) => {}
                }
            }
            continue;
        }
        if !quota_refresh_available(storage, &cfg, allow_background_cli, fullscreen_busy) {
            continue;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let should_run = throttle
            .lock()
            .map(|mut guard| guard.try_start_periodic(&cfg.provider_id, now_ms))
            .unwrap_or(true);
        if !should_run {
            continue;
        }
        let start_epoch = tokvane_collectors::current_provider_auth_epoch(&cfg.provider_id);
        match tokvane_collectors::refresh_provider_balance(storage, &cfg.provider_id, credentials)
            .await
        {
            Ok(outcome) => {
                if tokvane_collectors::current_provider_auth_epoch(&cfg.provider_id) == start_epoch {
                    if !outcome.from_cache {
                        any_updated = true;
                        let _ = storage.set_provider_sync_status(
                            &cfg.provider_id,
                            Some(outcome.snapshot.fetched_at_ms),
                            None,
                        );
                    }
                    if outcome.rate_limits_updated > 0
                        || (!outcome.from_cache
                            && !outcome.snapshot.currency.eq_ignore_ascii_case("QUOTA"))
                    {
                        any_rate_limits = true;
                    }
                }
            }
            Err(err) => {
                let msg = err.to_string();
                tracing::debug!("Background API poll warning for {}: {msg}", cfg.provider_id);
                if tokvane_collectors::current_provider_auth_epoch(&cfg.provider_id) == start_epoch
                    && tokvane_collectors::is_cli_auth_pause_error(&cfg.provider_id, &msg)
                {
                    let suppress_ui_pause = cfg.provider_id == provider_ids::ANTIGRAVITY
                        && storage
                            .has_active_local_antigravity_usage(chrono::Utc::now().timestamp_millis())
                            .unwrap_or(false);
                    if !suppress_ui_pause {
                        let _ = app.emit("usage-updated", "cli_auth_paused");
                    }
                }
            }
        }
        if let Ok(mut guard) = throttle.lock() {
            guard.finish(&cfg.provider_id);
        }
        finish_notify.notify_one();
    }

    if any_updated {
        let _ = app.emit("usage-updated", "api_poll");
    }
    if any_rate_limits {
        sync_client.notify_local_change();
    }
}

/// Whether the provider's official quota CLI (`agy`, `claude`) is installed locally.
/// Cached for 5 minutes to avoid scanning `PATH` on every activity burst.
fn official_cli_installed(provider_id: &str) -> bool {
    const CLI_PROBE_TTL: Duration = Duration::from_secs(300);
    static CLI_CACHE: OnceLock<Mutex<HashMap<String, (Instant, bool)>>> = OnceLock::new();
    let cache = CLI_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some((checked_at, installed)) = guard.get(provider_id) {
            if checked_at.elapsed() < CLI_PROBE_TTL {
                return *installed;
            }
        }
    }

    let installed = match provider_id {
        provider_ids::ANTIGRAVITY => {
            tokvane_collectors::providers::antigravity::resolve_agy_cli_binary().is_some()
        }
        provider_ids::CLAUDE_CODE => {
            tokvane_collectors::providers::claude_cli::resolve_claude_cli_binary().is_some()
        }
        provider_ids::CODEX => {
            tokvane_collectors::providers::codex::resolve_codex_cli_binary().is_some()
        }
        _ => false,
    };

    if let Ok(mut guard) = cache.lock() {
        guard.insert(provider_id.to_string(), (Instant::now(), installed));
    }
    installed
}

fn background_cli_quota_eligible(
    allow_background_cli: bool,
    cli_installed: bool,
    has_prior_snapshot: bool,
    auth_paused: bool,
    fullscreen_busy: bool,
) -> bool {
    allow_background_cli && !fullscreen_busy && cli_installed && has_prior_snapshot && !auth_paused
}

fn resolve_cli_auth_paused(storage: &Storage, provider_id: &str) -> bool {
    let Ok(Some(reason)) = storage.get_cli_auth_paused_reason(provider_id) else {
        return false;
    };
    if tokvane_collectors::is_cli_auth_pause_error(provider_id, &reason) {
        return true;
    }
    let _ = storage.set_cli_auth_paused_reason(provider_id, None);
    false
}

fn has_local_codex_activity(storage: &Storage) -> bool {
    storage
        .has_provider_activity(provider_ids::CODEX)
        .unwrap_or(false)
}

fn codex_auth_check_gate(
    enabled: bool,
    allow_background_cli: bool,
    cli_installed: bool,
    has_activity: bool,
    auth_paused: bool,
    fullscreen_busy: bool,
) -> bool {
    enabled && allow_background_cli && !fullscreen_busy && cli_installed && has_activity && !auth_paused
}

fn codex_background_auth_check_eligible(
    storage: &Storage,
    cfg: &ProviderConfig,
    allow_background_cli: bool,
    fullscreen_busy: bool,
) -> bool {
    if !cfg.enabled || !allow_background_cli || fullscreen_busy || !official_cli_installed(provider_ids::CODEX) {
        return false;
    }
    let has_activity = has_local_codex_activity(storage);
    let auth_paused = resolve_cli_auth_paused(storage, provider_ids::CODEX);
    codex_auth_check_gate(
        cfg.enabled,
        allow_background_cli,
        true,
        has_activity,
        auth_paused,
        fullscreen_busy,
    )
}

/// Whether an enabled provider's official quota / balance can be refreshed in the background:
/// CLI-backed providers require the user opt-in preference (`background_cli_quota_poll`), no
/// fullscreen/DND state, the binary on disk, at least one prior successful snapshot (so unconfigured
/// CLIs are never probed blindly), and no persisted auth/timeout pause; API-key providers require a
/// stored credential and no persisted auth pause.
///
/// [`activity_refresh_kind`] is the single source of truth for which providers qualify.
fn quota_refresh_available(
    storage: &Storage,
    cfg: &ProviderConfig,
    allow_background_cli: bool,
    fullscreen_busy: bool,
) -> bool {
    if !cfg.enabled {
        return false;
    }
    match activity_refresh_kind(&cfg.provider_id) {
        Some(QuotaRefreshKind::OfficialApiKey) => {
            cfg.has_credential && !resolve_cli_auth_paused(storage, &cfg.provider_id)
        }
        Some(QuotaRefreshKind::OfficialCli) => {
            if !allow_background_cli || fullscreen_busy || !official_cli_installed(&cfg.provider_id) {
                return false;
            }
            let has_prior_snapshot = storage
                .get_provider_balance(&cfg.provider_id)
                .ok()
                .flatten()
                .is_some();
            let auth_paused = resolve_cli_auth_paused(storage, &cfg.provider_id);
            background_cli_quota_eligible(
                allow_background_cli,
                true,
                has_prior_snapshot,
                auth_paused,
                fullscreen_busy,
            )
        }
        None => false,
    }
}

/// Whether a provider with fresh log activity can have its official quota refreshed in the background.
fn activity_refresh_eligible(storage: &Storage, provider_id: &str) -> bool {
    if activity_refresh_kind(provider_id).is_none() {
        return false;
    }
    let allow_background_cli = storage
        .get_preferences()
        .map(|p| p.background_cli_quota_poll)
        .unwrap_or(true);
    let fullscreen_busy = tokvane_collectors::is_fullscreen_busy();
    storage
        .list_provider_configs()
        .ok()
        .and_then(|configs| configs.into_iter().find(|c| c.provider_id == provider_id))
        .is_some_and(|cfg| quota_refresh_available(storage, &cfg, allow_background_cli, fullscreen_busy))
}

/// Refresh official quota shortly after a provider shows new local activity (at most once per
/// 60s for API-key providers or 5 minutes for opt-in CLI probes, with one trailing refresh after
/// a burst), so quota bars track live usage instead of waiting for the 5-minute poll.
/// Uses dynamic wait calculation (`next_due_wait_ms`) so idle periods trigger zero wakeups.
#[allow(clippy::too_many_arguments)]
async fn run_activity_quota_refresher(
    storage: Storage,
    credentials: Arc<dyn CredentialManager>,
    app: AppHandle,
    sync_client: SyncClientHandle,
    throttle: Arc<Mutex<ActivityRefreshThrottle>>,
    finish_notify: Arc<Notify>,
    mut activity_rx: mpsc::UnboundedReceiver<Vec<String>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let start_refresh = |provider_id: String| {
        let storage = storage.clone();
        let credentials = Arc::clone(&credentials);
        let app = app.clone();
        let sync_client = sync_client.clone();
        let throttle = Arc::clone(&throttle);
        let finish_notify = Arc::clone(&finish_notify);
        tauri::async_runtime::spawn(async move {
            let start_epoch = tokvane_collectors::current_provider_auth_epoch(&provider_id);
            let outcome_res = match activity_refresh_kind(&provider_id) {
                Some(QuotaRefreshKind::OfficialCli) => {
                    tokvane_collectors::refresh_provider_balance(
                        &storage,
                        &provider_id,
                        credentials.as_ref(),
                    )
                    .await
                }
                _ => {
                    tokvane_collectors::refresh_provider_balance_force(
                        &storage,
                        &provider_id,
                        credentials.as_ref(),
                    )
                    .await
                }
            };
            if tokvane_collectors::current_provider_auth_epoch(&provider_id) == start_epoch {
                match outcome_res {
                    Ok(outcome) => {
                        if !outcome.from_cache {
                            let _ = storage.set_provider_sync_status(
                                &provider_id,
                                Some(outcome.snapshot.fetched_at_ms),
                                None,
                            );
                            let _ = app.emit("usage-updated", "activity_quota_refresh");
                        }
                        if outcome.rate_limits_updated > 0
                            || (!outcome.from_cache
                                && !outcome.snapshot.currency.eq_ignore_ascii_case("QUOTA"))
                        {
                            sync_client.notify_local_change();
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        tracing::debug!("Activity quota refresh warning for {provider_id}: {msg}");
                        if tokvane_collectors::is_cli_auth_pause_error(&provider_id, &msg) {
                            let suppress_ui_pause = provider_id == provider_ids::ANTIGRAVITY
                                && storage
                                    .has_active_local_antigravity_usage(
                                        chrono::Utc::now().timestamp_millis(),
                                    )
                                    .unwrap_or(false);
                            if !suppress_ui_pause {
                                let _ = app.emit("usage-updated", "cli_auth_paused");
                            }
                        }
                    }
                }
            }
            if let Ok(mut guard) = throttle.lock() {
                guard.finish(&provider_id);
            }
            finish_notify.notify_one();
        });
    };

    loop {
        let next_wait_ms = {
            let now_ms = chrono::Utc::now().timestamp_millis();
            throttle
                .lock()
                .ok()
                .and_then(|guard| guard.next_due_wait_ms(now_ms))
        };

        let due_sleep = async {
            if let Some(ms) = next_wait_ms {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            msg = activity_rx.recv() => {
                let Some(provider_ids) = msg else {
                    break;
                };
                let now_ms = chrono::Utc::now().timestamp_millis();
                for provider_id in provider_ids {
                    if !activity_refresh_eligible(&storage, &provider_id) {
                        continue;
                    }
                    let start_now = throttle
                        .lock()
                        .map(|mut guard| guard.on_activity(&provider_id, now_ms))
                        .unwrap_or(false);
                    if start_now {
                        start_refresh(provider_id);
                    }
                }
            }
            _ = due_sleep => {
                let now_ms = chrono::Utc::now().timestamp_millis();
                let due = throttle
                    .lock()
                    .map(|mut guard| guard.take_due(now_ms))
                    .unwrap_or_default();
                for provider_id in due {
                    if activity_refresh_eligible(&storage, &provider_id) {
                        start_refresh(provider_id);
                    } else if let Ok(mut guard) = throttle.lock() {
                        guard.finish(&provider_id);
                    }
                }
            }
            _ = finish_notify.notified() => {
                // Re-evaluate `next_due_wait_ms` immediately when an in-flight refresh completes.
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokvane_core::domain::CollectionMode;

    fn make_cfg(provider_id: &str, enabled: bool, has_credential: bool) -> ProviderConfig {
        ProviderConfig {
            provider_id: provider_id.to_string(),
            enabled,
            collection_mode: CollectionMode::LocalLog,
            custom_log_paths: Vec::new(),
            has_credential,
            last_sync_at_ms: None,
            last_error: None,
            cli_auth_paused_reason: None,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn background_cli_quota_poll_requires_opt_in_prior_sync_no_auth_pause_and_not_fullscreen() {
        assert!(background_cli_quota_eligible(true, true, true, false, false));
        assert!(!background_cli_quota_eligible(false, true, true, false, false));
        assert!(!background_cli_quota_eligible(true, false, true, false, false));
        assert!(!background_cli_quota_eligible(true, true, false, false, false));
        assert!(!background_cli_quota_eligible(true, true, true, true, false));
        assert!(!background_cli_quota_eligible(true, true, true, false, true));

        let storage = Storage::open_in_memory().expect("in-memory db");
        let agy_cfg = make_cfg(provider_ids::ANTIGRAVITY, true, false);
        let claude_cfg = make_cfg(provider_ids::CLAUDE_CODE, true, false);
        let kimi_with_key = make_cfg(provider_ids::KIMI_CODE, true, true);
        let kimi_without_key = make_cfg(provider_ids::KIMI_CODE, true, false);
        let kimi_disabled = make_cfg(provider_ids::KIMI_CODE, false, true);

        // Fresh DB has no prior snapshot for CLI providers, so background CLI polling stays off.
        assert!(!quota_refresh_available(&storage, &agy_cfg, true, false));
        assert!(!quota_refresh_available(&storage, &claude_cfg, true, false));
        assert!(!quota_refresh_available(&storage, &agy_cfg, false, false));
        assert!(!quota_refresh_available(&storage, &agy_cfg, true, true));

        // API-key providers remain unaffected by CLI flags or fullscreen state.
        assert!(quota_refresh_available(&storage, &kimi_with_key, false, false));
        assert!(quota_refresh_available(&storage, &kimi_with_key, false, true));
        assert!(quota_refresh_available(&storage, &kimi_with_key, true, false));
        assert!(!quota_refresh_available(&storage, &kimi_without_key, true, false));
        assert!(!quota_refresh_available(&storage, &kimi_disabled, true, false));
    }

    #[test]
    fn resolve_cli_auth_paused_self_heals_stale_network_errors_and_keeps_real_auth_pauses() {
        let storage = Storage::open_in_memory().expect("in-memory db");

        storage
            .set_cli_auth_paused_reason(
                provider_ids::ANTIGRAVITY,
                Some(
                    r#"Compliance or configuration error: agy CLI /usage 退出失败 (exit code: 1): error: Eligibility check failed: Get "https://www.googleapis.com/oauth2/v2/userinfo": EOF"#,
                ),
            )
            .expect("seed stale network pause");
        assert!(!resolve_cli_auth_paused(&storage, provider_ids::ANTIGRAVITY));
        assert_eq!(
            storage
                .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
                .expect("read cleared reason"),
            None
        );

        let genuine_reason = "agy CLI 返回状态 ERROR: Not signed in";
        storage
            .set_cli_auth_paused_reason(provider_ids::ANTIGRAVITY, Some(genuine_reason))
            .expect("seed genuine auth pause");
        assert!(resolve_cli_auth_paused(&storage, provider_ids::ANTIGRAVITY));
        assert_eq!(
            storage
                .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
                .expect("read preserved reason")
                .as_deref(),
            Some(genuine_reason)
        );
    }

    #[test]
    fn api_key_auth_pause_gates_background_poll_and_codex_check_requires_all_guards() {
        let storage = Storage::open_in_memory().expect("in-memory db");
        let kimi_cfg = make_cfg(provider_ids::KIMI_CODE, true, true);
        let minimax_cfg = make_cfg(provider_ids::MINIMAX_CODE, true, true);

        assert!(quota_refresh_available(&storage, &kimi_cfg, false, false));
        storage
            .set_cli_auth_paused_reason(
                provider_ids::KIMI_CODE,
                Some("kimi_code 官方接口返回 HTTP 401: invalid_authentication_error"),
            )
            .expect("seed kimi 401 pause");
        assert!(!quota_refresh_available(&storage, &kimi_cfg, false, false));

        storage
            .set_cli_auth_paused_reason(
                provider_ids::MINIMAX_CODE,
                Some("MiniMax API returned status_code 1004: invalid api key"),
            )
            .expect("seed minimax 1004 pause");
        assert!(!quota_refresh_available(&storage, &minimax_cfg, false, false));

        // Stale non-auth error self-heals instead of blocking
        storage
            .set_cli_auth_paused_reason(
                provider_ids::KIMI_CODE,
                Some("Network request failed: connection timed out"),
            )
            .expect("seed stale transient error");
        assert!(quota_refresh_available(&storage, &kimi_cfg, false, false));
        assert_eq!(
            storage
                .get_cli_auth_paused_reason(provider_ids::KIMI_CODE)
                .expect("read self-healed kimi"),
            None
        );

        assert!(codex_auth_check_gate(true, true, true, true, false, false));
        assert!(!codex_auth_check_gate(false, true, true, true, false, false));
        assert!(!codex_auth_check_gate(true, false, true, true, false, false));
        assert!(!codex_auth_check_gate(true, true, false, true, false, false));
        assert!(!codex_auth_check_gate(true, true, true, false, false, false));
        assert!(!codex_auth_check_gate(true, true, true, true, true, false));
        assert!(!codex_auth_check_gate(true, true, true, true, false, true));
    }

    #[test]
    fn window_visibility_state_tracks_all_windows_consistently() {
        let mut vis = WindowVisibilityState::default();
        assert!(!vis.any_visible());

        vis.main = true;
        assert!(vis.any_visible());

        vis.floating = true;
        vis.main = false;
        assert!(vis.any_visible(), "floating window keeps viewing active when main hides");

        vis.floating = false;
        assert!(!vis.any_visible());

        vis.tray = true;
        assert!(vis.any_visible(), "tray popup alone activates viewing");
        vis.tray = false;
        assert!(!vis.any_visible());
    }
}
