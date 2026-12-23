use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

use chrono::Utc;
use sha2::{Digest, Sha256};
use tokvane_core::domain::{
    is_session_name, CursorResumeMeta, IngestionCursor, NormalizedUsageEvent,
    ObservedRateLimitWindow, ProviderBalanceSnapshot, SessionTitleRecord,
};
use tokvane_core::Storage;

use crate::error::CollectorResult;
use crate::providers::{bytes_contains, may_hold_session_name, FileParseContext, ProviderLogParser};

const FLUSH_BATCH_EVENTS: usize = 4_000;
const READ_BUF_CAPACITY: usize = 64 * 1024;
const WARMUP_TAIL_BYTES: u64 = 64 * 1024;
const HEADER_SCAN_MAX_BYTES: u64 = 2 * 1024 * 1024;
const HEADER_SCAN_MAX_LINES: usize = 256;
const MAX_CACHED_PARSE_CONTEXTS: usize = 128;

/// Cursor lookup strategy for incremental tailing.
pub enum CursorLookup<'a> {
    QueryStorage,
    Preloaded(Option<&'a IngestionCursor>),
    PreloadedWithMeta(Option<(&'a IngestionCursor, &'a CursorResumeMeta)>),
}

#[derive(Debug, Clone)]
struct CachedFileStat {
    len: u64,
    mtime_ns: u128,
    created_ns: u128,
    file_identity: String,
    byte_offset: u64,
}

#[derive(Debug)]
struct CachedParseContext {
    file_identity: String,
    committed_offset: u64,
    device_id: String,
    ctx: FileParseContext,
    last_used_seq: u64,
}

/// In-memory cache shared across scans to avoid reopening unchanged files and
/// rebuilding parser warmup state for active log files on every append.
#[derive(Debug, Default)]
pub struct TailCache {
    stat_cache: HashMap<String, CachedFileStat>,
    parse_contexts: HashMap<String, CachedParseContext>,
    access_seq: u64,
}

impl TailCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn prune_missing_paths(&mut self, live_paths: &HashSet<String>) {
        self.stat_cache.retain(|k, _| live_paths.contains(k));
        self.parse_contexts.retain(|k, _| live_paths.contains(k));
    }

    fn is_unchanged(
        &self,
        source_path: &str,
        file_len: u64,
        mtime_ns: u128,
        created_ns: u128,
        existing_cursor: Option<&IngestionCursor>,
    ) -> bool {
        let Some(cur) = existing_cursor else {
            return false;
        };
        let Some(stat) = self.stat_cache.get(source_path) else {
            return false;
        };
        stat.len == file_len
            && stat.mtime_ns == mtime_ns
            && stat.created_ns == created_ns
            && cur.file_identity == stat.file_identity
            && cur.byte_offset == stat.byte_offset
            && cur.byte_offset >= file_len
    }

    fn record_stat(
        &mut self,
        source_path: &str,
        len: u64,
        mtime_ns: u128,
        created_ns: u128,
        file_identity: &str,
        byte_offset: u64,
    ) {
        self.stat_cache.insert(
            source_path.to_string(),
            CachedFileStat {
                len,
                mtime_ns,
                created_ns,
                file_identity: file_identity.to_string(),
                byte_offset,
            },
        );
    }

    fn take_matching_context(
        &mut self,
        source_path: &str,
        file_identity: &str,
        start_offset: u64,
        device_id: &str,
    ) -> Option<FileParseContext> {
        let entry = self.parse_contexts.remove(source_path)?;
        if entry.file_identity == file_identity
            && entry.committed_offset == start_offset
            && entry.device_id == device_id
        {
            let mut ctx = entry.ctx;
            ctx.lock_non_explicit_title = true;
            Some(ctx)
        } else {
            None
        }
    }

    fn store_context(
        &mut self,
        source_path: &str,
        file_identity: String,
        committed_offset: u64,
        device_id: &str,
        ctx: FileParseContext,
    ) {
        self.access_seq = self.access_seq.wrapping_add(1);
        let seq = self.access_seq;
        if !self.parse_contexts.contains_key(source_path)
            && self.parse_contexts.len() >= MAX_CACHED_PARSE_CONTEXTS
        {
            if let Some(evict_key) = self
                .parse_contexts
                .iter()
                .min_by_key(|(_, v)| v.last_used_seq)
                .map(|(k, _)| k.clone())
            {
                self.parse_contexts.remove(&evict_key);
            }
        }
        self.parse_contexts.insert(
            source_path.to_string(),
            CachedParseContext {
                file_identity,
                committed_offset,
                device_id: device_id.to_string(),
                ctx,
                last_used_seq: seq,
            },
        );
    }
}

fn meta_timestamps_ns(meta: &Metadata) -> (u128, u128) {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let created_ns = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (mtime_ns, created_ns)
}

#[derive(Debug, Clone, Default)]
pub struct TailFileOutcome {
    pub bytes_read: u64,
    pub lines_processed: usize,
    pub events_inserted: usize,
    pub events_deduplicated: usize,
    pub rate_limits_updated: usize,
    pub reset_detected: bool,
}

/// Open a log file strictly read-only with full Windows shared access so host CLIs/IDEs
/// are never blocked from appending, renaming, or rotating the file.
pub fn open_shared_readonly(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ (1) | FILE_SHARE_WRITE (2) | FILE_SHARE_DELETE (4)
        opts.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    opts.open(path)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

type OpenedFileIdentity = (File, String, u64, u128, u128);

/// Open a file read-only and compute a stable identity from creation timestamp (when available) +
/// SHA-256 of the first complete `\n`-terminated line. Returns `None` if empty or no complete line
/// has been written yet. Reuses the opened `File` handle for subsequent tailing.
fn open_and_compute_file_identity(
    path: &Path,
) -> CollectorResult<Option<OpenedFileIdentity>> {
    let mut file = open_shared_readonly(path)?;
    let meta = file.metadata()?;
    let file_len = meta.len();
    if file_len == 0 {
        return Ok(None);
    }

    let (mtime_ns, created_ns) = meta_timestamps_ns(&meta);

    let first_line = {
        let mut reader = BufReader::with_capacity(8192, &mut file);
        let mut buf = Vec::new();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 || !buf.ends_with(b"\n") {
            // First line is still mid-write; wait until newline lands.
            return Ok(None);
        }
        buf
    };

    let line_hash = sha256_hex(&first_line);
    let identity = format!("{created_ns}:{}", &line_hash[..24]);
    Ok(Some((file, identity, file_len, mtime_ns, created_ns)))
}

/// Incrementally tail a single JSONL log file using byte-offset resume cursors,
/// streaming buffered I/O, partial-trailing-line safety, and atomic SQLite ingestion.
pub fn tail_file_incremental(
    storage: &Storage,
    parser: &dyn ProviderLogParser,
    path: &Path,
    device_id: &str,
) -> CollectorResult<TailFileOutcome> {
    tail_file_incremental_cached(
        storage,
        parser,
        path,
        device_id,
        CursorLookup::QueryStorage,
        None,
    )
}

/// Incremental tailer with optional preloaded cursor and in-memory [`TailCache`] fast path.
pub fn tail_file_incremental_cached(
    storage: &Storage,
    parser: &dyn ProviderLogParser,
    path: &Path,
    device_id: &str,
    cursor_lookup: CursorLookup<'_>,
    mut cache: Option<&mut TailCache>,
) -> CollectorResult<TailFileOutcome> {
    let source_path = path.to_string_lossy().to_string();
    let (existing_cursor, existing_meta): (Option<IngestionCursor>, Option<CursorResumeMeta>) =
        match cursor_lookup {
            CursorLookup::QueryStorage => match storage.get_cursor_with_resume_meta(&source_path)? {
                Some((cur, meta)) => (Some(cur), Some(meta)),
                None => (None, None),
            },
            CursorLookup::Preloaded(opt) => (opt.cloned(), None),
            CursorLookup::PreloadedWithMeta(opt) => match opt {
                Some((cur, meta)) => (Some(cur.clone()), Some(meta.clone())),
                None => (None, None),
            },
        };

    // Fast path: check in-memory TailCache OR persisted cursor stat metadata via a single stat()
    // so unchanged historical logs never need open() + read() + SHA-256 on startup or sweeps.
    if existing_cursor.is_some() && (cache.is_some() || existing_meta.is_some()) {
        let meta = std::fs::metadata(path)?;
        let file_len = meta.len();
        if file_len == 0 {
            return Ok(TailFileOutcome::default());
        }
        let (mtime_ns, created_ns) = meta_timestamps_ns(&meta);
        if let Some(ref c) = cache {
            if c.is_unchanged(
                &source_path,
                file_len,
                mtime_ns,
                created_ns,
                existing_cursor.as_ref(),
            ) {
                return Ok(TailFileOutcome::default());
            }
        }
        if let (Some(cur), Some(rmeta)) = (existing_cursor.as_ref(), existing_meta.as_ref()) {
            if rmeta.file_len == Some(file_len)
                && rmeta.mtime_ns == Some(mtime_ns)
                && rmeta.created_ns == Some(created_ns)
                && cur.byte_offset >= file_len
            {
                if let Some(ref mut c) = cache {
                    c.record_stat(
                        &source_path,
                        file_len,
                        mtime_ns,
                        created_ns,
                        &cur.file_identity,
                        cur.byte_offset,
                    );
                }
                return Ok(TailFileOutcome::default());
            }
        }
    }

    let Some((mut file, file_identity, file_len, mtime_ns, created_ns)) =
        open_and_compute_file_identity(path)?
    else {
        return Ok(TailFileOutcome::default());
    };

    let mut reset_detected = false;
    let mut start_offset: u64 = 0;
    let mut last_line_hash = String::new();

    if let Some(cur) = &existing_cursor {
        if file_len < cur.byte_offset || file_identity != cur.file_identity {
            // File truncated or rotated: rewind safely and rely on `event_id` deduplication.
            reset_detected = true;
            start_offset = 0;
        } else {
            start_offset = cur.byte_offset;
            last_line_hash = cur.last_line_hash.clone();
        }
    }

    if !reset_detected && start_offset >= file_len {
        if let Some(ref mut c) = cache {
            c.record_stat(
                &source_path,
                file_len,
                mtime_ns,
                created_ns,
                &file_identity,
                start_offset,
            );
        }
        return Ok(TailFileOutcome::default());
    }

    let mut raw_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut ctx = if !reset_detected && start_offset > 0 {
        if let Some(cached_ctx) = cache.as_mut().and_then(|c| {
            c.take_matching_context(&source_path, &file_identity, start_offset, device_id)
        }) {
            cached_ctx
        } else if let Some(resume_json) = existing_meta
            .as_ref()
            .and_then(|m| m.resume_state_json.as_deref())
        {
            // Fast O(1) cold resume: restore durable parser state and replay ONLY the final
            // <=64 KB slice before `start_offset` to rebuild transient streaming/delta state.
            let mut restored = FileParseContext {
                file_path: source_path.clone(),
                device_id: device_id.to_string(),
                ..Default::default()
            };
            if restored.apply_resume_state_json(resume_json) && restored.line_number > 0 {
                replay_trailing_warmup_only(&mut file, parser, start_offset, &mut raw_buf, &mut restored)?;
                restored
            } else {
                let mut rebuilt = parser.init_context(path, device_id);
                reconstruct_context_to_offset(&mut file, parser, start_offset, &mut raw_buf, &mut rebuilt)?;
                rebuilt
            }
        } else {
            let mut rebuilt = parser.init_context(path, device_id);
            reconstruct_context_to_offset(&mut file, parser, start_offset, &mut raw_buf, &mut rebuilt)?;
            rebuilt
        }
    } else {
        if let Some(ref mut c) = cache {
            c.parse_contexts.remove(&source_path);
        }
        parser.init_context(path, device_id)
    };
    // Refresh Cindy Codex login-sharing status once per incremental read pass (not per line)
    // so account switches or auth.json relinks take effect immediately while keeping path checks cached.
    ctx.codex_shared_since_ms = None;
    ctx.codex_login = None;

    file.seek(SeekFrom::Start(start_offset))?;
    let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, file);

    let mut committed_offset = start_offset;
    let mut lines_processed = 0usize;
    let mut events_inserted = 0usize;
    let mut events_deduplicated = 0usize;
    let mut rate_limits_updated = 0usize;
    let mut last_line_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut has_new_line_hash = false;

    let mut pending_events: Vec<NormalizedUsageEvent> = Vec::with_capacity(FLUSH_BATCH_EVENTS);
    let mut pending_rates: Vec<ObservedRateLimitWindow> = Vec::new();
    let mut pending_titles: Vec<SessionTitleRecord> = Vec::new();
    let mut latest_balance: Option<(ProviderBalanceSnapshot, Option<i64>)> = None;
    // Account of `latest_balance`, if known. Such a balance needs no cycle to tell whose it is.
    let mut balance_account_key: Option<String> = None;

    loop {
        raw_buf.clear();
        let read_len = reader.read_until(b'\n', &mut raw_buf)?;
        if read_len == 0 {
            break;
        }
        if !raw_buf.ends_with(b"\n") {
            // Incomplete line currently being written by host tool; stop before advancing offset.
            break;
        }

        committed_offset += read_len as u64;
        lines_processed += 1;

        let line_str = String::from_utf8_lossy(&raw_buf);
        let prev_cycle_before_line = ctx.last_long_cycle_reset_ms;
        if let Some(parsed) = parser.parse_line(&line_str, &mut ctx) {
            if let Some(ev) = parsed.event {
                pending_events.push(ev);
            }
            let line_long_cycle = parsed.rate_limits.iter().find_map(|rl| {
                tokvane_core::account_quota::informative_long_cycle_reset_ms(rl).map(|reset_ms| {
                    let dur_ms = rl
                        .window_minutes
                        .filter(|&m| m >= 9_600)
                        .map(|m| m.saturating_mul(60_000))
                        .unwrap_or_else(|| {
                            let lower = rl.window_name.to_ascii_lowercase();
                            if lower.contains("month") || lower.contains("30d") {
                                30 * 86_400_000
                            } else {
                                7 * 86_400_000
                            }
                        });
                    (rl.observed_at_ms, reset_ms, dur_ms)
                })
            });
            if !parsed.rate_limits.is_empty() {
                if parsed.balance.is_none() && balance_account_key.is_none() {
                    if let Some((obs_ms, new_reset, dur_ms)) = line_long_cycle {
                        let tol_ms = if dur_ms <= 8 * 86_400_000 {
                            60_000
                        } else {
                            2 * 86_400_000
                        };
                        let new_start_ms = new_reset.saturating_sub(dur_ms);
                        let mut clear_prev = false;
                        if let Some((prev_bal, bal_cycle)) = latest_balance.as_mut() {
                            if prev_bal.fetched_at_ms <= obs_ms {
                                match (*bal_cycle).or(prev_cycle_before_line) {
                                    Some(prev_reset) => {
                                        if (prev_reset - new_reset).abs() <= 5_000 {
                                            *bal_cycle = Some(new_reset);
                                        } else if prev_reset > obs_ms.saturating_add(5_000)
                                            || (prev_reset > new_start_ms.saturating_add(tol_ms)
                                                && prev_reset < new_reset.saturating_sub(5_000))
                                        {
                                            clear_prev = true;
                                        } else {
                                            // Natural consecutive rollover in the same batch.
                                            *bal_cycle = Some(new_reset);
                                        }
                                    }
                                    None => {
                                        if new_start_ms.saturating_add(tol_ms)
                                            < prev_bal.fetched_at_ms
                                        {
                                            clear_prev = true;
                                        } else {
                                            *bal_cycle = Some(new_reset);
                                        }
                                    }
                                }
                            }
                        }
                        if clear_prev {
                            latest_balance = None;
                        }
                    } else if ctx.last_long_cycle_reset_ms.is_none() {
                        if let Some(obs_ms) = parsed.rate_limits.iter().find_map(|rl| {
                            tokvane_core::account_quota::is_long_cycle_observed_window(
                                &rl.window_name,
                                rl.window_minutes,
                            )
                            .then_some(rl.observed_at_ms)
                        }) {
                            if let Some((prev_bal, bal_cycle)) = latest_balance.as_ref() {
                                let effective_bal_cycle = (*bal_cycle).or(prev_cycle_before_line);
                                if prev_bal.fetched_at_ms <= obs_ms
                                    && effective_bal_cycle
                                        .is_some_and(|prev_reset| prev_reset > obs_ms.saturating_add(5_000))
                                {
                                    latest_balance = None;
                                }
                            }
                        }
                    }
                }
                pending_rates.extend(parsed.rate_limits);
            }
            if let Some(bal) = parsed.balance {
                let bal_cycle = line_long_cycle
                    .map(|(_, r, _)| r)
                    .or(ctx.last_long_cycle_reset_ms);
                let is_newer = latest_balance
                    .as_ref()
                    .is_none_or(|(prev, _)| bal.fetched_at_ms >= prev.fetched_at_ms);
                if is_newer {
                    latest_balance = Some((bal, bal_cycle));
                    balance_account_key.clone_from(&ctx.quota_account_key);
                }
            }
        }
        drop(line_str);
        // Zero-copy swap so we only trim & hash the final line once per batch flush.
        std::mem::swap(&mut raw_buf, &mut last_line_buf);
        has_new_line_hash = true;

        if let Some(title_rec) = ctx.take_session_title_record(parser.provider_id()) {
            pending_titles.push(title_rec);
        }

        if pending_events.len() >= FLUSH_BATCH_EVENTS {
            if has_new_line_hash {
                let trimmed = String::from_utf8_lossy(&last_line_buf);
                last_line_hash = sha256_hex(trimmed.trim().as_bytes());
                has_new_line_hash = false;
            }
            let batch_events = parser.finalize_batch(std::mem::take(&mut pending_events));
            let batch_rates = std::mem::take(&mut pending_rates);
            let batch_titles = std::mem::take(&mut pending_titles);
            let batch_rate_count = batch_rates.len();
            let cursor = IngestionCursor {
                source_path: source_path.clone(),
                provider_id: parser.provider_id().to_string(),
                file_identity: file_identity.clone(),
                byte_offset: committed_offset,
                last_line_hash: last_line_hash.clone(),
                updated_at_ms: Utc::now().timestamp_millis(),
            };
            let resume_meta = CursorResumeMeta {
                file_len: Some(file_len),
                mtime_ns: Some(mtime_ns),
                created_ns: Some(created_ns),
                resume_state_json: ctx.to_resume_state_json(),
            };
            let outcome = storage.ingest_events_with_cursor_meta_and_titles(
                &batch_events,
                Some(&cursor),
                Some(&resume_meta),
                &batch_rates,
                &batch_titles,
            )?;
            if let Some((bal, bal_cycle)) = latest_balance.take() {
                let _ = storage.upsert_logged_balance_if_newer(
                    &bal,
                    bal_cycle,
                    balance_account_key.take().as_deref(),
                );
            }
            events_inserted += outcome.inserted;
            events_deduplicated += outcome.deduplicated;
            rate_limits_updated += batch_rate_count;
        }
    }

    if let Some(title_rec) = ctx.take_session_title_record(parser.provider_id()) {
        pending_titles.push(title_rec);
    }

    if committed_offset > start_offset
        || reset_detected
        || !pending_events.is_empty()
        || !pending_rates.is_empty()
        || !pending_titles.is_empty()
        || latest_balance.is_some()
    {
        if has_new_line_hash {
            let trimmed = String::from_utf8_lossy(&last_line_buf);
            last_line_hash = sha256_hex(trimmed.trim().as_bytes());
        }
        let final_events = parser.finalize_batch(pending_events);
        let final_rate_count = pending_rates.len();
        let cursor = IngestionCursor {
            source_path: source_path.clone(),
            provider_id: parser.provider_id().to_string(),
            file_identity: file_identity.clone(),
            byte_offset: committed_offset,
            last_line_hash,
            updated_at_ms: Utc::now().timestamp_millis(),
        };
        let resume_meta = CursorResumeMeta {
            file_len: Some(file_len),
            mtime_ns: Some(mtime_ns),
            created_ns: Some(created_ns),
            resume_state_json: ctx.to_resume_state_json(),
        };
        let outcome = storage.ingest_events_with_cursor_meta_and_titles(
            &final_events,
            Some(&cursor),
            Some(&resume_meta),
            &pending_rates,
            &pending_titles,
        )?;
        if let Some((bal, bal_cycle)) = latest_balance.take() {
            let _ = storage.upsert_logged_balance_if_newer(
                &bal,
                bal_cycle,
                balance_account_key.take().as_deref(),
            );
        }
        events_inserted += outcome.inserted;
        events_deduplicated += outcome.deduplicated;
        rate_limits_updated += final_rate_count;
    }

    if let Some(c) = cache {
        c.record_stat(
            &source_path,
            file_len,
            mtime_ns,
            created_ns,
            &file_identity,
            committed_offset,
        );
        c.store_context(&source_path, file_identity, committed_offset, device_id, ctx);
    }

    Ok(TailFileOutcome {
        bytes_read: committed_offset.saturating_sub(start_offset),
        lines_processed,
        events_inserted,
        events_deduplicated,
        rate_limits_updated,
        reset_detected,
    })
}

/// Names of the sessions in a log that was read before, without touching its usage or cursor.
pub(crate) fn read_session_names(
    parser: &dyn ProviderLogParser,
    path: &Path,
    device_id: &str,
) -> Vec<SessionTitleRecord> {
    let mut ctx = parser.init_context(path, device_id);
    let beside_log = parser.keeps_name_beside_log();
    let has_name = |ctx: &FileParseContext| {
        ctx.session_title.as_ref().is_some_and(|(_, source, _)| is_session_name(source))
    };
    if beside_log && !has_name(&ctx) {
        return Vec::new();
    }
    ctx.lock_non_explicit_title = true;
    let mut names = Vec::new();
    let Ok(file) = open_shared_readonly(path) else {
        return names;
    };
    let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, file);
    let mut line = Vec::new();
    let (mut lines, mut bytes) = (0usize, 0u64);
    while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) && line.ends_with(b"\n") {
        if let Some(id) = parser.logged_session_id(&line) {
            if ctx.session_id_logged && id != ctx.session_id {
                names.extend(ctx.take_session_title_record(parser.provider_id()));
            }
            ctx.enter_session(&id);
            ctx.lock_non_explicit_title = true;
            if beside_log {
                // The name is known already; only the id used for the usage was missing.
                break;
            }
        }
        if !beside_log && may_hold_session_name(&line) {
            let _ = parser.parse_line(&String::from_utf8_lossy(&line), &mut ctx);
        }
        lines += 1;
        bytes += line.len() as u64;
        if beside_log && (lines >= HEADER_SCAN_MAX_LINES || bytes >= HEADER_SCAN_MAX_BYTES) {
            break;
        }
        line.clear();
    }
    names.extend(ctx.take_session_title_record(parser.provider_id()));
    names.retain(|record| is_session_name(&record.source));
    names
}

/// Replay only the final <=64 KB before `start_offset` when durable parser state was restored
/// from SQLite, preserving exact `line_number` and transient turn/delta state in O(1) time.
fn replay_trailing_warmup_only(
    file: &mut File,
    parser: &dyn ProviderLogParser,
    start_offset: u64,
    raw_buf: &mut Vec<u8>,
    ctx: &mut FileParseContext,
) -> CollectorResult<()> {
    let target_line_number = ctx.line_number;
    let saved_title = ctx.session_title.clone();
    let saved_emitted_sid = ctx.last_emitted_title_session_id.clone();
    let saved_codex_totals = ctx.last_codex_totals;
    let saved_context_tokens = ctx.last_context_tokens;

    let mut warmup_pos = start_offset.saturating_sub(WARMUP_TAIL_BYTES);
    file.seek(SeekFrom::Start(warmup_pos))?;
    let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, &mut *file);
    if warmup_pos > 0 {
        raw_buf.clear();
        let skipped = reader.read_until(b'\n', raw_buf)?;
        if skipped == 0 || warmup_pos + (skipped as u64) > start_offset {
            ctx.line_number = target_line_number;
            return Ok(());
        }
        warmup_pos += skipped as u64;
    }

    let mut lines: Vec<Vec<u8>> = Vec::new();
    while warmup_pos < start_offset {
        raw_buf.clear();
        let n = reader.read_until(b'\n', raw_buf)?;
        if n == 0 || warmup_pos + (n as u64) > start_offset || !raw_buf.ends_with(b"\n") {
            break;
        }
        warmup_pos += n as u64;
        lines.push(raw_buf.clone());
    }

    ctx.line_number = target_line_number.saturating_sub(lines.len() as u64);
    ctx.lock_non_explicit_title = true;
    for line_bytes in &lines {
        let line_str = String::from_utf8_lossy(line_bytes);
        let _ = parser.parse_line(&line_str, ctx);
    }
    ctx.line_number = target_line_number;
    // Preserve persisted final cumulative baselines so partial warmup windows never regress them
    // to an earlier intermediate line or lose them after >64 KB of non-usage log output.
    if saved_codex_totals.is_some() {
        ctx.last_codex_totals = saved_codex_totals;
    }
    if saved_context_tokens.is_some() {
        ctx.last_context_tokens = saved_context_tokens;
    }
    // Restore persisted title dirty/emitted tracking so warmup replay does not re-emit unchanged titles.
    if ctx.session_title == saved_title {
        ctx.session_title_dirty = false;
        ctx.last_emitted_title_session_id = saved_emitted_sid;
    }
    Ok(())
}

fn reconstruct_context_to_offset(
    file: &mut File,
    parser: &dyn ProviderLogParser,
    start_offset: u64,
    raw_buf: &mut Vec<u8>,
    ctx: &mut FileParseContext,
) -> CollectorResult<()> {
    // 1. Lightweight header pass to restore session_id, project_label, initial model, and session title.
    file.seek(SeekFrom::Start(0))?;
    let header_limit = start_offset.min(HEADER_SCAN_MAX_BYTES);
    let mut header_pos = 0u64;
    let mut header_lines = 0usize;
    let warmup_start = start_offset.saturating_sub(WARMUP_TAIL_BYTES);
    // First line boundary at or after `warmup_start`, with the number of lines before it. Warmup
    // replays from there under real line numbers: parsers fall back to the line number for event
    // ids, and those must match the ids of a full read (or an earlier resume) of the same file.
    let mut warmup_from = (warmup_start == 0).then_some((0u64, 0u64));
    let mut cumulative_at_warmup_start: Option<(Option<crate::providers::CodexRawTotals>, Option<i64>)> =
        (warmup_start == 0).then_some((None, None));
    {
        let mut header_reader = BufReader::with_capacity(READ_BUF_CAPACITY, &mut *file);
        while header_pos < header_limit && header_lines < HEADER_SCAN_MAX_LINES {
            raw_buf.clear();
            let n = header_reader.read_until(b'\n', raw_buf)?;
            if n == 0 || header_pos + (n as u64) > start_offset || !raw_buf.ends_with(b"\n") {
                break;
            }
            header_pos += n as u64;
            header_lines += 1;
            let line_str = String::from_utf8_lossy(raw_buf);
            let _ = parser.parse_line(&line_str, ctx);
            if warmup_from.is_none() && header_pos >= warmup_start {
                warmup_from = Some((header_pos, header_lines as u64));
                cumulative_at_warmup_start = Some((ctx.last_codex_totals, ctx.last_context_tokens));
            }
            if !ctx.session_id.trim().is_empty()
                && (ctx.session_title.is_some() || ctx.is_background_session)
                && ctx.current_model.is_some()
            {
                break;
            }
        }
    }

    // Prevent trailing warmup slice or mid-file tail lines from capturing a late turn as the
    // session's opening sentence (explicit renames & background markers remain allowed).
    ctx.lock_non_explicit_title = true;

    // 1b. Fast byte pre-filtered scan across any gap [header_pos, warmup_start) so mid-file
    // model switches, turn_context, rate_limits, and cumulative token baselines >64 KB before
    // start_offset are never missed on legacy cursors lacking `resume_state_json`.
    let mut scanned = (header_pos, header_lines as u64);
    if warmup_start > header_pos {
        file.seek(SeekFrom::Start(header_pos))?;
        let mut mid_pos = header_pos;
        let mut mid_reader = BufReader::with_capacity(READ_BUF_CAPACITY, &mut *file);
        while mid_pos < warmup_start {
            raw_buf.clear();
            let n = mid_reader.read_until(b'\n', raw_buf)?;
            if n == 0 || mid_pos + (n as u64) > start_offset || !raw_buf.ends_with(b"\n") {
                break;
            }
            mid_pos += n as u64;
            scanned = (mid_pos, scanned.1 + 1);
            let may_carry_state = bytes_contains(raw_buf, b"turn_context")
                || bytes_contains(raw_buf, b"\"model\"")
                || bytes_contains(raw_buf, b"Model Selection")
                || bytes_contains(raw_buf, b"rate_limits")
                || bytes_contains(raw_buf, b"total_token_usage")
                || bytes_contains(raw_buf, b"\"_usage\"");
            if may_carry_state || may_hold_session_name(raw_buf) {
                let line_str = String::from_utf8_lossy(raw_buf);
                let _ = parser.parse_line(&line_str, ctx);
            } else if let Some(id) = parser.logged_session_id(raw_buf) {
                // Later lines without an id belong to this session, as in a full read.
                ctx.enter_session(&id);
            }
        }
    }
    ctx.lock_non_explicit_title = true;

    // Clear transient timing/turn state before the trailing warmup slice right ahead of
    // start_offset, while preserving cumulative token baselines as of `warmup_pos` so lines
    // >64 KB before `start_offset` never reset Codex/Kimi deltas on legacy v26 cursors.
    ctx.last_prompt_ts_ms = None;
    ctx.last_step_ts_ms = None;
    ctx.active_message_turns.clear();
    if let Some((codex_totals, context_tokens)) = cumulative_at_warmup_start {
        ctx.last_codex_totals = codex_totals;
        ctx.last_context_tokens = context_tokens;
    }
    ctx.codex_first_output_ts_ms = None;
    ctx.codex_response_end_ts_ms = None;
    ctx.pending_antigravity_event = None;
    ctx.pending_kimi_step_event = None;
    let (mut warmup_pos, lines_before_warmup) = warmup_from.unwrap_or(scanned);
    ctx.line_number = lines_before_warmup;

    // 2. Trailing warmup slice (up to 64 KB immediately before start_offset) to reconstruct
    // ongoing prompt/turn timestamps, streaming chunk baselines, and cumulative delta checkpoints.
    file.seek(SeekFrom::Start(warmup_pos))?;
    let mut warmup_reader = BufReader::with_capacity(READ_BUF_CAPACITY, &mut *file);
    while warmup_pos < start_offset {
        raw_buf.clear();
        let n = warmup_reader.read_until(b'\n', raw_buf)?;
        if n == 0 || warmup_pos + (n as u64) > start_offset || !raw_buf.ends_with(b"\n") {
            break;
        }
        warmup_pos += n as u64;
        let line_str = String::from_utf8_lossy(raw_buf);
        let _ = parser.parse_line(&line_str, ctx);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::claude_code::ClaudeCodeParser;
    use std::io::Write;
    use tokvane_core::analytics::AnalyticsFilter;

    #[test]
    fn mid_file_tail_warmup_prevents_tps_spike_and_preserves_initial_session_title() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("sess-warmup.jsonl");
        let storage = Storage::open_in_memory().expect("db");
        let dev = storage.local_device().expect("device").device_id;
        let parser = ClaudeCodeParser::new();

        // Write header user prompt + bulk filler + active streaming chunk1
        let line1 = "{\"type\":\"user\",\"sessionId\":\"sess-warmup\",\"cwd\":\"C:/Projects/TokenVane\",\"timestamp\":\"2026-11-16T01:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":\"Investigate floating monitor TPS\"}}\n";
        let filler = "{\"type\":\"progress\",\"timestamp\":\"2026-11-16T01:00:01.000Z\",\"payload\":\"padding-line-for-offset-beyond-64kb\"}\n";
        let chunk1 = "{\"type\":\"assistant\",\"sessionId\":\"sess-warmup\",\"timestamp\":\"2026-11-16T01:05:00.000Z\",\"message\":{\"id\":\"msg_warm\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":500,\"output_tokens\":600}}}\n";

        {
            let mut f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&log_path)
                .expect("write initial");
            f.write_all(line1.as_bytes()).expect("l1");
            for _ in 0..700 {
                f.write_all(filler.as_bytes()).expect("fill");
            }
            f.write_all(chunk1.as_bytes()).expect("c1");
            f.flush().expect("flush");
        }

        let out1 = tail_file_incremental(&storage, &parser, &log_path, &dev).expect("tail 1");
        assert_eq!(out1.events_inserted, 1);

        // Append trailing flush chunk2 (600ms after chunk1 with only +5 tokens)
        let chunk2 = "{\"type\":\"assistant\",\"sessionId\":\"sess-warmup\",\"timestamp\":\"2026-11-16T01:05:00.600Z\",\"message\":{\"id\":\"msg_warm\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":500,\"output_tokens\":605}}}\n";
        {
            let mut f = OpenOptions::new().append(true).open(&log_path).expect("append");
            f.write_all(chunk2.as_bytes()).expect("c2");
            f.flush().expect("flush");
        }

        let out2 = tail_file_incremental(&storage, &parser, &log_path, &dev).expect("tail 2");
        assert_eq!(out2.lines_processed, 1);

        // Verify upgraded token count (605), NO 1000+ tok/s spike (latest_output_tps must be None), and initial title preserved
        let now_ms = chrono::DateTime::parse_from_rfc3339("2026-11-16T01:05:10.000Z")
            .expect("now ts")
            .timestamp_millis();
        let ov = storage
            .query_overview(
                &AnalyticsFilter {
                    start_ms: now_ms - 3_600_000,
                    end_ms: now_ms,
                    provider_id: None,
                    device_id: None,
                    tz_offset_minutes: 480,
                    all_time: false,
                },
                now_ms,
            )
            .expect("overview");
        assert_eq!(ov.active_sessions.len(), 1);
        assert_eq!(ov.active_sessions[0].output_tokens, 605);
        assert_eq!(ov.active_sessions[0].latest_output_tps, None);
        assert_eq!(
            ov.active_sessions[0].session_title.as_deref(),
            Some("Investigate floating monitor TPS")
        );
    }

    #[test]
    fn tail_cache_skips_unchanged_files_preserves_context_and_handles_cursor_reset() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("sess-cached.jsonl");
        let storage = Storage::open_in_memory().expect("db");
        let dev = storage.local_device().expect("device").device_id;
        let parser = ClaudeCodeParser::new();
        let mut cache = TailCache::new();

        let line1 = "{\"type\":\"user\",\"sessionId\":\"sess-cached\",\"cwd\":\"C:/Projects/TokenVane\",\"timestamp\":\"2026-11-16T01:00:00.000Z\",\"message\":{\"role\":\"user\",\"content\":\"Initial prompt title\"}}\n";
        let chunk1 = "{\"type\":\"assistant\",\"sessionId\":\"sess-cached\",\"timestamp\":\"2026-11-16T01:05:00.000Z\",\"message\":{\"id\":\"msg_c1\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":500,\"output_tokens\":600}}}\n";
        std::fs::write(&log_path, format!("{line1}{chunk1}")).expect("write initial");

        // 1. Cold start populates TailCache stat + parse_contexts.
        let out1 = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::QueryStorage,
            Some(&mut cache),
        )
        .expect("tail 1");
        assert_eq!(out1.events_inserted, 1);

        // 2. Unchanged file hits stat fast-path (0 lines, 0 bytes).
        let cursor = storage
            .get_cursor(&log_path.to_string_lossy())
            .expect("cursor")
            .expect("exists");
        let out_noop = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::Preloaded(Some(&cursor)),
            Some(&mut cache),
        )
        .expect("noop tail");
        assert_eq!(out_noop.lines_processed, 0);
        assert_eq!(out_noop.bytes_read, 0);

        // 3. Append trailing flush chunk2: hits cached FileParseContext and prevents TPS spike.
        let later_prompt = "{\"type\":\"user\",\"sessionId\":\"sess-cached\",\"timestamp\":\"2026-11-16T01:05:00.100Z\",\"message\":{\"role\":\"user\",\"content\":\"Second prompt should not steal title\"}}\n";
        let chunk2 = "{\"type\":\"assistant\",\"sessionId\":\"sess-cached\",\"timestamp\":\"2026-11-16T01:05:00.600Z\",\"message\":{\"id\":\"msg_c1\",\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":500,\"output_tokens\":605}}}\n";
        {
            let mut f = OpenOptions::new().append(true).open(&log_path).expect("append");
            f.write_all(later_prompt.as_bytes()).expect("l2");
            f.write_all(chunk2.as_bytes()).expect("c2");
            f.flush().expect("flush");
        }
        let out2 = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::Preloaded(Some(&cursor)),
            Some(&mut cache),
        )
        .expect("tail 2");
        assert_eq!(out2.lines_processed, 2);

        let now_ms = chrono::DateTime::parse_from_rfc3339("2026-11-16T01:05:10.000Z")
            .expect("now ts")
            .timestamp_millis();
        let ov = storage
            .query_overview(
                &AnalyticsFilter {
                    start_ms: now_ms - 3_600_000,
                    end_ms: now_ms,
                    provider_id: None,
                    device_id: None,
                    tz_offset_minutes: 480,
                    all_time: false,
                },
                now_ms,
            )
            .expect("overview");
        assert_eq!(ov.active_sessions.len(), 1);
        assert_eq!(ov.active_sessions[0].output_tokens, 605);
        assert_eq!(ov.active_sessions[0].latest_output_tps, None);
        assert_eq!(
            ov.active_sessions[0].session_title.as_deref(),
            Some("Initial prompt title")
        );

        // 4. Cursor missing (e.g. Preloaded(None) after reset) bypasses stat fast-path and re-reads.
        let out_reset = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::Preloaded(None),
            Some(&mut cache),
        )
        .expect("tail reset");
        assert_eq!(out_reset.lines_processed, 4);
    }

    fn stored_titles(db: &Path) -> Vec<(String, String)> {
        let conn = rusqlite::Connection::open(db).expect("open");
        let mut stmt = conn
            .prepare("SELECT session_key, title FROM session_titles ORDER BY session_key")
            .expect("query");
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).expect("rows");
        rows.collect::<rusqlite::Result<_>>().expect("titles")
    }

    #[test]
    fn resuming_after_a_restart_keeps_the_latest_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("s1.jsonl");
        let db = dir.path().join("test.db");
        let storage = Storage::open_file(&db).expect("db");
        let parser = ClaudeCodeParser::new();
        let name = |name: &str| format!("{{\"type\":\"ai-title\",\"aiTitle\":\"{name}\",\"sessionId\":\"s1\"}}\n");
        let filler = "{\"type\":\"progress\",\"sessionId\":\"s1\",\"payload\":\"padding padding padding padding padding\"}\n";
        let content = [name("First name"), filler.repeat(400), name("Second name"), filler.repeat(1_200)];
        std::fs::write(&log_path, content.concat()).expect("write");
        let expected = [("claude_code:s1".to_string(), "Second name".to_string())];

        tail_file_incremental(&storage, &parser, &log_path, "dev").expect("first read");
        assert_eq!(stored_titles(&db), expected);
        // Without a cache the context is rebuilt from the file, as after a restart.
        OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut f| f.write_all(filler.as_bytes()))
            .expect("append");
        let resumed = tail_file_incremental(&storage, &parser, &log_path, "dev").expect("resume");
        assert_eq!(resumed.lines_processed, 1);
        assert_eq!(stored_titles(&db), expected);
    }

    #[test]
    fn a_name_stays_with_its_session_when_a_file_holds_several() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("a.jsonl");
        let db = dir.path().join("test.db");
        let storage = Storage::open_file(&db).expect("db");
        let lines = [
            r#"{"type":"user","sessionId":"a","timestamp":"2026-12-20T10:00:00Z","message":{"role":"user","content":"prompt of a"}}"#,
            r#"{"type":"ai-title","aiTitle":"Name of a","sessionId":"a"}"#,
            r#"{"type":"user","sessionId":"b","timestamp":"2026-12-20T11:00:00Z","message":{"role":"user","content":"prompt of b"}}"#,
        ];
        std::fs::write(&log_path, lines.join("\n") + "\n").expect("write");
        tail_file_incremental(&storage, &ClaudeCodeParser::new(), &log_path, "dev").expect("read");
        assert_eq!(
            stored_titles(&db),
            [
                ("claude_code:a".to_string(), "Name of a".to_string()),
                ("claude_code:b".to_string(), "prompt of b".to_string()),
            ]
        );
    }

    /// Reads a log, then reads its last line again as if it was written twice around a restart.
    fn assert_repeated_usage_is_dropped(parser: &dyn ProviderLogParser, name: &str, lines: &[String]) {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join(name);
        let storage = Storage::open_in_memory().expect("db");
        let dev = storage.local_device().expect("device").device_id;
        std::fs::write(&log_path, lines.join("\n") + "\n").expect("write");
        let first = tail_file_incremental(&storage, parser, &log_path, &dev).expect("read");
        assert_eq!(first.events_inserted, 1);
        OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut f| writeln!(f, "{}", lines.last().expect("line")))
            .expect("append");
        let resumed = tail_file_incremental(&storage, parser, &log_path, &dev).expect("resume");
        assert_eq!((resumed.lines_processed, resumed.events_inserted), (1, 0));
    }

    #[test]
    fn resuming_finds_the_session_id_in_a_long_line() {
        let long = "x".repeat(68_000);
        assert_repeated_usage_is_dropped(
            &crate::providers::workbuddy::WorkbuddyParser::new(),
            "file-name.jsonl",
            &[
                r#"{"type":"ai-title","aiTitle":"Name"}"#.to_string(),
                format!(r#"{{"role":"user","session_id":"real","content":"{long}"}}"#),
                r#"{"role":"assistant","id":"m1","timestamp":"2026-12-20T10:00:00Z","model":"m","usage":{"input_tokens":100,"output_tokens":20}}"#.to_string(),
            ],
        );
    }

    #[test]
    fn resuming_returns_to_the_session_after_a_name_of_another() {
        let long = "x".repeat(68_000);
        let mut lines = vec![r#"{"type":"user","sessionId":"a","message":{"role":"user","content":"hi"}}"#.to_string()];
        lines.extend(vec![r#"{"type":"progress"}"#.to_string(); 270]);
        lines.extend([
            r#"{"type":"ai-title","aiTitle":"Name of b","sessionId":"b"}"#.to_string(),
            r#"{"type":"user","sessionId":"a","message":{"role":"user","content":"again"}}"#.to_string(),
            format!(r#"{{"type":"progress","data":"{long}"}}"#),
            r#"{"type":"assistant","timestamp":"2026-12-20T10:00:00Z","message":{"id":"m1","model":"m","usage":{"input_tokens":100,"output_tokens":20}}}"#.to_string(),
        ]);
        assert_repeated_usage_is_dropped(&ClaudeCodeParser::new(), "a.jsonl", &lines);
    }

    #[test]
    fn names_of_a_read_log_go_to_the_sessions_they_belong_to() {
        let dir = tempfile::tempdir().expect("tempdir");
        let names = |parser: &dyn ProviderLogParser, path: &Path| -> Vec<(String, String)> {
            let names = read_session_names(parser, path, "dev");
            names.into_iter().map(|t| (t.session_key, t.title)).collect()
        };
        let pair = |key: &str, title: &str| (key.to_string(), title.to_string());

        let claude = dir.path().join("a.jsonl");
        let lines = [
            r#"{"type":"ai-title","aiTitle":"Name of a","sessionId":"a"}"#,
            r#"{"type":"user","sessionId":"b","message":{"role":"user","content":"prompt of b"}}"#,
            r#"{"type":"ai-title","aiTitle":"Name of b"}"#,
        ];
        std::fs::write(&claude, lines.join("\n") + "\n").expect("write");
        assert_eq!(
            names(&ClaudeCodeParser::new(), &claude),
            [pair("claude_code:a", "Name of a"), pair("claude_code:b", "Name of b")]
        );

        // The folder suggests `k1/main`, but the usage is logged for `k1`.
        let session = dir.path().join("sessions").join("ws").join("k1");
        let kimi = session.join("agents").join("main").join("wire.jsonl");
        std::fs::create_dir_all(kimi.parent().expect("parent")).expect("mkdir");
        std::fs::write(&kimi, "{\"role\":\"user\",\"content\":\"hi\"}\n{\"session_id\":\"k1\"}\n").expect("write");
        let parser = crate::providers::kimi_code::KimiCodeParser::new();
        assert!(names(&parser, &kimi).is_empty());
        std::fs::write(session.join("state.json"), r#"{"title":"Name in Kimi"}"#).expect("write");
        assert_eq!(names(&parser, &kimi), [pair("kimi_code:k1", "Name in Kimi")]);
    }

    #[test]
    fn codex_cold_resume_after_large_non_usage_gap_preserves_cumulative_delta() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("rollout-codex-gap.jsonl");
        let parser = crate::providers::codex::CodexParser::new();

        let header = r#"{"timestamp":"2026-12-20T10:00:00Z","type":"session_meta","payload":{"id":"codex-gap-1","cwd":"/repo/demo"}}"#;
        let model = r#"{"timestamp":"2026-12-20T10:00:01Z","type":"turn_context","payload":{"model":"gpt-5.4"}}"#;
        let first_usage = r#"{"timestamp":"2026-12-20T10:00:05Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100000,"cached_input_tokens":20000,"output_tokens":5000,"reasoning_output_tokens":1000}}}}"#;
        let filler_payload = "x".repeat(4096);
        let filler_line = format!(
            r#"{{"timestamp":"2026-12-20T10:01:00Z","type":"event_msg","payload":{{"type":"agent_reasoning","text":"{filler_payload}"}}}}"#
        );
        let second_usage = r#"{"timestamp":"2026-12-20T10:02:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":101000,"cached_input_tokens":20000,"output_tokens":5200,"reasoning_output_tokens":1000}}}}"#;

        // Place >80 KB of non-usage output BEFORE the saved cursor so `first_usage` sits
        // strictly outside the 64 KB trailing warmup window on cold resume.
        {
            let mut f = std::fs::File::create(&log_path).expect("create log");
            writeln!(f, "{header}").expect("write header");
            writeln!(f, "{model}").expect("write model");
            writeln!(f, "{first_usage}").expect("write first usage");
            for _ in 0..20 {
                writeln!(f, "{filler_line}").expect("write filler");
            }
        }
        assert!(
            std::fs::metadata(&log_path).expect("meta").len() > WARMUP_TAIL_BYTES + 16_384,
            "filler must push first_usage well past the 64 KB warmup slice"
        );

        // First tail persists both the v27 cursor (`resume_state_json` populated) and a second DB
        // simulating a legacy v26-upgraded cursor (`resume_state_json = NULL`).
        let resumed_db = dir.path().join("resumed-v27.db");
        let resumed_storage = Storage::open_file(&resumed_db).expect("resumed db");
        let dev_resumed = resumed_storage.local_device().expect("dev").device_id;
        let first = tail_file_incremental(&resumed_storage, &parser, &log_path, &dev_resumed)
            .expect("first pass v27");
        assert_eq!(first.events_inserted, 1);

        let legacy_db = dir.path().join("resumed-v26-legacy.db");
        let legacy_storage = Storage::open_file(&legacy_db).expect("legacy db");
        let dev_legacy = legacy_storage.local_device().expect("dev").device_id;
        let first_legacy = tail_file_incremental(&legacy_storage, &parser, &log_path, &dev_legacy)
            .expect("first pass legacy");
        assert_eq!(first_legacy.events_inserted, 1);
        {
            let conn = rusqlite::Connection::open(&legacy_db).expect("open legacy db");
            conn.execute("UPDATE ingestion_cursors SET resume_state_json = NULL", [])
                .expect("clear resume_state_json to simulate v26 upgrade");
        }

        // Now append a cumulative-only `total_token_usage` record (no `last_token_usage`).
        {
            let mut f = OpenOptions::new().append(true).open(&log_path).expect("append");
            writeln!(f, "{second_usage}").expect("write second usage");
        }

        // Cold resume with no in-memory TailCache on BOTH v27 and v26-migrated cursors.
        let second = tail_file_incremental(&resumed_storage, &parser, &log_path, &dev_resumed)
            .expect("cold resume v27");
        assert_eq!(second.events_inserted, 1);

        let second_legacy =
            tail_file_incremental(&legacy_storage, &parser, &log_path, &dev_legacy)
                .expect("cold resume legacy v26");
        assert_eq!(second_legacy.events_inserted, 1);

        // Compare both cold-resume paths against a fresh continuous full-file parse.
        let continuous_db = dir.path().join("continuous.db");
        let continuous_storage = Storage::open_file(&continuous_db).expect("continuous db");
        let dev_cont = continuous_storage.local_device().expect("dev").device_id;
        let full = tail_file_incremental(&continuous_storage, &parser, &log_path, &dev_cont)
            .expect("continuous parse");
        assert_eq!(full.events_inserted, 2);

        let totals = |db: &Path| -> (i64, i64, i64) {
            let conn = rusqlite::Connection::open(db).expect("open db");
            conn.query_row(
                "SELECT COUNT(*), SUM(input_tokens + output_tokens + cache_read_tokens + reasoning_tokens), SUM(estimated_cost_micro_usd) FROM usage_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("query totals")
        };
        let continuous_totals = totals(&continuous_db);
        let resumed_totals = totals(&resumed_db);
        let legacy_totals = totals(&legacy_db);

        assert_eq!(resumed_totals, continuous_totals);
        assert_eq!(legacy_totals, continuous_totals);
        // Codex splits `cached` out of `input` and `reasoning` out of `output`,
        // so total tokens across both events equals 101,000 + 5,200 = 106,200 (not 212,200).
        assert_eq!(resumed_totals.0, 2);
        assert_eq!(resumed_totals.1, 106_200);
        assert_eq!(legacy_totals.0, 2);
        assert_eq!(legacy_totals.1, 106_200);
    }

    #[test]
    fn cindy_cached_context_refreshes_codex_shared_login_across_tail_passes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let own_home = dir.path().join(".codex");
        let cindy_home = dir.path().join(".codex-cindy-test");
        let sessions = cindy_home.join("sessions");
        std::fs::create_dir_all(&own_home).expect("own home");
        std::fs::create_dir_all(&sessions).expect("cindy sessions");
        let own_auth = own_home.join("auth.json");
        std::fs::write(&own_auth, r#"{"tokens":{"access_token":"own"}}"#).expect("own auth");

        // Unconditionally verify that reusing a cached context resets `codex_shared_since_ms`
        // at the start of every incremental read pass (even without symlink creation privileges).
        let log_path = sessions.join("rollout-cindy-switch.jsonl");
        let future_ts = "2099-01-01T00:00:00Z";
        let mk_rate_line = |used: f64, sec: u32| {
            format!(
                r#"{{"timestamp":"2099-01-01T00:00:{sec:02}Z","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"primary":{{"used_percent":{used},"window_minutes":300,"resets_at":4102462800}}}}}}}}"#
            )
        };
        std::fs::write(
            &log_path,
            format!(
                r#"{{"timestamp":"{future_ts}","type":"session_meta","payload":{{"id":"cindy-1","cwd":"/repo"}}}}"#
            ) + "\n"
                + &mk_rate_line(12.0, 1)
                + "\n",
        )
        .expect("write log");

        let parser = crate::providers::codex::CodexParser::with_own_home(own_home);
        let storage = Storage::open_in_memory().expect("db");
        let dev = storage.local_device().expect("dev").device_id;
        let mut cache = TailCache::default();

        // Inject a stale cached `Some(Some(0))` (falsely claiming shared login) into TailCache
        // after an initial read with no symlink; the next pass must clear and re-evaluate it.
        let initial = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::QueryStorage,
            Some(&mut cache),
        )
        .expect("initial unshared pass");
        assert_eq!(initial.rate_limits_updated, 0);
        if let Some(cached) = cache
            .parse_contexts
            .get_mut(&log_path.to_string_lossy().to_string())
        {
            cached.ctx.codex_shared_since_ms = Some(Some(0));
        }
        OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut f| writeln!(f, "{}", mk_rate_line(50.0, 2)))
            .expect("append stale-cache test");
        let refreshed = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::QueryStorage,
            Some(&mut cache),
        )
        .expect("refreshed unshared pass");
        assert_eq!(
            refreshed.rate_limits_updated, 0,
            "stale cached codex_shared_since_ms must be cleared on each incremental read pass"
        );

        let cindy_auth = cindy_home.join("auth.json");
        let link_auth = |target: &Path, link: &Path| -> std::io::Result<()> {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(target, link)
            }
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_file(target, link)
            }
        };
        match link_auth(&own_auth, &cindy_auth) {
            Ok(()) => {}
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                eprintln!("skipping symlink assertions due to OS symlink privilege restriction: {err}");
                return;
            }
            Err(err) => panic!("unexpected symlink creation error: {err}"),
        }

        // 1. Shared login -> quota reading belongs to user's own account.
        OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut f| writeln!(f, "{}", mk_rate_line(18.0, 3)))
            .expect("append pass1");
        let pass1 = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::QueryStorage,
            Some(&mut cache),
        )
        .expect("pass1");
        assert_eq!(pass1.rate_limits_updated, 1);

        // 2. Switch Cindy to an independent auth.json while reusing the cached TailCache context.
        std::fs::remove_file(&cindy_auth).expect("remove symlink");
        std::fs::write(&cindy_auth, r#"{"tokens":{"access_token":"other-account"}}"#)
            .expect("independent auth");
        OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut f| writeln!(f, "{}", mk_rate_line(88.0, 4)))
            .expect("append pass2");
        let pass2 = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::QueryStorage,
            Some(&mut cache),
        )
        .expect("pass2");
        assert_eq!(
            pass2.rate_limits_updated, 0,
            "switching away from shared auth.json must stop attributing quotas to own account"
        );

        // 3. Re-share login -> subsequent quota reading is accepted again.
        std::fs::remove_file(&cindy_auth).expect("remove independent auth");
        link_auth(&own_auth, &cindy_auth).expect("relink shared auth");
        OpenOptions::new()
            .append(true)
            .open(&log_path)
            .and_then(|mut f| writeln!(f, "{}", mk_rate_line(25.0, 5)))
            .expect("append pass3");
        let pass3 = tail_file_incremental_cached(
            &storage,
            &parser,
            &log_path,
            &dev,
            CursorLookup::QueryStorage,
            Some(&mut cache),
        )
        .expect("pass3");
        assert_eq!(
            pass3.rate_limits_updated, 1,
            "re-sharing auth.json must resume attributing quotas to own account"
        );
    }

    #[test]
    fn codex_readings_carry_the_fingerprint_of_the_login_in_use() {
        use crate::providers::codex_login::tests::auth_json;

        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join(".codex");
        let log = home.join("sessions").join("rollout-login.jsonl");
        std::fs::create_dir_all(log.parent().unwrap()).expect("sessions");
        let parser = crate::providers::codex::CodexParser::with_own_home(home.clone());
        let storage = Storage::open_in_memory().expect("db");
        let dev = storage.local_device().expect("dev").device_id;
        let mut cache = TailCache::default();
        let mut read = |year: u32, balance: u32| {
            let line = format!(
                r#"{{"timestamp":"{year}-01-01T00:00:00Z","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"secondary":{{"used_percent":12.0,"window_minutes":10080,"resets_at":4102462800}},"credits":{{"has_credits":true,"balance":"{balance}"}}}}}}}}"#
            );
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .and_then(|mut f| writeln!(f, "{line}"))
                .expect("append");
            tail_file_incremental_cached(
                &storage,
                &parser,
                &log,
                &dev,
                CursorLookup::QueryStorage,
                Some(&mut cache),
            )
            .expect("tail");
            let limits = storage.list_observed_rate_limits().expect("limits");
            assert_eq!(limits.len(), 1);
            let envelope = storage.build_sync_envelope_v1(0, 4_070_908_800_000).expect("envelope");
            let credits = &envelope.payg_snapshots[0];
            assert_eq!(credits.total_balance_micro, Some(i64::from(balance) * 1_000_000));
            assert_eq!(credits.account_key, limits[0].account_key);
            limits[0].account_key.clone()
        };

        assert_eq!(read(2090, 5), None, "signed out");
        std::fs::write(home.join("auth.json"), auth_json("ws", "me", "secret")).expect("login");
        let mine = read(2091, 4).expect("fingerprint");
        assert_eq!(read(2092, 3), Some(mine.clone()));
        std::fs::remove_file(home.join("auth.json")).expect("sign out");
        std::fs::write(home.join("auth.json"), auth_json("ws", "someone-else", "x")).expect("login");
        assert!(read(2093, 2).is_some_and(|key| key != mine));
    }
}
