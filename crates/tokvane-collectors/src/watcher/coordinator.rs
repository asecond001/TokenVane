use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use chrono::Utc;
use notify::event::{CreateKind, ModifyKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokvane_core::domain::{provider_ids, CursorResumeMeta, IngestionCursor, ProviderConfig};
use tokvane_core::Storage;
use walkdir::WalkDir;

use crate::error::CollectorResult;
use crate::providers::antigravity::AntigravityParser;
use crate::providers::app_titles::AppTitles;
use crate::providers::claude_code::ClaudeCodeParser;
use crate::providers::codex::{
    codex_session_index_paths, load_codex_session_index_titles, CodexParser,
};
use crate::providers::custom_compatible::CustomRuleLogParser;
use crate::providers::deepseek_harness::DeepSeekHarnessParser;
use crate::providers::kimi_code::KimiCodeParser;
use crate::providers::minimax_code::MiniMaxCodeParser;
use crate::providers::qcode::QCodeParser;
use crate::providers::workbuddy::WorkbuddyParser;
use crate::providers::ProviderLogParser;
use crate::watcher::tailer::{read_session_names, tail_file_incremental_cached, CursorLookup, TailCache};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanReport {
    pub files_scanned: usize,
    pub events_inserted: usize,
    pub events_deduplicated: usize,
    #[serde(default)]
    pub rate_limits_updated: usize,
    /// Built-in provider ids that ingested at least one new usage event during this scan.
    #[serde(default)]
    pub active_providers: Vec<String>,
    pub errors: Vec<String>,
    pub scanned_at_ms: i64,
}

#[derive(Default)]
struct DirtyBatch {
    paths: HashSet<PathBuf>,
    full_rescan: bool,
}

const DEFAULT_ROOTS_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct RootsCache {
    cached_at: Option<Instant>,
    by_parser: Vec<Vec<PathBuf>>,
}

/// Coordinates file discovery, incremental tailing, and live FS watching across all enabled providers.
#[derive(Clone)]
pub struct CollectorCoordinator {
    storage: Storage,
    parsers: Vec<Arc<dyn ProviderLogParser>>,
    scan_lock: Arc<Mutex<()>>,
    tail_cache: Arc<Mutex<TailCache>>,
    roots_cache: Arc<Mutex<RootsCache>>,
    codex_index_stat: Arc<Mutex<HashMap<PathBuf, (u64, u128)>>>,
    app_titles: Arc<Mutex<AppTitles>>,
    last_report: Arc<RwLock<Option<ScanReport>>>,
    watcher_running: Arc<RwLock<bool>>,
    dirty_notify: Arc<Notify>,
    dirty_batch: Arc<Mutex<DirtyBatch>>,
}

impl CollectorCoordinator {
    pub fn new(storage: Storage) -> Self {
        let parsers: Vec<Arc<dyn ProviderLogParser>> = vec![
            Arc::new(ClaudeCodeParser::new()),
            Arc::new(CodexParser::new()),
            Arc::new(AntigravityParser::new()),
            Arc::new(KimiCodeParser::new()),
            Arc::new(WorkbuddyParser::new()),
            Arc::new(DeepSeekHarnessParser::new()),
            Arc::new(QCodeParser::new()),
            Arc::new(MiniMaxCodeParser::new()),
        ];
        Self {
            app_titles: Arc::new(Mutex::new(AppTitles::with_host_apps())),
            ..Self::with_parsers(storage, parsers)
        }
    }

    /// Build a coordinator over an explicit parser set.
    ///
    /// Used by tests to keep scans hermetic (parsers whose `default_roots` point
    /// at the developer's real home directory would otherwise ingest live logs).
    pub fn with_parsers(storage: Storage, parsers: Vec<Arc<dyn ProviderLogParser>>) -> Self {
        Self {
            storage,
            parsers,
            scan_lock: Arc::new(Mutex::new(())),
            tail_cache: Arc::new(Mutex::new(TailCache::new())),
            roots_cache: Arc::new(Mutex::new(RootsCache::default())),
            codex_index_stat: Arc::new(Mutex::new(HashMap::new())),
            app_titles: Arc::new(Mutex::new(AppTitles::default())),
            last_report: Arc::new(RwLock::new(None)),
            watcher_running: Arc::new(RwLock::new(false)),
            dirty_notify: Arc::new(Notify::new()),
            dirty_batch: Arc::new(Mutex::new(DirtyBatch::default())),
        }
    }

    fn cached_default_roots(&self, force_refresh: bool) -> Vec<Vec<PathBuf>> {
        if let Ok(mut cache) = self.roots_cache.lock() {
            let fresh = !force_refresh
                && cache
                    .cached_at
                    .is_some_and(|at| at.elapsed() < DEFAULT_ROOTS_CACHE_TTL)
                && cache.by_parser.len() == self.parsers.len();
            if fresh {
                return cache.by_parser.clone();
            }
            let built: Vec<Vec<PathBuf>> = self.parsers.iter().map(|p| p.default_roots()).collect();
            cache.cached_at = Some(Instant::now());
            cache.by_parser = built.clone();
            return built;
        }
        self.parsers.iter().map(|p| p.default_roots()).collect()
    }

    pub fn is_watching(&self) -> bool {
        self.watcher_running
            .read()
            .map(|g| *g)
            .unwrap_or(false)
    }

    pub fn last_scan_report(&self) -> Option<ScanReport> {
        self.last_report.read().ok().and_then(|g| g.clone())
    }

    /// Execute an immediate synchronous incremental scan across all enabled providers.
    pub fn scan_now(&self) -> CollectorResult<ScanReport> {
        self.scan_now_internal(true)
    }

    fn scan_now_internal(&self, force_update_status: bool) -> CollectorResult<ScanReport> {
        let _guard = self
            .scan_lock
            .lock()
            .map_err(|_| crate::error::CollectorError::Compliance("Scan lock poisoned".into()))?;
        let mut tail_cache = self
            .tail_cache
            .lock()
            .map_err(|_| crate::error::CollectorError::Compliance("Tail cache lock poisoned".into()))?;

        let device_id = self.storage.local_device()?.device_id;
        let configs = self.storage.list_provider_configs()?;
        let default_roots_by_parser = self.cached_default_roots(force_update_status);
        let cursors: HashMap<String, (IngestionCursor, CursorResumeMeta)> = self
            .storage
            .list_cursors_with_resume_meta()?
            .into_iter()
            .map(|(c, m)| (c.source_path.clone(), (c, m)))
            .collect();
        let mut live_paths: HashSet<String> = HashSet::new();
        let mut report = ScanReport {
            scanned_at_ms: Utc::now().timestamp_millis(),
            ..Default::default()
        };

        let mut logs: Vec<(usize, PathBuf)> = Vec::new();
        for (parser_index, parser) in self.parsers.iter().enumerate() {
            let cfg = configs
                .iter()
                .find(|c| c.provider_id == parser.provider_id());
            if let Some(c) = cfg {
                if !c.enabled {
                    continue;
                }
            }

            let roots = parser_roots_with_defaults(&default_roots_by_parser[parser_index], cfg);
            let files = discover_files_in_roots(parser.as_ref(), &roots);
            let mut provider_err: Option<String> = None;
            let mut provider_inserted = 0usize;
            let mut provider_rate_limits = 0usize;

            for file_path in files {
                let path_str = file_path.to_string_lossy();
                live_paths.insert(path_str.as_ref().to_string());
                let preloaded = cursors.get(path_str.as_ref()).map(|(c, m)| (c, m));
                match tail_file_incremental_cached(
                    &self.storage,
                    parser.as_ref(),
                    &file_path,
                    &device_id,
                    CursorLookup::PreloadedWithMeta(preloaded),
                    Some(&mut tail_cache),
                ) {
                    Ok(out) => {
                        report.files_scanned += 1;
                        report.events_inserted += out.events_inserted;
                        provider_inserted += out.events_inserted;
                        report.events_deduplicated += out.events_deduplicated;
                        report.rate_limits_updated += out.rate_limits_updated;
                        provider_rate_limits += out.rate_limits_updated;
                    }
                    Err(err) => {
                        let msg = format!(
                            "[{}] {}: {}",
                            parser.provider_id(),
                            file_path.display(),
                            err
                        );
                        provider_err = Some(msg.clone());
                        report.errors.push(msg);
                    }
                }
                logs.push((parser_index, file_path));
            }

            if provider_inserted > 0 {
                report.active_providers.push(parser.provider_id().to_string());
            }

            if parser.provider_id() == provider_ids::CODEX && self.codex_session_index_changed(&roots)
            {
                let index_titles = load_codex_session_index_titles(&roots);
                if !index_titles.is_empty() {
                    let _ = self.storage.upsert_session_titles(&index_titles);
                }
            }

            if let Some(err_msg) = provider_err {
                let _ = self.storage.set_provider_sync_status(
                    parser.provider_id(),
                    Some(report.scanned_at_ms),
                    Some(&err_msg),
                );
            } else {
                let needs_status_write = force_update_status
                    || provider_inserted > 0
                    || provider_rate_limits > 0
                    || cfg.is_none_or(|c| c.last_sync_at_ms.is_none() || c.last_error.is_some());
                if needs_status_write {
                    let _ = self.storage.set_provider_sync_status(
                        parser.provider_id(),
                        Some(report.scanned_at_ms),
                        None,
                    );
                }
            }
        }

        self.save_app_titles(
            &configs,
            &default_roots_by_parser,
            &device_id,
            &logs,
            force_update_status,
        );

        if let Ok(custom_rules) = self.storage.list_custom_provider_rules() {
            for rule in custom_rules.into_iter().filter(|r| r.enabled) {
                let custom_parser = CustomRuleLogParser::new(rule);
                let files = discover_files_for_parser(&custom_parser, None);
                for file_path in files {
                    let path_str = file_path.to_string_lossy();
                    live_paths.insert(path_str.as_ref().to_string());
                    let preloaded = cursors.get(path_str.as_ref()).map(|(c, m)| (c, m));
                    match tail_file_incremental_cached(
                        &self.storage,
                        &custom_parser,
                        &file_path,
                        &device_id,
                        CursorLookup::PreloadedWithMeta(preloaded),
                        Some(&mut tail_cache),
                    ) {
                        Ok(out) => {
                            report.files_scanned += 1;
                            report.events_inserted += out.events_inserted;
                            report.events_deduplicated += out.events_deduplicated;
                            report.rate_limits_updated += out.rate_limits_updated;
                        }
                        Err(err) => {
                            report.errors.push(format!(
                                "[{}] {}: {}",
                                custom_parser.provider_id(),
                                file_path.display(),
                                err
                            ));
                        }
                    }
                }
            }
        }

        tail_cache.prune_missing_paths(&live_paths);

        if let Ok(mut guard) = self.last_report.write() {
            *guard = Some(report.clone());
        }
        Ok(report)
    }

    /// Incrementally scan only the dirty paths reported by the filesystem watcher.
    pub fn scan_dirty_paths(&self, dirty_paths: &[PathBuf]) -> CollectorResult<ScanReport> {
        if dirty_paths.is_empty() {
            return Ok(ScanReport {
                scanned_at_ms: Utc::now().timestamp_millis(),
                ..Default::default()
            });
        }

        let _guard = self
            .scan_lock
            .lock()
            .map_err(|_| crate::error::CollectorError::Compliance("Scan lock poisoned".into()))?;
        let mut tail_cache = self
            .tail_cache
            .lock()
            .map_err(|_| crate::error::CollectorError::Compliance("Tail cache lock poisoned".into()))?;

        let device_id = self.storage.local_device()?.device_id;
        let configs = self.storage.list_provider_configs()?;
        let default_roots_by_parser = self.cached_default_roots(false);
        let resolved_roots_by_parser: Vec<Vec<PathBuf>> = self
            .parsers
            .iter()
            .enumerate()
            .map(|(idx, parser)| {
                let cfg = configs.iter().find(|c| c.provider_id == parser.provider_id());
                parser_roots_with_defaults(&default_roots_by_parser[idx], cfg)
            })
            .collect();
        let custom_parsers: Vec<CustomRuleLogParser> = self
            .storage
            .list_custom_provider_rules()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.enabled)
            .map(CustomRuleLogParser::new)
            .collect();

        let mut report = ScanReport {
            scanned_at_ms: Utc::now().timestamp_millis(),
            ..Default::default()
        };
        let mut active_set: BTreeSet<String> = BTreeSet::new();
        let mut codex_index_dirty = false;
        let mut logs: Vec<(usize, PathBuf)> = Vec::new();
        let mut seen_files: HashSet<PathBuf> = HashSet::new();

        for path in dirty_paths {
            if !seen_files.insert(path.clone()) {
                continue;
            }
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("session_index.jsonl"))
            {
                codex_index_dirty = true;
                continue;
            }
            if !path.is_file() {
                continue;
            }

            let mut matched_builtin = false;
            for (parser_index, parser) in self.parsers.iter().enumerate() {
                let cfg = configs
                    .iter()
                    .find(|c| c.provider_id == parser.provider_id());
                if let Some(c) = cfg {
                    if !c.enabled {
                        continue;
                    }
                }
                if !parser.matches_file(path)
                    || !path_under_roots(path, &resolved_roots_by_parser[parser_index])
                {
                    continue;
                }
                matched_builtin = true;
                logs.push((parser_index, path.clone()));
                match tail_file_incremental_cached(
                    &self.storage,
                    parser.as_ref(),
                    path,
                    &device_id,
                    CursorLookup::QueryStorage,
                    Some(&mut tail_cache),
                ) {
                    Ok(out) => {
                        report.files_scanned += 1;
                        report.events_inserted += out.events_inserted;
                        report.events_deduplicated += out.events_deduplicated;
                        report.rate_limits_updated += out.rate_limits_updated;
                        if out.events_inserted > 0 {
                            active_set.insert(parser.provider_id().to_string());
                        }
                        if out.events_inserted > 0 || out.rate_limits_updated > 0 {
                            let _ = self.storage.set_provider_sync_status(
                                parser.provider_id(),
                                Some(report.scanned_at_ms),
                                None,
                            );
                        }
                    }
                    Err(err) => {
                        let msg = format!("[{}] {}: {}", parser.provider_id(), path.display(), err);
                        let _ = self.storage.set_provider_sync_status(
                            parser.provider_id(),
                            Some(report.scanned_at_ms),
                            Some(&msg),
                        );
                        report.errors.push(msg);
                    }
                }
                break;
            }

            if !matched_builtin {
                for custom_parser in &custom_parsers {
                    if !custom_parser.matches_file(path)
                        || !path_under_parser_roots(path, custom_parser, None)
                    {
                        continue;
                    }
                    match tail_file_incremental_cached(
                        &self.storage,
                        custom_parser,
                        path,
                        &device_id,
                        CursorLookup::QueryStorage,
                        Some(&mut tail_cache),
                    ) {
                        Ok(out) => {
                            report.files_scanned += 1;
                            report.events_inserted += out.events_inserted;
                            report.events_deduplicated += out.events_deduplicated;
                            report.rate_limits_updated += out.rate_limits_updated;
                        }
                        Err(err) => {
                            report.errors.push(format!(
                                "[{}] {}: {}",
                                custom_parser.provider_id(),
                                path.display(),
                                err
                            ));
                        }
                    }
                    break;
                }
            }
        }

        if codex_index_dirty {
            if let Some((codex_idx, _)) = self
                .parsers
                .iter()
                .enumerate()
                .find(|(_, p)| p.provider_id() == provider_ids::CODEX)
            {
                let cfg = configs
                    .iter()
                    .find(|c| c.provider_id == provider_ids::CODEX);
                if cfg.is_none_or(|c| c.enabled) {
                    let codex_roots = &resolved_roots_by_parser[codex_idx];
                    if self.codex_session_index_changed(codex_roots) {
                        let index_titles = load_codex_session_index_titles(codex_roots);
                        if !index_titles.is_empty() {
                            let _ = self.storage.upsert_session_titles(&index_titles);
                        }
                    }
                }
            }
        }

        self.save_app_titles(&configs, &default_roots_by_parser, &device_id, &logs, false);

        report.active_providers = active_set.into_iter().collect();
        if report.events_inserted > 0 || report.rate_limits_updated > 0 || !report.errors.is_empty()
        {
            if let Ok(mut guard) = self.last_report.write() {
                *guard = Some(report.clone());
            }
        }
        Ok(report)
    }

    /// Save session names that do not arrive with new log lines: those apps keep in a database or a
    /// file of their own, and, after a start, those in logs an earlier version has already read.
    /// Unless `now` is set, a read shortly after the previous one is left to a later scan.
    fn save_app_titles(
        &self,
        configs: &[ProviderConfig],
        default_roots_by_parser: &[Vec<PathBuf>],
        device_id: &str,
        logs: &[(usize, PathBuf)],
        now: bool,
    ) {
        let Ok(mut app_titles) = self.app_titles.lock() else {
            return;
        };
        if !now && !app_titles.is_due() {
            return;
        }
        let first_read = app_titles.is_first_read();
        let beside_logs = logs
            .iter()
            .map(|(parser, path)| (&self.parsers[*parser], path))
            .filter(|(parser, path)| {
                (first_read || parser.keeps_name_beside_log()) && changed_recently(path)
            })
            .flat_map(|(parser, path)| read_session_names(parser.as_ref(), path, device_id))
            .collect();
        let disabled: Vec<String> = configs
            .iter()
            .filter(|c| !c.enabled)
            .map(|c| c.provider_id.clone())
            .collect();
        let antigravity_roots = self
            .parsers
            .iter()
            .enumerate()
            .find(|(_, p)| p.provider_id() == provider_ids::ANTIGRAVITY)
            .filter(|(_, p)| !disabled.iter().any(|d| d == p.provider_id()))
            .map(|(idx, p)| {
                let cfg = configs.iter().find(|c| c.provider_id == p.provider_id());
                parser_roots_with_defaults(&default_roots_by_parser[idx], cfg)
            })
            .unwrap_or_default();
        let titles = app_titles.changed(&antigravity_roots, beside_logs, disabled);
        match self.storage.upsert_session_titles(&titles) {
            Ok(_) => app_titles.mark_saved(titles),
            Err(_) => app_titles.forget(),
        }
    }

    fn codex_session_index_changed(&self, roots: &[PathBuf]) -> bool {
        let index_paths = codex_session_index_paths(roots);
        if index_paths.is_empty() {
            return false;
        }
        let Ok(mut guard) = self.codex_index_stat.lock() else {
            return true;
        };
        let mut any_changed = false;
        for path in index_paths {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            let len = meta.len();
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let prev = guard.get(&path).copied();
            if prev != Some((len, mtime_ns)) {
                guard.insert(path, (len, mtime_ns));
                any_changed = true;
            }
        }
        any_changed
    }

    /// Start background filesystem watcher (with 400ms debounce) + 60s fallback sweep.
    ///
    /// Must be called from within an active Tokio runtime context; callers outside a Tokio
    /// context should spawn [`Self::run_background_watcher`] onto their runtime handle.
    pub fn start_background_watcher(
        &self,
        shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        tokio::spawn(self.clone().run_background_watcher(shutdown_rx))
    }

    /// Run the background filesystem watcher loop (400ms debounce + 60s sweep) until shutdown.
    pub async fn run_background_watcher(self, shutdown_rx: tokio::sync::watch::Receiver<bool>) {
        self.run_background_watcher_with_hook(shutdown_rx, |_| {})
            .await;
    }

    /// Run the background filesystem watcher loop and invoke `on_scan` after each successful scan.
    pub async fn run_background_watcher_with_hook<F>(
        self,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
        on_scan: F,
    ) where
        F: Fn(&ScanReport) + Send + Sync + 'static,
    {
        let on_scan = Arc::new(on_scan);

        // Perform initial scan on startup without blocking UI boot.
        let c0 = self.clone();
        if let Ok(Ok(report)) = tokio::task::spawn_blocking(move || c0.scan_now()).await {
            on_scan(&report);
        }

        let notify_tx = self.dirty_notify.clone();
        let dirty_batch = self.dirty_batch.clone();
        let watcher_parsers = self.parsers.clone();
        let mut watcher_opt = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| {
                let Ok(ev) = res else {
                    return;
                };
                if matches!(ev.kind, EventKind::Access(_)) {
                    return;
                }
                let mut should_notify = false;
                if let Ok(mut batch) = dirty_batch.lock() {
                    if ev.paths.is_empty() || ev.paths.len() > 256 {
                        batch.full_rescan = true;
                        should_notify = true;
                    } else {
                        let is_dir_event = matches!(
                            ev.kind,
                            EventKind::Create(CreateKind::Folder)
                                | EventKind::Modify(ModifyKind::Name(_))
                        );
                        for p in &ev.paths {
                            if p.is_dir() {
                                if watcher_parsers.iter().all(|parser| parser.should_descend_dir(p)) {
                                    batch.full_rescan = true;
                                    should_notify = true;
                                }
                                continue;
                            }
                            if is_relevant_watcher_path(p, &watcher_parsers) {
                                batch.paths.insert(p.clone());
                                should_notify = true;
                            } else if is_dir_event && p.extension().is_none() {
                                batch.full_rescan = true;
                                should_notify = true;
                            }
                        }
                    }
                }
                if should_notify {
                    notify_tx.notify_one();
                }
            },
            notify::Config::default(),
        )
        .ok();

        let mut watched_roots: HashSet<(PathBuf, bool)> = HashSet::new();
        if let Some(ref mut watcher) = watcher_opt {
            for (root, recursive) in self.collect_watch_roots() {
                let mode = if recursive {
                    RecursiveMode::Recursive
                } else {
                    RecursiveMode::NonRecursive
                };
                if root.exists() && watcher.watch(&root, mode).is_ok() {
                    watched_roots.insert((root, recursive));
                }
            }
            if let Ok(mut w) = self.watcher_running.write() {
                *w = true;
            }
        }

        // With an active OS filesystem watcher, fallback sweeps only catch missed events/new roots;
        // use 5 minutes instead of 60s to keep idle laptops asleep, and consume the immediate t=0
        // tick so startup does not run two full scans back-to-back.
        let sweep_period = if watcher_opt.is_some() {
            Duration::from_secs(300)
        } else {
            Duration::from_secs(60)
        };
        let mut sweep_interval = tokio::time::interval(sweep_period);
        sweep_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        sweep_interval.tick().await;

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = self.dirty_notify.notified() => {
                    // Coalesce rapid append writes (400ms debounce) before running incremental scan.
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    let (full_rescan, paths) = match self.dirty_batch.lock() {
                        Ok(mut batch) => {
                            let full = batch.full_rescan;
                            batch.full_rescan = false;
                            let drained: Vec<PathBuf> = batch.paths.drain().collect();
                            (full, drained)
                        }
                        Err(_) => (true, Vec::new()),
                    };
                    if !full_rescan && paths.is_empty() {
                        continue;
                    }
                    let c = self.clone();
                    let scan_res = tokio::task::spawn_blocking(move || {
                        if full_rescan {
                            c.scan_now_internal(false)
                        } else {
                            c.scan_dirty_paths(&paths)
                        }
                    })
                    .await;
                    if let Ok(Ok(report)) = scan_res {
                        on_scan(&report);
                    }
                }
                _ = sweep_interval.tick() => {
                    if let Some(ref mut watcher) = watcher_opt {
                        for (root, recursive) in self.collect_watch_roots() {
                            let mode = if recursive {
                                RecursiveMode::Recursive
                            } else {
                                RecursiveMode::NonRecursive
                            };
                            if !watched_roots.contains(&(root.clone(), recursive))
                                && root.exists()
                                && watcher.watch(&root, mode).is_ok()
                            {
                                watched_roots.insert((root, recursive));
                            }
                        }
                    }
                    let c = self.clone();
                    if let Ok(Ok(report)) = tokio::task::spawn_blocking(move || c.scan_now_internal(false)).await {
                        on_scan(&report);
                    }
                }
            }
        }

        if let Ok(mut w) = self.watcher_running.write() {
            *w = false;
        }
    }

    fn collect_watch_roots(&self) -> Vec<(PathBuf, bool)> {
        let configs = self.storage.list_provider_configs().unwrap_or_default();
        let default_roots_by_parser = self.cached_default_roots(false);
        let mut roots: BTreeSet<(PathBuf, bool)> = BTreeSet::new();
        for (idx, parser) in self.parsers.iter().enumerate() {
            for r in &default_roots_by_parser[idx] {
                if parser.provider_id() == provider_ids::CODEX {
                    // Watch parent `~/.codex` non-recursively solely for `session_index.jsonl`,
                    // avoiding noisy recursive watches on `~/.codex/{tmp,cache,...}`.
                    if let Some(parent) = r.parent() {
                        roots.insert((parent.to_path_buf(), false));
                    }
                }
                roots.insert((r.clone(), true));
            }
            if let Some(cfg) = configs
                .iter()
                .find(|c| c.provider_id == parser.provider_id())
            {
                for custom in &cfg.custom_log_paths {
                    let p = PathBuf::from(custom);
                    if p.is_file() {
                        if let Some(parent) = p.parent() {
                            roots.insert((parent.to_path_buf(), false));
                        }
                    } else {
                        roots.insert((p, true));
                    }
                }
            }
        }
        if let Ok(custom_rules) = self.storage.list_custom_provider_rules() {
            for rule in custom_rules.into_iter().filter(|r| r.enabled) {
                for raw in rule.log_roots {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let p = PathBuf::from(trimmed);
                    if p.is_file() {
                        if let Some(parent) = p.parent() {
                            roots.insert((parent.to_path_buf(), false));
                        }
                    } else {
                        roots.insert((p, true));
                    }
                }
            }
        }
        roots.into_iter().collect()
    }
}

/// Whether a log was written to recently enough for its session to be listed as recent work.
fn changed_recently(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < Duration::from_secs(1_800)))
}

fn is_relevant_watcher_path(path: &Path, parsers: &[Arc<dyn ProviderLogParser>]) -> bool {
    if parsers.iter().any(|p| p.matches_file(path)) {
        return true;
    }
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("session_index.jsonl"))
    {
        return true;
    }
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jsonl" | "ndjson" | "log"))
}

/// Default and user-configured log locations of a provider.
fn parser_roots(parser: &dyn ProviderLogParser, config: Option<&ProviderConfig>) -> Vec<PathBuf> {
    let defaults = parser.default_roots();
    parser_roots_with_defaults(&defaults, config)
}

fn parser_roots_with_defaults(
    defaults: &[PathBuf],
    config: Option<&ProviderConfig>,
) -> Vec<PathBuf> {
    let custom = config.into_iter().flat_map(|c| &c.custom_log_paths);
    defaults
        .iter()
        .cloned()
        .chain(custom.map(|p| p.trim()).filter(|p| !p.is_empty()).map(PathBuf::from))
        .collect()
}

fn path_under_roots(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path == root || path.starts_with(root))
}

fn path_under_parser_roots(
    path: &Path,
    parser: &dyn ProviderLogParser,
    config: Option<&ProviderConfig>,
) -> bool {
    let roots = parser_roots(parser, config);
    path_under_roots(path, &roots)
}

/// Discover matching log files for a provider across default and user-configured paths.
pub fn discover_files_for_parser(
    parser: &dyn ProviderLogParser,
    config: Option<&ProviderConfig>,
) -> Vec<PathBuf> {
    let roots = parser_roots(parser, config);
    discover_files_in_roots(parser, &roots)
}

fn discover_files_in_roots(parser: &dyn ProviderLogParser, roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut matched = BTreeSet::new();
    for root in roots {
        if !root.exists() {
            continue;
        }
        if root.is_file() {
            if parser.matches_file(root) {
                matched.insert(root.clone());
            }
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !e.file_type().is_dir() || e.depth() == 0 || parser.should_descend_dir(e.path()))
            .filter_map(Result::ok)
        {
            if entry.file_type().is_file() && parser.matches_file(entry.path()) {
                matched.insert(entry.into_path());
            }
        }
    }

    matched.into_iter().collect()
}

/// Helper to test whether a single path would be accepted by any Phase 1 parser.
pub fn path_matches_provider(parser: &dyn ProviderLogParser, path: &Path) -> bool {
    parser.matches_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DirScopedParser {
        root: PathBuf,
    }

    impl ProviderLogParser for DirScopedParser {
        fn provider_id(&self) -> &str {
            provider_ids::CLAUDE_CODE
        }

        fn default_roots(&self) -> Vec<PathBuf> {
            vec![self.root.clone()]
        }

        fn matches_file(&self, path: &Path) -> bool {
            path.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
        }

        fn init_context(
            &self,
            path: &Path,
            device_id: &str,
        ) -> crate::providers::FileParseContext {
            ClaudeCodeParser::new().init_context(path, device_id)
        }

        fn parse_line(
            &self,
            line: &str,
            ctx: &mut crate::providers::FileParseContext,
        ) -> Option<crate::providers::ParsedLineResult> {
            ClaudeCodeParser::new().parse_line(line, ctx)
        }
    }

    #[test]
    fn scan_dirty_paths_only_tails_specified_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let f1 = dir.path().join("dirty.jsonl");
        let f2 = dir.path().join("untouched.jsonl");
        let line1 = "{\"type\":\"assistant\",\"sessionId\":\"s1\",\"timestamp\":\"2026-11-16T01:00:00Z\",\"message\":{\"id\":\"m1\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":20}}}\n";
        let line2 = "{\"type\":\"assistant\",\"sessionId\":\"s2\",\"timestamp\":\"2026-11-16T01:01:00Z\",\"message\":{\"id\":\"m2\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":200,\"output_tokens\":40}}}\n";
        std::fs::write(&f1, line1).expect("write f1");
        std::fs::write(&f2, line2).expect("write f2");

        let storage = Storage::open_in_memory().expect("db");
        let coord = CollectorCoordinator::with_parsers(
            storage,
            vec![Arc::new(DirScopedParser {
                root: dir.path().to_path_buf(),
            })],
        );

        let report = coord.scan_dirty_paths(std::slice::from_ref(&f1)).expect("scan dirty");
        assert_eq!(report.files_scanned, 1);
        assert_eq!(report.events_inserted, 1);
    }

    /// A real parser that only looks below a test folder.
    struct RootedAt<P>(P, PathBuf);

    impl<P: ProviderLogParser> ProviderLogParser for RootedAt<P> {
        fn provider_id(&self) -> &str {
            self.0.provider_id()
        }

        fn default_roots(&self) -> Vec<PathBuf> {
            vec![self.1.clone()]
        }

        fn matches_file(&self, path: &Path) -> bool {
            self.0.matches_file(path)
        }

        fn keeps_name_beside_log(&self) -> bool {
            self.0.keeps_name_beside_log()
        }

        fn init_context(&self, path: &Path, device_id: &str) -> crate::providers::FileParseContext {
            self.0.init_context(path, device_id)
        }

        fn parse_line(
            &self,
            line: &str,
            ctx: &mut crate::providers::FileParseContext,
        ) -> Option<crate::providers::ParsedLineResult> {
            self.0.parse_line(line, ctx)
        }
    }

    #[test]
    fn finds_names_of_logs_that_have_no_new_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let claude = dir.path().join("claude");
        let kimi = dir.path().join("kimi").join("sessions").join("ws").join("k1");
        std::fs::create_dir_all(&claude).expect("mkdir");
        std::fs::create_dir_all(&kimi).expect("mkdir");
        std::fs::write(
            claude.join("c1.jsonl"),
            concat!(
                r#"{"type":"user","sessionId":"c1","timestamp":"2026-12-20T10:00:00Z","message":{"role":"user","content":"first message"}}"#,
                "\n",
                r#"{"type":"ai-title","aiTitle":"Name in the log","sessionId":"c1"}"#,
                "\n",
            ),
        )
        .expect("write");
        std::fs::write(kimi.join("wire.jsonl"), "{\"role\":\"user\",\"content\":\"first message\"}\n")
            .expect("write");

        let db = dir.path().join("test.db");
        let storage = Storage::open_file(&db).expect("db");
        let started = || {
            CollectorCoordinator::with_parsers(
                storage.clone(),
                vec![
                    Arc::new(RootedAt(ClaudeCodeParser::new(), claude.clone())),
                    Arc::new(RootedAt(KimiCodeParser::new(), dir.path().join("kimi"))),
                ],
            )
        };
        let titles = || -> Vec<String> {
            let conn = rusqlite::Connection::open(&db).expect("open");
            let mut stmt = conn
                .prepare("SELECT title FROM session_titles ORDER BY session_key")
                .expect("query");
            let rows = stmt.query_map([], |r| r.get(0)).expect("rows");
            rows.collect::<rusqlite::Result<_>>().expect("titles")
        };
        let running = started();
        running.scan_now().expect("scan");
        assert_eq!(titles(), ["Name in the log", "first message"]);

        // Kimi names the session after its last line was read.
        std::fs::write(kimi.join("state.json"), r#"{"title":"Name in Kimi"}"#).expect("write");
        running.scan_now().expect("scan");
        assert_eq!(titles(), ["Name in the log", "Name in Kimi"]);

        // An earlier version read the log to its end but did not know about names.
        rusqlite::Connection::open(&db)
            .and_then(|conn| {
                conn.execute("UPDATE session_titles SET title = 'first message', source = 'derived'", [])
            })
            .expect("downgrade");
        started().scan_now().expect("scan");
        assert_eq!(titles(), ["Name in the log", "Name in Kimi"]);
    }
}
