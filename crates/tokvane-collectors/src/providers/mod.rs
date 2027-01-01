pub mod antigravity;
pub(crate) mod app_titles;
pub(crate) mod cindy;
pub mod claude_cli;
pub mod cli_login;
pub mod claude_code;
pub mod codex;
pub mod codex_login;
pub mod compatible_common;
pub mod custom_compatible;
pub mod deepseek_harness;
pub mod kimi_code;
pub mod minimax_code;
pub mod official_api;
pub mod qcode;
pub(crate) mod t3_code;
pub mod workbuddy;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;
use tokvane_core::domain::{
    is_session_name, sanitize_session_title, session_title_rank, NormalizedUsageEvent,
    ObservedRateLimitWindow, ProviderBalanceSnapshot, SessionTitleRecord, SESSION_TITLE_SOURCES,
};

/// Active turn timestamps & baseline output counter retained per streaming `message.id`
/// so multi-chunk responses measure true turn duration instead of inter-chunk tail deltas.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveMessageTurn {
    pub turn_prompt_ts_ms: Option<i64>,
    pub first_chunk_ts_ms: i64,
    pub first_chunk_output_tokens: i64,
}

/// Per-file streaming parser context maintained across lines during a scan/tail pass.
#[derive(Debug, Default)]
pub struct FileParseContext {
    pub file_path: String,
    pub device_id: String,
    pub session_id: String,
    /// Whether `session_id` was read from the log rather than guessed from the file name.
    pub session_id_logged: bool,
    pub project_label: String,
    pub current_model: Option<String>,
    pub last_prompt_ts_ms: Option<i64>,
    pub last_step_ts_ms: Option<i64>,
    /// Tracks Codex cumulative `total_token_usage` to compute deltas and drop duplicate snapshots.
    pub last_codex_totals: Option<CodexRawTotals>,
    /// Earliest Codex `item_completed.started_at_ms` of a model-generated item (`Reasoning` /
    /// `AgentMessage`) in the current sampling step: the first streamed output (decode start).
    pub codex_first_output_ts_ms: Option<i64>,
    /// Timestamp of the latest Codex `token_usage_record` (response completed) in the current step.
    pub codex_response_end_ts_ms: Option<i64>,
    /// Last Kimi `usage.record` event, re-emitted with timing once the matching `step.end` arrives.
    pub pending_kimi_step_event: Option<NormalizedUsageEvent>,
    /// Bounded LRU-like ring of active streaming `message.id` turns for Claude Code logs.
    pub active_message_turns: Vec<(String, ActiveMessageTurn)>,
    /// Tracks cumulative context token checkpoint (e.g. Kimi CLI `_usage` records) to derive step deltas.
    pub last_context_tokens: Option<i64>,
    /// Retains the most recent Antigravity `PLANNER_RESPONSE` with `tool_calls` so the following
    /// `GENERIC` tool invocation step timestamp provides exact generation completion duration.
    pub pending_antigravity_event: Option<NormalizedUsageEvent>,
    /// Detected subscription plan tier hint from local public settings or session metadata.
    pub detected_plan_hint: Option<String>,
    pub plan_hint_emitted: bool,
    /// Sanitized session display title `(title, source, updated_at_ms)` discovered during scan.
    pub session_title: Option<(String, String, i64)>,
    /// Set before mid-file warmup / incremental tailing so late turns cannot overwrite initial prompts.
    pub lock_non_explicit_title: bool,
    pub session_title_dirty: bool,
    pub last_emitted_title_session_id: Option<String>,
    /// True when log metadata/model indicates an automated background session (e.g. `codex-auto-review` / Guardian).
    pub is_background_session: bool,
    /// Most recent running weekly/monthly cycle reset timestamp seen in this file.
    pub last_long_cycle_reset_ms: Option<i64>,
    /// Usage percentage accompanying `last_long_cycle_reset_ms` to detect mid-cycle drops when `resets_at` is omitted.
    pub last_long_cycle_used_percent: Option<f64>,
    pub line_number: u64,
    /// Cached raw `cwd` string to skip redundant `sanitize_project_label` work when unchanged.
    pub last_raw_cwd: Option<String>,
    /// Cached result of `cindy::is_private_log` computed once in `init_context`.
    pub is_cindy_private_log: Option<bool>,
    /// Cached result of `cindy::codex_login_shared_since` computed once in `init_context`.
    pub codex_shared_since_ms: Option<Option<i64>>,
    /// Cached Codex login of the home this file is in, looked up once per read pass.
    pub codex_login: Option<Option<codex_login::CodexLogin>>,
    /// Account the quota reading of the last parsed line belongs to, if known.
    pub quota_account_key: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedResumeState {
    session_id: String,
    session_id_logged: bool,
    project_label: String,
    current_model: Option<String>,
    detected_plan_hint: Option<String>,
    plan_hint_emitted: bool,
    session_title: Option<(String, String, i64)>,
    last_emitted_title_session_id: Option<String>,
    is_background_session: bool,
    last_long_cycle_reset_ms: Option<i64>,
    last_long_cycle_used_percent: Option<f64>,
    line_number: u64,
    #[serde(default)]
    last_codex_totals: Option<CodexRawTotals>,
    #[serde(default)]
    last_context_tokens: Option<i64>,
}

impl FileParseContext {
    pub const MAX_ACTIVE_MESSAGE_TURNS: usize = 32;

    /// Resolve or initialize turn timing metadata for a streaming `message.id`.
    pub fn resolve_message_turn(
        &mut self,
        message_id: &str,
        ts_ms: i64,
        effective_output_tokens: i64,
    ) -> ActiveMessageTurn {
        if let Some(pos) = self
            .active_message_turns
            .iter()
            .position(|(id, _)| id == message_id)
        {
            let mut turn = self.active_message_turns[pos].1;
            if ts_ms < turn.first_chunk_ts_ms {
                turn.first_chunk_ts_ms = ts_ms;
                turn.first_chunk_output_tokens = effective_output_tokens;
                self.active_message_turns[pos].1 = turn;
            }
            return turn;
        }
        let turn_prompt_ts_ms = self
            .last_prompt_ts_ms
            .take()
            .filter(|&p| p < ts_ms && ts_ms - p <= 600_000);
        let turn = ActiveMessageTurn {
            turn_prompt_ts_ms,
            first_chunk_ts_ms: ts_ms,
            first_chunk_output_tokens: effective_output_tokens,
        };
        if self.active_message_turns.len() >= Self::MAX_ACTIVE_MESSAGE_TURNS {
            self.active_message_turns.remove(0);
        }
        self.active_message_turns
            .push((message_id.to_string(), turn));
        turn
    }

    /// Note the session a line belongs to. One file may hold several, and what is known about the
    /// title of one says nothing about the next.
    pub fn enter_session(&mut self, session_id: &str) {
        if self.session_id_logged && session_id != self.session_id {
            self.session_title = None;
            self.session_title_dirty = false;
            self.is_background_session = false;
            self.lock_non_explicit_title = false;
        }
        if session_id != self.session_id {
            self.session_id = session_id.to_string();
        }
        self.session_id_logged = true;
    }

    /// Mark the current file's session as an automated background session (e.g. Guardian review).
    pub fn mark_background_session(&mut self, label: &str, ts_ms: i64) {
        self.is_background_session = true;
        let _ = self.record_session_title(label, "background", ts_ms);
    }

    /// Record a candidate session title. A source further back in [`SESSION_TITLE_SOURCES`] wins;
    /// within one source the latest name, or the earliest message, does.
    pub fn record_session_title(&mut self, raw_title: &str, source: &str, ts_ms: i64) -> bool {
        let new_rank = session_title_rank(source);
        let norm_source = SESSION_TITLE_SOURCES[new_rank];
        if !is_session_name(norm_source) && self.lock_non_explicit_title {
            return false;
        }
        let clean = sanitize_session_title(raw_title).or_else(|| {
            if norm_source == "background" {
                Some("后台会话".to_string())
            } else {
                None
            }
        });
        let Some(clean) = clean else {
            return false;
        };
        let should_replace = match &self.session_title {
            None => true,
            Some((prev_title, prev_source, prev_ts)) => {
                let prev_rank = session_title_rank(prev_source);
                new_rank > prev_rank
                    || (new_rank == prev_rank
                        && if is_session_name(norm_source) {
                            clean != *prev_title
                        } else {
                            ts_ms < *prev_ts
                        })
            }
        };
        if should_replace {
            self.session_title = Some((clean, norm_source.to_string(), ts_ms));
            self.session_title_dirty = true;
            self.last_emitted_title_session_id = None;
            true
        } else {
            false
        }
    }

    /// Whether a `"derived"` (first user message) title at `ts_ms` could still replace the current
    /// `session_title`. Allows parsers to skip deserializing bulky `message.content` payloads on
    /// subsequent user turns once a title is already known or locked.
    pub fn would_accept_derived_title(&self, ts_ms: i64) -> bool {
        if self.lock_non_explicit_title {
            return false;
        }
        let derived_rank = session_title_rank("derived");
        match &self.session_title {
            None => true,
            Some((_, prev_source, prev_ts)) => {
                let prev_rank = session_title_rank(prev_source);
                derived_rank > prev_rank || (derived_rank == prev_rank && ts_ms < *prev_ts)
            }
        }
    }

    /// Serialize minimal durable parser checkpoint state for fast O(1) cold-start resume.
    pub fn to_resume_state_json(&self) -> Option<String> {
        let state = PersistedResumeState {
            session_id: self.session_id.clone(),
            session_id_logged: self.session_id_logged,
            project_label: self.project_label.clone(),
            current_model: self.current_model.clone(),
            detected_plan_hint: self.detected_plan_hint.clone(),
            plan_hint_emitted: self.plan_hint_emitted,
            session_title: self.session_title.clone(),
            last_emitted_title_session_id: self.last_emitted_title_session_id.clone(),
            is_background_session: self.is_background_session,
            last_long_cycle_reset_ms: self.last_long_cycle_reset_ms,
            last_long_cycle_used_percent: self.last_long_cycle_used_percent,
            line_number: self.line_number,
            last_codex_totals: self.last_codex_totals,
            last_context_tokens: self.last_context_tokens,
        };
        serde_json::to_string(&state).ok()
    }

    /// Restore minimal durable parser checkpoint state written on an earlier tail flush.
    pub fn apply_resume_state_json(&mut self, raw: &str) -> bool {
        let Ok(state) = serde_json::from_str::<PersistedResumeState>(raw) else {
            return false;
        };
        self.session_id = state.session_id;
        self.session_id_logged = state.session_id_logged;
        self.project_label = state.project_label;
        self.current_model = state.current_model;
        self.detected_plan_hint = state.detected_plan_hint;
        self.plan_hint_emitted = state.plan_hint_emitted;
        self.session_title = state.session_title;
        self.last_emitted_title_session_id = state.last_emitted_title_session_id;
        self.is_background_session = state.is_background_session;
        self.last_long_cycle_reset_ms = state.last_long_cycle_reset_ms;
        self.last_long_cycle_used_percent = state.last_long_cycle_used_percent;
        self.line_number = state.line_number;
        self.last_codex_totals = state.last_codex_totals;
        self.last_context_tokens = state.last_context_tokens;
        self.session_title_dirty = false;
        self.lock_non_explicit_title = true;
        true
    }

    /// Build a [`SessionTitleRecord`] using the latest resolved `session_id` if dirty or if `session_id` changed.
    pub fn take_session_title_record(&mut self, provider_id: &str) -> Option<SessionTitleRecord> {
        let sid = self.session_id.trim();
        if sid.is_empty() {
            return None;
        }
        let sid_changed = self.last_emitted_title_session_id.as_deref() != Some(sid);
        if !self.session_title_dirty && !sid_changed {
            return None;
        }
        let (title, source, updated_at_ms) = self.session_title.clone()?;
        self.session_title_dirty = false;
        self.last_emitted_title_session_id = Some(sid.to_string());
        Some(SessionTitleRecord {
            session_key: format!("{}:{}", provider_id, sid),
            provider_id: provider_id.to_string(),
            title,
            source,
            updated_at_ms,
        })
    }
}

/// Session name a tool writes to its log as a line of its own, with its title source.
///
/// Claude Code and WorkBuddy log `custom-title` and `ai-title`, DeepSeek Harness `session/title`,
/// Qwen Code a `custom_title` system record.
pub(crate) fn logged_session_name(entry: &Value) -> Option<(&str, &'static str)> {
    use compatible_common::first_str as text;
    let kind = |key: &str| entry.get(key).and_then(Value::as_str);
    match kind("type") {
        Some("custom-title") => Some((text(entry, &["customTitle", "title"])?, "explicit")),
        Some("ai-title") => Some((text(entry, &["aiTitle", "title"])?, "generated")),
        Some("session/title") => {
            let data = entry.get("data")?;
            let name = data.as_str().or_else(|| text(data, &["title", "text", "value"]))?;
            Some((name, "explicit"))
        }
        _ if kind("subtype") == Some("custom_title") => {
            Some((text(entry.get("systemPayload")?, &["customTitle"])?, "explicit"))
        }
        _ => None,
    }
}

#[inline]
pub(crate) fn bytes_contains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let first = needle[0];
    let last_start = haystack.len() - needle.len();
    let mut i = 0;
    while i <= last_start {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            return true;
        }
        i += 1;
    }
    false
}

/// Top-level keys that tell which session a line belongs to.
#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub(crate) struct LoggedSessionIds {
    session_id: Value,
    #[serde(rename = "sessionId")]
    camel_case: Value,
    conversation_id: Value,
    chat_id: Value,
}

impl LoggedSessionIds {
    pub(crate) fn read(line: &[u8]) -> Self {
        if !bytes_contains(line, b"\"sessionId\"")
            && !bytes_contains(line, b"\"session_id\"")
            && !bytes_contains(line, b"\"conversation_id\"")
            && !bytes_contains(line, b"\"chat_id\"")
        {
            return Self::default();
        }
        serde_json::from_slice(line).unwrap_or_default()
    }

    pub(crate) fn claude(&self) -> Option<String> {
        Self::first(&[&self.camel_case])
    }

    /// Same order as in `parse_compatible_jsonl_line`.
    pub(crate) fn compatible(&self) -> Option<String> {
        Self::first(&[&self.session_id, &self.camel_case, &self.conversation_id, &self.chat_id])
    }

    fn first(values: &[&Value]) -> Option<String> {
        let mut ids = values.iter().filter_map(|v| v.as_str()).map(str::trim);
        ids.find(|id| !id.is_empty()).map(ToString::to_string)
    }
}

/// Cheap test for lines that may hold a session name: `…title"` ends the key or type of all of them.
pub(crate) fn may_hold_session_name(line: &[u8]) -> bool {
    bytes_contains(line, b"itle\"")
}

/// Extract readable plain text from OpenAI/Anthropic/Kimi `content` or `user_input` fields (string, object, or block array).
pub(crate) fn extract_text_from_content(content: Option<&Value>) -> Option<String> {
    let val = content?;
    match val {
        Value::String(s) => sanitize_session_title(s).map(|_| s.clone()),
        Value::Object(map) => {
            for key in ["user_input", "text", "input_text", "content", "prompt", "message"] {
                if let Some(inner) = map.get(key) {
                    if let Some(found) = extract_text_from_content(Some(inner)) {
                        return Some(found);
                    }
                }
            }
            None
        }
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    if sanitize_session_title(s).is_some() {
                        return Some(s.to_string());
                    }
                }
                let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(item_type, "" | "text" | "input_text" | "output_text") {
                    for key in ["text", "input_text", "content", "user_input"] {
                        if let Some(inner) = item.get(key) {
                            if let Some(found) = extract_text_from_content(Some(inner)) {
                                return Some(found);
                            }
                        }
                    }
                }
            }
            None
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodexRawTotals {
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_output_tokens: i64,
}

/// Output collected from parsing a batch of lines from a single file.
#[derive(Debug, Default)]
pub struct ParsedFileBatch {
    pub events: Vec<NormalizedUsageEvent>,
    pub rate_limits: Vec<ObservedRateLimitWindow>,
}

/// Compliant local log parser contract for built-in and declarative providers.
pub trait ProviderLogParser: Send + Sync {
    fn provider_id(&self) -> &str;
    fn default_roots(&self) -> Vec<PathBuf>;
    fn matches_file(&self, path: &Path) -> bool;
    /// Return `false` to skip descending into known non-log subdirectories during discovery.
    fn should_descend_dir(&self, _dir: &Path) -> bool {
        true
    }
    fn init_context(&self, path: &Path, device_id: &str) -> FileParseContext;
    fn parse_line(&self, line: &str, ctx: &mut FileParseContext) -> Option<ParsedLineResult>;
    /// Session that `parse_line` would take from this line, for reading a log without parsing every
    /// line in full. Only for parsers that call [`FileParseContext::enter_session`].
    fn logged_session_id(&self, _line: &[u8]) -> Option<String> {
        None
    }
    /// Whether `init_context` reads the session name from a file next to the log. Such a name may
    /// change without a new line in the log.
    fn keeps_name_beside_log(&self) -> bool {
        false
    }
    /// Optional post-batch deduplication (e.g. collapsing multiple streaming chunks for the same message ID).
    fn finalize_batch(&self, events: Vec<NormalizedUsageEvent>) -> Vec<NormalizedUsageEvent> {
        events
    }
}

#[derive(Debug, Default)]
pub struct ParsedLineResult {
    pub event: Option<NormalizedUsageEvent>,
    pub rate_limits: Vec<ObservedRateLimitWindow>,
    pub balance: Option<ProviderBalanceSnapshot>,
}

/// Deduplicate events sharing the same `event_id` within a batch, keeping the latest record.
pub(crate) fn collapse_duplicate_events_keep_last(
    events: Vec<NormalizedUsageEvent>,
) -> Vec<NormalizedUsageEvent> {
    if events.len() <= 1 {
        return events;
    }
    let mut index_by_id: HashMap<String, usize> = HashMap::with_capacity(events.len());
    let mut deduped: Vec<NormalizedUsageEvent> = Vec::with_capacity(events.len());
    for ev in events {
        if let Some(&idx) = index_by_id.get(&ev.event_id) {
            deduped[idx] = ev;
        } else {
            let idx = deduped.len();
            index_by_id.insert(ev.event_id.clone(), idx);
            deduped.push(ev);
        }
    }
    deduped
}

/// Parse a timestamp string into Unix epoch milliseconds.
pub(crate) fn parse_timestamp_str_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(s, "%Y/%m/%d %H:%M:%S") {
        return Some(ndt.and_utc().timestamp_millis());
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        return Some(ndt.and_utc().timestamp_millis());
    }
    None
}

/// Parse an ISO-8601 / RFC-3339 timestamp string or epoch seconds/ms number into Unix epoch milliseconds.
pub fn parse_timestamp_ms(val: Option<&Value>) -> Option<i64> {
    let v = val?;
    if let Some(num) = v.as_i64() {
        return Some(if num.abs() < 10_000_000_000 {
            num * 1000
        } else {
            num
        });
    }
    if let Some(num_f) = v.as_f64() {
        if num_f.is_finite() {
            let ms = if num_f.abs() < 10_000_000_000.0 {
                (num_f * 1000.0).round() as i64
            } else {
                num_f.round() as i64
            };
            return Some(ms);
        }
    }
    parse_timestamp_str_ms(v.as_str()?)
}

pub(crate) fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Per-user TokenVane data directory: `%LOCALAPPDATA%\TokenVane` on Windows,
/// `~/Library/Application Support/TokenVane` on macOS, `~/.tokenvane` elsewhere.
pub fn tokenvane_data_dir() -> Option<PathBuf> {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        return Some(PathBuf::from(local_app_data).join("TokenVane"));
    }
    let home = user_home_dir()?;
    if cfg!(target_os = "macos") {
        return Some(home.join("Library").join("Application Support").join("TokenVane"));
    }
    Some(home.join(".tokenvane"))
}

pub(crate) fn provider_probe_dir(subdir: &str) -> crate::error::CollectorResult<PathBuf> {
    let base = tokenvane_data_dir()
        .ok_or_else(|| {
            crate::error::CollectorError::Compliance("无法定位 TokenVane 本地数据目录".to_string())
        })?;
    let dir = base.join(subdir);
    std::fs::create_dir_all(&dir).map_err(|e| {
        crate::error::CollectorError::Compliance(format!("创建 {subdir} 探测目录失败: {e}"))
    })?;
    Ok(dir)
}

fn parse_semver_key(version_name: &str) -> (Vec<u64>, String) {
    let core = version_name.split(['-', '+']).next().unwrap_or(version_name);
    let nums: Vec<u64> = core
        .split('.')
        .filter_map(|part| part.parse::<u64>().ok())
        .collect();
    (nums, version_name.to_string())
}

/// Lowest-priority fallback for official CLI binaries managed by Lody under
/// `~/.lody/agent-binaries/<agent_dir>/<version>/<platform>[/bin]/<bin_name>`.
pub(crate) fn resolve_lody_managed_binary(
    home: &Path,
    agent_dir: &str,
    bin_names: &[&str],
) -> Option<PathBuf> {
    let root = home.join(".lody").join("agent-binaries").join(agent_dir);
    let entries = std::fs::read_dir(&root).ok()?;
    let mut version_dirs: Vec<(Vec<u64>, String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let (nums, key) = parse_semver_key(&name);
            Some((nums, key, path))
        })
        .collect();

    // Prefer highest semantic version first.
    version_dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    for (_, _, version_dir) in version_dirs {
        for bin_name in bin_names {
            let direct = version_dir.join(bin_name);
            if direct.is_file() {
                return Some(direct);
            }
        }
        let Ok(platform_entries) = std::fs::read_dir(&version_dir) else {
            continue;
        };
        let mut platform_dirs: Vec<PathBuf> = platform_entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        platform_dirs.sort();
        for platform_dir in platform_dirs {
            for bin_name in bin_names {
                let candidate = platform_dir.join(bin_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
                let nested = platform_dir.join("bin").join(bin_name);
                if nested.is_file() {
                    return Some(nested);
                }
            }
        }
    }
    None
}

pub(crate) fn strip_ansi_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub(crate) fn get_i64(obj: &Value, keys: &[&str]) -> i64 {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(i) = v.as_i64() {
                return i.max(0);
            }
            if let Some(u) = v.as_u64() {
                return (u.min(i64::MAX as u64)) as i64;
            }
        }
    }
    0
}

pub(crate) fn compute_tps(output_tokens: i64, duration_ms: Option<i64>) -> Option<f64> {
    tokvane_core::domain::compute_tps(output_tokens, duration_ms)
}

pub(crate) fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn provider_auth_epochs() -> &'static Mutex<HashMap<String, u64>> {
    static EPOCHS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    EPOCHS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Return the current monotonic auth-mutation epoch for `provider_id`.
pub fn current_provider_auth_epoch(provider_id: &str) -> u64 {
    let key = provider_id.trim().to_ascii_lowercase();
    provider_auth_epochs()
        .lock()
        .ok()
        .and_then(|g| g.get(&key).copied())
        .unwrap_or(0)
}

/// Advance and return the auth-mutation epoch for `provider_id` when credentials or login state change.
pub fn bump_provider_auth_epoch(provider_id: &str) -> u64 {
    let key = provider_id.trim().to_ascii_lowercase();
    match provider_auth_epochs().lock() {
        Ok(mut g) => {
            let next = g.get(&key).copied().unwrap_or(0).saturating_add(1);
            g.insert(key, next);
            next
        }
        Err(_) => 0,
    }
}

/// Detect transient transport, DNS, TLS, proxy, timeout, or upstream 5xx/429 errors so URL
/// substrings like `oauth2/v2/userinfo` never trigger a permanent CLI auth pause.
pub(crate) fn is_transient_network_error(msg: &str) -> bool {
    let lower = msg.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }

    let is_eof = lower == "eof"
        || lower.ends_with(": eof")
        || lower.contains(": eof ")
        || lower.contains("unexpected eof")
        || lower.contains(" eof");
    if is_eof {
        return true;
    }

    const TRANSIENT_MARKERS: &[&str] = &[
        "timeout",
        "timed out",
        "deadline exceeded",
        "超时",
        "connection reset",
        "connection refused",
        "connection aborted",
        "connection closed",
        "broken pipe",
        "forcibly closed",
        "wsarecv",
        "wsasend",
        "dial tcp",
        "read tcp",
        "write tcp",
        "proxyconnect",
        "http2: client connection lost",
        "no such host",
        "temporary failure in name resolution",
        "dns",
        "network is unreachable",
        "host is unreachable",
        "tls:",
        "handshake",
        "x509:",
        "502 bad gateway",
        "503 service unavailable",
        "504 gateway timeout",
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "too many requests",
    ];
    TRANSIENT_MARKERS.iter().any(|marker| lower.contains(marker))
}
