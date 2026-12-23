use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokvane_core::domain::{
    compute_event_id, provider_ids, sanitize_project_label, sanitize_session_title,
    NormalizedUsageEvent, ObservedRateLimitWindow, ProviderBalanceSnapshot, SessionTitleRecord,
};

use crate::error::{CollectorError, CollectorResult};
use crate::providers::{
    cindy, codex_login, compute_tps, extract_text_from_content, get_i64, now_ms, parse_timestamp_ms,
    provider_probe_dir, strip_ansi_codes, user_home_dir, CodexRawTotals, FileParseContext,
    ParsedLineResult, ProviderLogParser,
};
use crate::watcher::open_shared_readonly;

const INITIAL_CODEX_SCAN_MAX_LINES: usize = 256;
const INITIAL_CODEX_SCAN_MAX_BYTES: usize = 512 * 1024;

#[derive(Default)]
struct InitialCodexMetadata {
    session_id: Option<String>,
    project_label: Option<String>,
    model: Option<String>,
    initial_title: Option<(String, String, i64)>,
    is_background: bool,
    background_ts_ms: i64,
}

fn extract_codex_model(payload: &Value) -> Option<String> {
    payload
        .get("model")
        .or_else(|| payload.pointer("/collaboration_mode/settings/model"))
        .or_else(|| payload.pointer("/info/model"))
        .or_else(|| payload.pointer("/settings/model"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn is_background_title_str(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "guardian review" | "codex-auto-review" | "auto-review" | "auto review"
    )
}

fn is_background_model_name(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.contains("auto-review") || lower.contains("auto_review")
}

fn is_codex_background_meta(payload: &Value) -> bool {
    if let Some(src) = payload.get("source") {
        match src {
            Value::String(s) => {
                let lower = s.to_ascii_lowercase();
                if lower.contains("subagent")
                    || lower.contains("guardian")
                    || lower.contains("auto_review")
                    || lower.contains("auto-review")
                {
                    return true;
                }
            }
            Value::Object(map)
                if map.contains_key("subagent")
                    || map.contains_key("guardian")
                    || map.contains_key("auto_review") =>
            {
                return true;
            }
            _ => {}
        }
    }
    if let Some(role) = payload
        .get("agent_role")
        .or_else(|| payload.get("role"))
        .and_then(|v| v.as_str())
    {
        let lower = role.to_ascii_lowercase();
        if lower.contains("guardian") || lower.contains("auto_review") || lower.contains("auto-review")
        {
            return true;
        }
    }
    false
}

fn scan_initial_codex_metadata(path: &Path) -> InitialCodexMetadata {
    let Ok(file) = open_shared_readonly(path) else {
        return InitialCodexMetadata::default();
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut meta = InitialCodexMetadata::default();
    let mut bytes_read = 0usize;

    for _ in 0..INITIAL_CODEX_SCAN_MAX_LINES {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        bytes_read = bytes_read.saturating_add(n);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if bytes_read >= INITIAL_CODEX_SCAN_MAX_BYTES {
                break;
            }
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            let ts_ms = parse_timestamp_ms(val.get("timestamp")).unwrap_or(0);
            let top_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(payload) = val.get("payload") {
                if let Some(m) = extract_codex_model(payload) {
                    if is_background_model_name(&m) {
                        meta.is_background = true;
                        meta.background_ts_ms = meta.background_ts_ms.max(ts_ms);
                    }
                    if meta.model.is_none() || top_type == "turn_context" {
                        meta.model = Some(m);
                    }
                }
                match top_type {
                    "session_meta" => {
                        if let Some(id) = payload.get("id").and_then(|v| v.as_str()) {
                            let clean = id.trim();
                            if !clean.is_empty() {
                                meta.session_id = Some(clean.to_string());
                            }
                        }
                        if let Some(cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
                            meta.project_label = Some(sanitize_project_label(Some(cwd)));
                        }
                        if is_codex_background_meta(payload) {
                            meta.is_background = true;
                            meta.background_ts_ms = meta.background_ts_ms.max(ts_ms);
                        }
                        if let Some(title) = payload
                            .get("title")
                            .or_else(|| payload.get("name"))
                            .and_then(|v| v.as_str())
                        {
                            if is_background_title_str(title) {
                                meta.is_background = true;
                                meta.background_ts_ms = meta.background_ts_ms.max(ts_ms);
                            } else if let Some(clean) = sanitize_session_title(title) {
                                meta.initial_title = Some((clean, "explicit".to_string(), ts_ms));
                            }
                        }
                    }
                    "turn_context" => {
                        if let Some(cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
                            if meta.project_label.is_none() {
                                meta.project_label = Some(sanitize_project_label(Some(cwd)));
                            }
                        }
                    }
                    "response_item" => {
                        if payload.get("role").and_then(|v| v.as_str()) == Some("user") {
                            if let Some(text) = extract_codex_user_prompt(payload.get("content")) {
                                if text
                                    .to_ascii_lowercase()
                                    .starts_with("you are judging one planned coding-agent action")
                                {
                                    meta.is_background = true;
                                    meta.background_ts_ms = meta.background_ts_ms.max(ts_ms);
                                } else if meta.initial_title.is_none() {
                                    meta.initial_title = Some((text, "derived".to_string(), ts_ms));
                                }
                            }
                        }
                    }
                    "event_msg"
                        if payload.get("type").and_then(|v| v.as_str()) == Some("user_message") =>
                    {
                        if let Some(msg) = extract_text_from_content(
                            payload
                                .get("message")
                                .or_else(|| payload.get("text"))
                                .or_else(|| payload.get("content")),
                        ) {
                            if msg
                                .to_ascii_lowercase()
                                .starts_with("you are judging one planned coding-agent action")
                            {
                                meta.is_background = true;
                                meta.background_ts_ms = meta.background_ts_ms.max(ts_ms);
                            } else if !is_codex_injected_preamble(&msg) {
                                if let Some(clean) = sanitize_session_title(&msg) {
                                    let replace = match &meta.initial_title {
                                        None => true,
                                        Some((_, src, prev_ts)) => {
                                            src == "derived" || ts_ms < *prev_ts
                                        }
                                    };
                                    if replace {
                                        meta.initial_title =
                                            Some((clean, "user_prompt".to_string(), ts_ms));
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if meta.session_id.is_some()
            && meta.model.is_some()
            && (meta.initial_title.is_some() || meta.is_background)
        {
            break;
        }
        if bytes_read >= INITIAL_CODEX_SCAN_MAX_BYTES {
            break;
        }
    }

    meta
}

const CODEX_AUTH_STATUS_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_windows_codex_candidates(
    home: Option<&Path>,
    path_dirs: &[PathBuf],
    app_data: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for dir in path_dirs {
        candidates.push(dir.join("codex.exe"));
        candidates.push(dir.join("codex.cmd"));
    }
    if let Some(app_data) = app_data {
        candidates.push(app_data.join("npm").join("codex.cmd"));
    }
    if let Some(home) = home {
        candidates.push(home.join(".local").join("bin").join("codex.exe"));
        candidates.push(home.join(".cargo").join("bin").join("codex.exe"));
    }
    if let Some(local_app_data) = local_app_data {
        candidates.push(local_app_data.join("Programs").join("codex").join("codex.exe"));
    }
    candidates
}

/// Locate the official OpenAI Codex CLI executable (`codex` / `codex.exe`), including Lody-managed fallback.
pub fn resolve_codex_cli_binary() -> Option<PathBuf> {
    if let Some(override_bin) = std::env::var_os("TOKENVANE_CODEX_BIN") {
        let path = PathBuf::from(override_bin);
        if path.is_file() {
            return Some(path);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        let home = user_home_dir();
        let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let app_data = std::env::var_os("APPDATA").map(PathBuf::from);
        let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        candidates.extend(resolve_windows_codex_candidates(
            home.as_deref(),
            &path_dirs,
            app_data.as_deref(),
            local_app_data.as_deref(),
        ));
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = user_home_dir() {
            candidates.push(home.join(".local").join("bin").join("codex"));
            candidates.push(home.join(".cargo").join("bin").join("codex"));
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/codex"));
        candidates.push(PathBuf::from("/usr/local/bin/codex"));
        if let Some(path_env) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_env) {
                candidates.push(dir.join("codex"));
            }
        }
    }

    if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(found);
    }

    #[cfg(windows)]
    let lody_bins: &[&str] = &["codex.exe", "codex.cmd"];
    #[cfg(not(windows))]
    let lody_bins: &[&str] = &["codex"];
    user_home_dir()
        .and_then(|home| crate::providers::resolve_lody_managed_binary(&home, "codex", lody_bins))
}

/// Dedicated private working directory for `codex` CLI checks.
pub(crate) fn codex_probe_dir() -> CollectorResult<PathBuf> {
    provider_probe_dir("codex-probe")
}

/// Classify whether a Codex CLI message indicates genuine authentication expiration / logout.
pub(crate) fn is_codex_auth_error(msg: &str) -> bool {
    if crate::providers::is_transient_network_error(msg) {
        return false;
    }
    let lower = msg.to_ascii_lowercase();
    lower.contains("not logged in")
        || lower.contains("not signed in")
        || lower.contains("unauthenticated")
        || lower.contains("unauthorized")
        || lower.contains("invalid_grant")
        || lower.contains("invalid_token")
        || lower.contains("token expired")
        || lower.contains("login required")
        || lower.contains("re-authenticate")
        || msg.contains("登录已失效")
        || msg.contains("待登录")
        || msg.contains("重新登录")
}

/// Parse `codex login status` output. Negative phrases are checked before `logged in`.
pub(crate) fn parse_codex_login_status(
    success: bool,
    stdout: &str,
    stderr: &str,
) -> Result<bool, String> {
    let combined = format!(
        "{}\n{}",
        strip_ansi_codes(stdout),
        strip_ansi_codes(stderr)
    );
    let lower = combined.to_ascii_lowercase();
    if lower.contains("not logged in")
        || lower.contains("not signed in")
        || lower.contains("login required")
    {
        return Ok(false);
    }
    if success || lower.contains("logged in") {
        return Ok(true);
    }
    let snippet: String = combined
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("WARNING:"))
        .take(2)
        .collect::<Vec<_>>()
        .join(" | ")
        .chars()
        .take(180)
        .collect();
    Err(if snippet.is_empty() {
        "codex login status 返回非零状态".to_string()
    } else {
        snippet
    })
}

fn check_codex_cli_auth_status_blocking(bin_path: &Path) -> CollectorResult<bool> {
    let cwd = codex_probe_dir()?;
    let mut cmd = std::process::Command::new(bin_path);
    cmd.args(["login", "status"])
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    crate::cli_process::apply_headless_no_browser_env(&mut cmd);
    crate::cli_process::configure_hidden_cli_command(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| CollectorError::Compliance(format!("启动 Codex CLI 失败: {e}")))?;
    let job_guard = crate::cli_process::ChildProcessGuard::attach(&child);
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let (status, stdout_bytes, stderr_bytes) = std::thread::scope(|scope| {
        let out_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = stdout_pipe {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        });
        let err_handle = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut r) = stderr_pipe {
                let _ = r.read_to_end(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + CODEX_AUTH_STATUS_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        job_guard.terminate_tree();
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(CollectorError::Compliance(format!(
                            "调用 Codex CLI status 超时（>{}s）",
                            CODEX_AUTH_STATUS_TIMEOUT.as_secs()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(e) => {
                    job_guard.terminate_tree();
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(CollectorError::Compliance(format!(
                        "等待 Codex CLI 退出失败: {e}"
                    )));
                }
            }
        };
        let out_b = out_handle.join().unwrap_or_default();
        let err_b = err_handle.join().unwrap_or_default();
        (status, out_b, err_b)
    });
    drop(job_guard);

    let status = status?;
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    parse_codex_login_status(status.success(), &stdout, &stderr)
        .map_err(|detail| CollectorError::Compliance(format!("Codex CLI 登录状态检查失败: {detail}")))
}

/// Non-interactively check Codex CLI authentication via official `codex login status`.
/// Returns `Ok(None)` when `codex` binary is not installed locally.
pub async fn check_codex_cli_auth_status() -> CollectorResult<Option<bool>> {
    let Some(bin_path) = resolve_codex_cli_binary() else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || check_codex_cli_auth_status_blocking(&bin_path))
        .await
        .map_err(|e| CollectorError::Compliance(format!("执行 Codex CLI 后台任务异常: {e}")))?
        .map(Some)
}

/// Rollout roots of the given Codex homes.
///
/// Archiving a thread moves its rollout from `sessions/` to `archived_sessions/`. Both are read;
/// event ids derive from the session rather than the path, so a moved file is not counted twice.
fn codex_roots(homes: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    homes
        .into_iter()
        .flat_map(|home| [home.join("sessions"), home.join("archived_sessions")])
        .collect()
}

#[derive(Debug, Clone)]
pub struct CodexParser {
    /// The user's own Codex home, whose account the Codex quota belongs to.
    own_home: Option<PathBuf>,
}

impl Default for CodexParser {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexParser {
    pub fn new() -> Self {
        Self {
            own_home: user_home_dir().map(|home| home.join(".codex")),
        }
    }

    /// Parser for a user whose own Codex home is `own_home`.
    pub fn with_own_home(own_home: PathBuf) -> Self {
        Self {
            own_home: Some(own_home),
        }
    }

    /// Whether a quota reading logged at `read_at_ms` belongs to the user's own Codex account. In
    /// Cindy's logs that takes a login in use since before the reading, so an undated one never counts.
    fn is_own_quota(&self, ctx: &mut FileParseContext, read_at_ms: Option<i64>) -> bool {
        let is_private = *ctx
            .is_cindy_private_log
            .get_or_insert_with(|| cindy::is_private_log(Path::new(&ctx.file_path)));
        if !is_private {
            return true;
        }
        let shared_since = *ctx.codex_shared_since_ms.get_or_insert_with(|| {
            self.own_home
                .as_deref()
                .and_then(|own| cindy::codex_login_shared_since(Path::new(&ctx.file_path), own))
        });
        matches!((shared_since, read_at_ms), (Some(since), Some(read_at)) if read_at >= since)
    }
}

impl ProviderLogParser for CodexParser {
    fn provider_id(&self) -> &str {
        provider_ids::CODEX
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        let home = user_home_dir();
        let own = self.own_home.iter().cloned();
        let cindy_accounts = home.iter().flat_map(|h| cindy::account_homes(h, "codex"));
        let cindy_homes = cindy::data_dirs(home.as_deref());
        codex_roots(
            own.chain(cindy_accounts)
                .chain(cindy_homes.iter().flat_map(|dir| cindy::codex_homes(dir))),
        )
    }

    fn matches_file(&self, path: &Path) -> bool {
        let is_jsonl = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
        let is_rollout = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-"));
        is_jsonl && is_rollout
    }

    fn init_context(&self, path: &Path, device_id: &str) -> FileParseContext {
        let fallback_sid = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("codex-session")
            .to_string();
        let meta = scan_initial_codex_metadata(path);

        let is_private = cindy::is_private_log(path);
        let shared_since = if is_private {
            Some(
                self.own_home
                    .as_deref()
                    .and_then(|own| cindy::codex_login_shared_since(path, own)),
            )
        } else {
            None
        };
        let mut ctx = FileParseContext {
            file_path: path.to_string_lossy().to_string(),
            device_id: device_id.to_string(),
            session_id: meta.session_id.unwrap_or(fallback_sid),
            project_label: meta.project_label.unwrap_or_else(|| "workspace".to_string()),
            current_model: meta.model,
            session_title: meta.initial_title,
            is_cindy_private_log: Some(is_private),
            codex_shared_since_ms: shared_since,
            ..Default::default()
        };
        if meta.is_background {
            ctx.mark_background_session("Guardian review", meta.background_ts_ms);
        }
        if ctx.session_title.is_some() {
            ctx.session_title_dirty = true;
        }
        ctx
    }

    fn parse_line(&self, line: &str, ctx: &mut FileParseContext) -> Option<ParsedLineResult> {
        self.parse_rollout_line(line, ctx)
    }
}

impl CodexParser {
    fn parse_rollout_line(&self, line: &str, ctx: &mut FileParseContext) -> Option<ParsedLineResult> {
        ctx.line_number += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return None;
        };

        let logged_at_ms = parse_timestamp_ms(val.get("timestamp"));
        let ts_ms = logged_at_ms.unwrap_or_else(now_ms);
        let top_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = val.get("payload")?;

        match top_type {
            "token_usage_record" => {
                // Written when the Responses API stream completes (before tool execution and the
                // trailing `token_count`), so it marks the true end of this step's decode window.
                ctx.codex_response_end_ts_ms = Some(ts_ms);
                None
            }
            "session_meta" => {
                if let Some(id) = payload.get("id").and_then(|v| v.as_str()) {
                    if !id.trim().is_empty() {
                        ctx.session_id = id.trim().to_string();
                    }
                }
                if let Some(cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
                    ctx.project_label = sanitize_project_label(Some(cwd));
                }
                if let Some(model) = extract_codex_model(payload) {
                    if is_background_model_name(&model) {
                        ctx.mark_background_session("Guardian review", ts_ms);
                    }
                    ctx.current_model = Some(model);
                }
                if is_codex_background_meta(payload) {
                    ctx.mark_background_session("Guardian review", ts_ms);
                }
                if let Some(title) = payload
                    .get("title")
                    .or_else(|| payload.get("name"))
                    .and_then(|v| v.as_str())
                {
                    if is_background_title_str(title) {
                        ctx.mark_background_session(title, ts_ms);
                    } else {
                        ctx.record_session_title(title, "explicit", ts_ms);
                    }
                }
                None
            }
            "turn_context" => {
                if let Some(model) = extract_codex_model(payload) {
                    if is_background_model_name(&model) {
                        ctx.mark_background_session("Guardian review", ts_ms);
                    }
                    ctx.current_model = Some(model);
                }
                if let Some(cwd) = payload.get("cwd").and_then(|v| v.as_str()) {
                    ctx.project_label = sanitize_project_label(Some(cwd));
                }
                // Only seed prompt timestamp from turn_context when no explicit user turn exists yet;
                // otherwise mid-turn turn_context emissions right before token_count cause fake TPS spikes.
                if ctx.last_prompt_ts_ms.is_none() {
                    ctx.last_prompt_ts_ms = Some(ts_ms);
                }
                None
            }
            "response_item" => {
                if let Some(model) = extract_codex_model(payload) {
                    if is_background_model_name(&model) {
                        ctx.mark_background_session("Guardian review", ts_ms);
                    }
                    ctx.current_model = Some(model);
                }
                let role = payload.get("role").and_then(|v| v.as_str()).unwrap_or("");
                if role == "user" {
                    start_codex_step(ctx, ts_ms);
                    if let Some(text) = extract_codex_user_prompt(payload.get("content")) {
                        if text
                            .to_ascii_lowercase()
                            .starts_with("you are judging one planned coding-agent action")
                        {
                            ctx.mark_background_session("Guardian review", ts_ms);
                        } else {
                            ctx.record_session_title(&text, "derived", ts_ms);
                        }
                    }
                }
                None
            }
            "event_msg" => {
                let ev_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if ev_type == "item_completed" {
                    record_codex_first_output(payload, ctx);
                    return None;
                }
                if ev_type == "user_message" {
                    start_codex_step(ctx, ts_ms);
                    if let Some(msg) = extract_text_from_content(
                        payload
                            .get("message")
                            .or_else(|| payload.get("text"))
                            .or_else(|| payload.get("content")),
                    ) {
                        if msg
                            .to_ascii_lowercase()
                            .starts_with("you are judging one planned coding-agent action")
                        {
                            ctx.mark_background_session("Guardian review", ts_ms);
                        } else if !is_codex_injected_preamble(&msg) {
                            ctx.record_session_title(&msg, "user_prompt", ts_ms);
                        }
                    }
                    return None;
                }
                if ev_type != "token_count" {
                    return None;
                }

                let (mut rate_limits, balance) = if self.is_own_quota(ctx, logged_at_ms) {
                        (
                            extract_rate_limits(payload, ts_ms),
                            extract_codex_credits(payload, ts_ms),
                        )
                    } else {
                        Default::default()
                    };
                ctx.quota_account_key = if rate_limits.is_empty() && balance.is_none() {
                    None
                } else {
                    let login = ctx
                        .codex_login
                        .get_or_insert_with(|| codex_login::login_for_log(Path::new(&ctx.file_path)));
                    login
                        .as_ref()
                        .zip(logged_at_ms)
                        .and_then(|(login, at)| login.account_key_at(at))
                        .map(str::to_string)
                };
                for rl in &mut rate_limits {
                    rl.account_key.clone_from(&ctx.quota_account_key);
                }
                if let Some((reset_ms, used_pct)) = rate_limits.iter().find_map(|rl| {
                    tokvane_core::account_quota::informative_long_cycle_reset_ms(rl)
                        .map(|r| (r, rl.used_percent))
                }) {
                    ctx.last_long_cycle_reset_ms = Some(reset_ms);
                    ctx.last_long_cycle_used_percent = Some(used_pct);
                } else {
                    for rl in &rate_limits {
                        if !tokvane_core::account_quota::is_long_cycle_observed_window(
                            &rl.window_name,
                            rl.window_minutes,
                        ) {
                            continue;
                        }
                        let is_zero = !rl.used_percent.is_finite() || rl.used_percent <= 0.0;
                        if is_zero {
                            let contradicts_or_expired =
                                ctx.last_long_cycle_reset_ms.is_some_and(|prev| {
                                    prev <= rl.observed_at_ms
                                        || rl.resets_at_ms.is_none_or(|zero_r| {
                                            zero_r <= rl.observed_at_ms
                                                || (prev - zero_r).abs() > 5_000
                                        })
                                });
                            if contradicts_or_expired {
                                ctx.last_long_cycle_reset_ms = None;
                                ctx.last_long_cycle_used_percent = None;
                            }
                        } else if rl.resets_at_ms.is_none_or(|r| r <= rl.observed_at_ms) {
                            let expired_or_dropped =
                                ctx.last_long_cycle_reset_ms.is_some_and(|prev| {
                                    prev <= rl.observed_at_ms
                                        || ctx.last_long_cycle_used_percent.is_some_and(|prev_u| {
                                            prev_u.is_finite()
                                                && prev_u > 0.0
                                                && rl.used_percent + 0.5 < prev_u
                                        })
                                });
                            if expired_or_dropped {
                                ctx.last_long_cycle_reset_ms = None;
                                ctx.last_long_cycle_used_percent = None;
                            } else if ctx.last_long_cycle_reset_ms.is_some() {
                                ctx.last_long_cycle_used_percent = Some(rl.used_percent);
                            }
                        }
                    }
                }

                let Some(info) = payload.get("info").filter(|i| !i.is_null()) else {
                    return if rate_limits.is_empty() && balance.is_none() {
                        None
                    } else {
                        Some(ParsedLineResult {
                            event: None,
                            rate_limits,
                            balance,
                        })
                    };
                };

                if let Some(model) = extract_codex_model(payload).or_else(|| extract_codex_model(info))
                {
                    if is_background_model_name(&model) {
                        ctx.mark_background_session("Guardian review", ts_ms);
                    }
                    ctx.current_model = Some(model);
                }

                let raw_totals = info.get("total_token_usage").map(read_codex_totals);
                if let (Some(curr_tot), Some(prev_tot)) = (raw_totals, ctx.last_codex_totals) {
                    if curr_tot == prev_tot {
                        // Identical repeated heartbeat snapshot; still pass rate_limits/credits if present.
                        return if rate_limits.is_empty() && balance.is_none() {
                            None
                        } else {
                            Some(ParsedLineResult {
                                event: None,
                                rate_limits,
                                balance,
                            })
                        };
                    }
                }

                let delta_raw = if let Some(last_usage) = info.get("last_token_usage") {
                    read_codex_totals(last_usage)
                } else if let Some(curr_tot) = raw_totals {
                    match ctx.last_codex_totals {
                        Some(prev) => CodexRawTotals {
                            input_tokens: curr_tot.input_tokens.saturating_sub(prev.input_tokens),
                            cached_input_tokens: curr_tot
                                .cached_input_tokens
                                .saturating_sub(prev.cached_input_tokens),
                            output_tokens: curr_tot
                                .output_tokens
                                .saturating_sub(prev.output_tokens),
                            reasoning_output_tokens: curr_tot
                                .reasoning_output_tokens
                                .saturating_sub(prev.reasoning_output_tokens),
                        },
                        None => curr_tot,
                    }
                } else {
                    CodexRawTotals::default()
                };

                if let Some(curr_tot) = raw_totals {
                    ctx.last_codex_totals = Some(curr_tot);
                }

                // Normalize OpenAI's inclusive token counters into disjoint components:
                // OpenAI `input_tokens` includes `cached_input_tokens`, and `output_tokens`
                // includes `reasoning_output_tokens`.
                let cache_read_tokens = delta_raw.cached_input_tokens.min(delta_raw.input_tokens);
                let uncached_input = delta_raw.input_tokens.saturating_sub(cache_read_tokens);
                let reasoning_tokens = delta_raw
                    .reasoning_output_tokens
                    .min(delta_raw.output_tokens);
                let non_reasoning_output = delta_raw.output_tokens.saturating_sub(reasoning_tokens);

                let total = uncached_input + non_reasoning_output + cache_read_tokens + reasoning_tokens;
                if total == 0 {
                    return if rate_limits.is_empty() && balance.is_none() {
                        None
                    } else {
                        Some(ParsedLineResult {
                            event: None,
                            rate_limits,
                            balance,
                        })
                    };
                }

                let explicit_dur = info
                    .get("duration_ms")
                    .or_else(|| payload.get("duration_ms"))
                    .and_then(|v| v.as_i64())
                    .filter(|&d| d > 0);
                let effective_output = non_reasoning_output + reasoning_tokens;
                let timing = codex_step_timing(ctx, ts_ms);
                let duration_ms = explicit_dur.or(timing.duration_ms);
                let ttft_ms = timing.ttft_ms;
                // Only decode-window samples become `output_tps` so Codex stays comparable with the
                // other decode-caliber providers; steps without a streamed item keep duration only.
                let output_tps = compute_tps(effective_output, timing.decode_ms);
                // The next sampling request is sent once this step's tool outputs are ready, which
                // is exactly when Codex writes the trailing `token_count`.
                start_codex_step(ctx, ts_ms);

                let model_id = ctx
                    .current_model
                    .clone()
                    .unwrap_or_else(|| "codex-unknown".to_string());
                let step_key = raw_totals
                    .map(|t| {
                        format!(
                            "tot-{}-{}-{}-{}",
                            t.input_tokens,
                            t.cached_input_tokens,
                            t.output_tokens,
                            t.reasoning_output_tokens
                        )
                    })
                    .unwrap_or_else(|| format!("line-{}", ctx.line_number));
                let event_id = compute_event_id(
                    provider_ids::CODEX,
                    &ctx.session_id,
                    &step_key,
                    ts_ms,
                );

                Some(ParsedLineResult {
                    event: Some(NormalizedUsageEvent {
                        event_id,
                        device_id: ctx.device_id.clone(),
                        provider_id: provider_ids::CODEX.to_string(),
                        session_id: ctx.session_id.clone(),
                        project_label: ctx.project_label.clone(),
                        model_id,
                        timestamp_ms: ts_ms,
                        input_tokens: uncached_input,
                        output_tokens: non_reasoning_output,
                        cache_read_tokens,
                        cache_write_tokens: 0,
                        reasoning_tokens,
                        observable_only: false,
                        duration_ms,
                        ttft_ms,
                        output_tps,
                        estimated_cost_micro_usd: 0,
                        cache_saved_micro_usd: 0,
                    }),
                    rate_limits,
                    balance,
                })
            }
            _ => None,
        }
    }
}

const CODEX_MAX_STEP_MS: i64 = 600_000;

/// Model-generated item types whose `started_at_ms` marks the first streamed output token.
/// Tool items (`CommandExecution`, `FileChange`, `McpToolCall`, ...) start when the tool runs.
const CODEX_GENERATED_ITEM_TYPES: [&str; 2] = ["Reasoning", "AgentMessage"];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct CodexStepTiming {
    /// Request start (prompt or previous `token_count`) -> response end.
    duration_ms: Option<i64>,
    /// Request start -> first streamed model item.
    ttft_ms: Option<i64>,
    /// First streamed model item -> response end (`token_usage_record`).
    decode_ms: Option<i64>,
}

/// Begin a new Codex sampling step anchored at `ts_ms` (user prompt or previous `token_count`).
fn start_codex_step(ctx: &mut FileParseContext, ts_ms: i64) {
    ctx.last_prompt_ts_ms = Some(ts_ms);
    ctx.codex_first_output_ts_ms = None;
    ctx.codex_response_end_ts_ms = None;
}

/// Track the earliest `started_at_ms` of a model-generated item inside the current step.
fn record_codex_first_output(payload: &Value, ctx: &mut FileParseContext) {
    let Some(item_type) = payload.pointer("/item/type").and_then(|v| v.as_str()) else {
        return;
    };
    if !CODEX_GENERATED_ITEM_TYPES.contains(&item_type) {
        return;
    }
    let Some(started) = parse_timestamp_ms(payload.get("started_at_ms")) else {
        return;
    };
    if ctx.last_prompt_ts_ms.is_some_and(|anchor| started < anchor) {
        return;
    }
    if ctx.codex_first_output_ts_ms.is_none_or(|prev| started < prev) {
        ctx.codex_first_output_ts_ms = Some(started);
    }
}

/// Resolve the current step's end-to-end duration, TTFT and decode window at a `token_count`.
fn codex_step_timing(ctx: &FileParseContext, token_count_ts_ms: i64) -> CodexStepTiming {
    let start = ctx.last_prompt_ts_ms;
    let within = |d: i64| (d > 0 && d <= CODEX_MAX_STEP_MS).then_some(d);
    // `token_usage_record` is the response-completed marker; older logs only carry `token_count`.
    let end = ctx
        .codex_response_end_ts_ms
        .filter(|&e| e <= token_count_ts_ms && start.is_none_or(|s| e >= s))
        .unwrap_or(token_count_ts_ms);
    let first = ctx
        .codex_first_output_ts_ms
        .filter(|&f| f < end && start.is_none_or(|s| f >= s));
    let decode_ms = first.and_then(|f| within(end - f));
    let duration_ms = start.and_then(|s| within(end - s)).or(decode_ms);
    let ttft_ms = match (start, first) {
        (Some(s), Some(f)) => within(f - s),
        _ => None,
    };
    CodexStepTiming {
        duration_ms,
        ttft_ms,
        decode_ms,
    }
}

fn is_codex_injected_preamble(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("# agents.md")
        || lower.starts_with("agents.md instructions")
        || lower.contains("<instructions>")
        || trimmed.starts_with("# 工作偏好")
        || trimmed.contains("这些是跨项目的工作偏好")
        || lower.starts_with("the following is the codex agent history")
        || lower.starts_with("the following is a summary of")
        || lower.starts_with("another language model started to solve this problem")
        || lower.starts_with("[plan review")
        || lower.starts_with("<context_summary>")
        || lower.starts_with("<compacted_context>")
}

fn extract_codex_user_prompt(content: Option<&Value>) -> Option<String> {
    let val = content?;
    match val {
        Value::String(s) if !is_codex_injected_preamble(s) => sanitize_session_title(s),
        Value::Array(items) => {
            for item in items {
                if let Some(s) = item
                    .get("text")
                    .or_else(|| item.get("input_text"))
                    .and_then(|v| v.as_str())
                {
                    if !is_codex_injected_preamble(s) {
                        if let Some(clean) = sanitize_session_title(s) {
                            return Some(clean);
                        }
                    }
                }
            }
            None
        }
        _ => extract_text_from_content(Some(val)).filter(|s| !is_codex_injected_preamble(s)),
    }
}

fn read_codex_totals(obj: &Value) -> CodexRawTotals {
    CodexRawTotals {
        input_tokens: get_i64(obj, &["input_tokens"]),
        cached_input_tokens: get_i64(obj, &["cached_input_tokens"]),
        output_tokens: get_i64(obj, &["output_tokens"]),
        reasoning_output_tokens: get_i64(obj, &["reasoning_output_tokens"]),
    }
}

fn extract_rate_limits(payload: &Value, observed_at_ms: i64) -> Vec<ObservedRateLimitWindow> {
    let Some(rl) = payload
        .get("rate_limits")
        .or_else(|| payload.get("info").and_then(|i| i.get("rate_limits")))
        .and_then(|v| v.as_object())
    else {
        return Vec::new();
    };
    let plan_hint = rl
        .get("plan_type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut out = Vec::new();
    for (window_name, win_val) in rl {
        if win_val.is_null() {
            continue;
        }
        let Some(used_percent) = win_val.get("used_percent").and_then(|v| v.as_f64()) else {
            continue;
        };
        let window_minutes = win_val.get("window_minutes").and_then(|v| v.as_i64());
        let is_zero_pct = !used_percent.is_finite() || used_percent <= 0.0;
        let resets_at_ms = parse_timestamp_ms(win_val.get("resets_at"))
            .filter(|&ts| ts > 0)
            .or_else(|| {
                win_val
                    .get("resets_in_seconds")
                    .and_then(|v| v.as_i64())
                    .filter(|&secs| secs > 0 || !is_zero_pct)
                    .map(|secs| observed_at_ms + secs.max(0) * 1000)
            });
        out.push(ObservedRateLimitWindow {
            provider_id: provider_ids::CODEX.to_string(),
            window_name: window_name.clone(),
            used_percent,
            window_minutes,
            resets_at_ms,
            observed_at_ms,
            source: Some("local_log".to_string()),
            plan_hint: plan_hint.clone(),
            account_key: None,
        });
    }
    out
}

fn parse_credit_amount_micro(val: &Value) -> Option<(i64, bool)> {
    if let Some(f) = val.as_f64().filter(|n| n.is_finite() && *n >= 0.0) {
        return Some(((f * 1_000_000.0).round() as i64, false));
    }
    let raw = val.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let is_usd = raw.starts_with('$');
    let cleaned: String = raw
        .trim_start_matches('$')
        .chars()
        .filter(|c| *c != ',' && !c.is_whitespace())
        .collect();
    let parsed: f64 = cleaned.parse().ok()?;
    if !parsed.is_finite() || parsed < 0.0 {
        return None;
    }
    Some(((parsed * 1_000_000.0).round() as i64, is_usd))
}

fn extract_codex_credits(payload: &Value, observed_at_ms: i64) -> Option<ProviderBalanceSnapshot> {
    let rl = payload
        .get("rate_limits")
        .or_else(|| payload.get("info").and_then(|i| i.get("rate_limits")))?;
    let credits = rl.get("credits").and_then(|v| v.as_object())?;
    let unlimited = credits
        .get("unlimited")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let has_credits = credits
        .get("has_credits")
        .or_else(|| credits.get("hasCredits"))
        .and_then(|v| v.as_bool());

    if unlimited {
        return Some(ProviderBalanceSnapshot {
            provider_id: provider_ids::CODEX.to_string(),
            currency: "CREDITS_UNLIMITED".to_string(),
            total_balance_micro: Some(0),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: observed_at_ms,
        });
    }

    let parsed_balance = credits.get("balance").and_then(parse_credit_amount_micro);
    if has_credits == Some(false) && parsed_balance.is_none_or(|(micro, _)| micro == 0) {
        return Some(ProviderBalanceSnapshot {
            provider_id: provider_ids::CODEX.to_string(),
            currency: "CREDITS_NONE".to_string(),
            total_balance_micro: None,
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: observed_at_ms,
        });
    }

    if let Some((micro, is_usd)) = parsed_balance {
        let currency = if is_usd { "USD" } else { "CREDITS" };
        return Some(ProviderBalanceSnapshot {
            provider_id: provider_ids::CODEX.to_string(),
            currency: currency.to_string(),
            total_balance_micro: Some(micro),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: observed_at_ms,
        });
    }
    None
}

/// Discover existing `session_index.jsonl` files in the given rollout roots or right above them
/// (a Codex home keeps its index next to `sessions/`).
pub fn codex_session_index_paths(roots: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut index_paths = BTreeSet::new();
    for root in roots {
        let direct = root.join("session_index.jsonl");
        if direct.is_file() {
            index_paths.insert(direct);
        }
        if let Some(parent) = root.parent() {
            let parent_idx = parent.join("session_index.jsonl");
            if parent_idx.is_file() {
                index_paths.insert(parent_idx);
            }
        }
    }
    index_paths
}

/// Read-only loader for Codex's official `~/.codex/session_index.jsonl` explicit thread names.
pub fn load_codex_session_index_titles(roots: &[PathBuf]) -> Vec<SessionTitleRecord> {
    let index_paths = codex_session_index_paths(roots);

    let mut latest_by_session: HashMap<String, SessionTitleRecord> = HashMap::new();
    for path in index_paths {
        let Ok(file) = open_shared_readonly(&path) else {
            continue;
        };
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        while reader.read_line(&mut line).ok().is_some_and(|n| n > 0) {
            if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
                let sid = val
                    .get("id")
                    .or_else(|| val.get("session_id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let raw_name = val
                    .get("thread_name")
                    .or_else(|| val.get("title"))
                    .and_then(|v| v.as_str());
                if let (Some(sid), Some(raw_name)) = (sid, raw_name) {
                    if let Some(clean_title) = sanitize_session_title(raw_name) {
                        let ts_ms = parse_timestamp_ms(val.get("updated_at")).unwrap_or(0);
                        let key = format!("{}:{}", provider_ids::CODEX, sid);
                        let should_insert = latest_by_session
                            .get(&key)
                            .is_none_or(|prev| ts_ms >= prev.updated_at_ms);
                        let source = if is_background_title_str(&clean_title) {
                            "background"
                        } else {
                            "explicit"
                        };
                        if should_insert {
                            latest_by_session.insert(
                                key.clone(),
                                SessionTitleRecord {
                                    session_key: key,
                                    provider_id: provider_ids::CODEX.to_string(),
                                    title: clean_title,
                                    source: source.to_string(),
                                    updated_at_ms: ts_ms,
                                },
                            );
                        }
                    }
                }
            }
            line.clear();
        }
    }

    latest_by_session.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn default_roots_cover_own_and_cindy_homes_including_archived_threads() {
        let roots = CodexParser::new().default_roots();
        let home = user_home_dir().expect("home");
        let own = home.join(".codex");
        assert!(roots.starts_with(&[own.join("sessions"), own.join("archived_sessions")]));
        for data_dir in cindy::data_dirs(Some(&home)) {
            let codex_home = data_dir.join("codex-home");
            assert!(roots.contains(&codex_home.join("sessions")));
            assert!(roots.contains(&codex_home.join("archived_sessions")));
        }
    }

    #[test]
    fn turn_context_does_not_overwrite_user_prompt_ts_and_extracts_title() {
        let parser = CodexParser::new();
        let mut ctx = parser.init_context(Path::new("C:/tmp/.codex/sessions/rollout-2026.jsonl"), "dev-1");

        let meta = r#"{"timestamp":"2026-11-16T01:00:00.000Z","type":"session_meta","payload":{"id":"codex-sess-1","cwd":"C:/Projects/TokenVane"}}"#;
        let user_item = r#"{"timestamp":"2026-11-16T01:00:01.000Z","type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":"<environment_context><cwd>C:/Projects</cwd></environment_context>\nImplement floating monitor"}]}}"#;
        let turn_ctx = r#"{"timestamp":"2026-11-16T01:00:04.800Z","type":"turn_context","payload":{"model":"gpt-5.3-codex"}}"#;
        let tok_ev = r#"{"timestamp":"2026-11-16T01:00:05.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":500,"cached_input_tokens":0,"output_tokens":240,"reasoning_output_tokens":0},"total_token_usage":{"input_tokens":500,"cached_input_tokens":0,"output_tokens":240,"reasoning_output_tokens":0}}}}"#;

        assert!(parser.parse_line(meta, &mut ctx).is_none());
        assert!(parser.parse_line(user_item, &mut ctx).is_none());
        assert!(parser.parse_line(turn_ctx, &mut ctx).is_none());
        let ev = parser
            .parse_line(tok_ev, &mut ctx)
            .and_then(|r| r.event)
            .expect("token_count event");

        // Must measure duration from user prompt (4000ms), NOT from turn_context (200ms -> 1200 tok/s spike)
        assert_eq!(ev.duration_ms, Some(4_000));
        // Legacy rollouts carry no streamed-item timestamps: end-to-end only, so no decode TPS sample.
        assert_eq!(ev.output_tps, None);
        assert_eq!(ev.ttft_ms, None);
        assert_eq!(
            ctx.session_title.as_ref().map(|t| t.0.as_str()),
            Some("Implement floating monitor")
        );
    }

    #[test]
    fn codex_ignores_compact_preamble_extracts_credits_and_reads_session_index() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_dir = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions_dir).expect("mkdir");
        let idx_path = dir.path().join("session_index.jsonl");
        std::fs::write(
            &idx_path,
            concat!(
                r#"{"id":"codex-s1","thread_name":"Old Title","updated_at":"2026-11-16T01:00:00Z"}"#,
                "\n",
                r#"{"id":"codex-s1","thread_name":"Renamed PayG Feature Thread","updated_at":"2026-11-16T02:00:00Z"}"#,
                "\n"
            ),
        )
        .expect("write session index");

        let index_titles =
            load_codex_session_index_titles(std::slice::from_ref(&sessions_dir));
        assert_eq!(index_titles.len(), 1);
        assert_eq!(index_titles[0].session_key, "codex:codex-s1");
        assert_eq!(index_titles[0].title, "Renamed PayG Feature Thread");
        assert_eq!(index_titles[0].source, "explicit");

        let parser = CodexParser::new();
        let mut ctx = parser.init_context(&sessions_dir.join("rollout-1.jsonl"), "dev-1");
        let compact_msg = r#"{"timestamp":"2026-11-16T03:00:00.000Z","type":"response_item","payload":{"role":"user","content":[{"type":"input_text","text":"The following is the Codex agent history. Some earlier turns were compacted..."}]}}"#;
        let first_real_msg = r#"{"timestamp":"2026-11-16T00:10:00.000Z","type":"event_msg","payload":{"type":"user_message","message":"Fix Codex credits extraction"}}"#;
        let second_msg = r#"{"timestamp":"2026-11-16T04:00:00.000Z","type":"event_msg","payload":{"type":"user_message","message":"Thanks, now run tests"}}"#;

        assert!(parser.parse_line(compact_msg, &mut ctx).is_none());
        assert_eq!(ctx.session_title, None);

        assert!(parser.parse_line(first_real_msg, &mut ctx).is_none());
        assert!(parser.parse_line(second_msg, &mut ctx).is_none());
        assert_eq!(
            ctx.session_title.as_ref().map(|t| t.0.as_str()),
            Some("Fix Codex credits extraction")
        );

        let tok_with_credits = r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"plan_type":"plus","credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#;
        let parsed = parser
            .parse_line(tok_with_credits, &mut ctx)
            .expect("credits parsed");
        let bal = parsed.balance.expect("balance snapshot");
        assert_eq!(bal.currency, "CREDITS");
        assert_eq!(bal.total_balance_micro, Some(766_760_000));

        for no_credits in [
            r#"{"timestamp":"2026-11-16T04:00:06.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"plan_type":"plus","credits":{"has_credits":false,"unlimited":false,"balance":"0"}},"info":null}}"#,
            r#"{"timestamp":"2026-11-16T04:00:07.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"plan_type":"plus","credits":{"has_credits":false,"unlimited":false,"balance":null}},"info":null}}"#,
        ] {
            let cleared = parser
                .parse_line(no_credits, &mut ctx)
                .and_then(|r| r.balance)
                .expect("clear sentinel");
            assert_eq!(cleared.currency, "CREDITS_NONE");
            assert_eq!(cleared.total_balance_micro, None);
        }
    }

    #[test]
    fn codex_never_fabricates_gpt5_codex_and_marks_guardian_background_sessions() {
        let parser = CodexParser::new();
        let mut ctx_no_model = parser.init_context(Path::new("C:/tmp/nonexistent/rollout-no-model.jsonl"), "dev-1");
        let tok_no_model = r#"{"timestamp":"2026-11-16T04:10:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":0}}}}"#;
        let ev_unknown = parser
            .parse_line(tok_no_model, &mut ctx_no_model)
            .and_then(|r| r.event)
            .expect("event without explicit model");
        assert_eq!(ev_unknown.model_id, "codex-unknown");

        // Extracts nested collaboration_mode.settings.model and subagent/guardian background metadata
        let mut ctx_collab = parser.init_context(Path::new("C:/tmp/nonexistent/rollout-collab.jsonl"), "dev-1");
        let turn_nested = r#"{"timestamp":"2026-11-16T04:11:00.000Z","type":"turn_context","payload":{"collaboration_mode":{"mode":"default","settings":{"model":"gpt-5.4","reasoning_effort":"high"}}}}"#;
        assert!(parser.parse_line(turn_nested, &mut ctx_collab).is_none());
        let tok_nested = r#"{"timestamp":"2026-11-16T04:11:05.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":0}}}}"#;
        let ev_54 = parser
            .parse_line(tok_nested, &mut ctx_collab)
            .and_then(|r| r.event)
            .expect("nested model event");
        assert_eq!(ev_54.model_id, "gpt-5.4");

        let mut ctx_bg = parser.init_context(Path::new("C:/tmp/nonexistent/rollout-guardian.jsonl"), "dev-1");
        let bg_meta = r#"{"timestamp":"2026-11-16T04:12:00.000Z","type":"session_meta","payload":{"id":"codex-guardian-1","source":{"subagent":"guardian"},"cwd":"C:/Projects/TokenVane"}}"#;
        let bg_turn = r#"{"timestamp":"2026-11-16T04:12:01.000Z","type":"turn_context","payload":{"model":"codex-auto-review"}}"#;
        assert!(parser.parse_line(bg_meta, &mut ctx_bg).is_none());
        assert!(parser.parse_line(bg_turn, &mut ctx_bg).is_none());
        assert!(ctx_bg.is_background_session);
        let title_rec = ctx_bg
            .take_session_title_record(provider_ids::CODEX)
            .expect("background title");
        assert_eq!(title_rec.source, "background");

        // session_index.jsonl Guardian review entries emit source = "background"
        let dir = tempfile::tempdir().expect("tempdir");
        let sessions_dir = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions_dir).expect("mkdir");
        std::fs::write(
            dir.path().join("session_index.jsonl"),
            r#"{"id":"codex-guardian-1","thread_name":"Guardian review","updated_at":"2026-11-16T04:12:05Z"}"#,
        )
        .expect("write idx");
        let idx =
            load_codex_session_index_titles(std::slice::from_ref(&sessions_dir));
        assert_eq!(idx.len(), 1);
        assert_eq!(idx[0].source, "background");
    }

    fn codex_line(ts: &str, top_type: &str, payload: &str) -> String {
        format!(r#"{{"timestamp":"{ts}","type":"{top_type}","payload":{payload}}}"#)
    }

    fn codex_token_count(ts: &str, total_out: i64, last_out: i64, last_reasoning: i64) -> String {
        codex_line(
            ts,
            "event_msg",
            &format!(
                r#"{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{tin},"cached_input_tokens":0,"output_tokens":{total_out},"reasoning_output_tokens":0}},"last_token_usage":{{"input_tokens":1000,"cached_input_tokens":0,"output_tokens":{last_out},"reasoning_output_tokens":{last_reasoning}}}}}}}"#,
                tin = 1000 + total_out
            ),
        )
    }

    fn codex_item(ts: &str, item_type: &str, started_ms: i64, completed_ms: i64) -> String {
        codex_line(
            ts,
            "event_msg",
            &format!(
                r#"{{"type":"item_completed","item":{{"type":"{item_type}","id":"it"}},"started_at_ms":{started_ms},"completed_at_ms":{completed_ms}}}"#
            ),
        )
    }

    fn ms(ts: &str) -> i64 {
        parse_timestamp_ms(Some(&Value::String(ts.to_string()))).expect("ts")
    }

    #[test]
    fn codex_measures_decode_window_for_every_agentic_step() {
        let parser = CodexParser::new();
        let mut ctx = parser.init_context(Path::new("C:/tmp/nonexistent/rollout-decode.jsonl"), "dev-1");
        let feed = |ctx: &mut FileParseContext, line: &str| parser.parse_line(line, ctx).and_then(|r| r.event);

        // Step 1: prompt @0s, first streamed AgentMessage @4.5s, response completed @9.5s,
        // tool runs (CommandExecution started mid-stream must be ignored), token_count @10s.
        let user = codex_line(
            "2026-10-28T09:00:00.000Z",
            "response_item",
            r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"Ship the decode fix"}]}"#,
        );
        assert!(feed(&mut ctx, &user).is_none());
        let t0 = ms("2026-10-28T09:00:00.000Z");
        assert!(feed(&mut ctx, &codex_item("2026-10-28T09:00:06.000Z", "AgentMessage", t0 + 4_500, t0 + 6_000)).is_none());
        assert!(feed(&mut ctx, &codex_item("2026-10-28T09:00:09.200Z", "CommandExecution", t0 + 3_000, t0 + 9_200)).is_none());
        let record = codex_line("2026-10-28T09:00:09.500Z", "token_usage_record", r#"{"usage":{"output_tokens":250}}"#);
        assert!(feed(&mut ctx, &record).is_none());
        let s1 = feed(&mut ctx, &codex_token_count("2026-10-28T09:00:10.000Z", 250, 250, 0)).expect("step 1");
        assert_eq!(s1.duration_ms, Some(9_500));
        assert_eq!(s1.ttft_ms, Some(4_500));
        assert!((s1.output_tps.expect("step 1 tps") - 50.0).abs() < 1e-6);

        // Step 2 (tool-call only, no streamed Reasoning/AgentMessage): anchored at the previous
        // token_count, keeps an end-to-end duration but contributes no decode TPS sample.
        let record2 = codex_line("2026-10-28T09:00:16.000Z", "token_usage_record", r#"{"usage":{"output_tokens":150}}"#);
        assert!(feed(&mut ctx, &record2).is_none());
        let s2 = feed(&mut ctx, &codex_token_count("2026-10-28T09:00:17.000Z", 400, 150, 0)).expect("step 2");
        assert_eq!(s2.duration_ms, Some(6_000));
        assert_eq!(s2.ttft_ms, None);
        assert_eq!(s2.output_tps, None);

        // Step 3: reasoning starts streaming 2s after the step anchor; reasoning tokens count as output.
        let t2 = ms("2026-10-28T09:00:17.000Z");
        assert!(feed(&mut ctx, &codex_item("2026-10-28T09:00:20.000Z", "Reasoning", t2 + 2_000, t2 + 3_000)).is_none());
        assert!(feed(&mut ctx, &codex_item("2026-10-28T09:00:24.000Z", "AgentMessage", t2 + 5_000, t2 + 7_000)).is_none());
        let record3 = codex_line("2026-10-28T09:00:27.000Z", "token_usage_record", r#"{"usage":{"output_tokens":800}}"#);
        assert!(feed(&mut ctx, &record3).is_none());
        let s3 = feed(&mut ctx, &codex_token_count("2026-10-28T09:00:27.500Z", 1200, 800, 300)).expect("step 3");
        assert_eq!(s3.duration_ms, Some(10_000));
        assert_eq!(s3.ttft_ms, Some(2_000));
        assert_eq!(s3.reasoning_tokens, 300);
        assert!((s3.output_tps.expect("step 3 tps") - 100.0).abs() < 1e-6);
    }

    #[test]
    fn codex_step_timing_rejects_stale_items_and_falls_back_to_token_count_end() {
        let parser = CodexParser::new();
        let mut ctx = parser.init_context(Path::new("C:/tmp/nonexistent/rollout-stale.jsonl"), "dev-1");
        let user = codex_line(
            "2026-10-28T10:00:00.000Z",
            "event_msg",
            r#"{"type":"user_message","message":"Next request"}"#,
        );
        assert!(parser.parse_line(&user, &mut ctx).is_none());
        let t0 = ms("2026-10-28T10:00:00.000Z");
        // An item that started before the step anchor belongs to an earlier request: ignored.
        assert!(parser
            .parse_line(&codex_item("2026-10-28T10:00:01.000Z", "AgentMessage", t0 - 5_000, t0 + 1_000), &mut ctx)
            .is_none());
        assert_eq!(ctx.codex_first_output_ts_ms, None);
        // Without `token_usage_record`, the token_count timestamp closes the decode window.
        assert!(parser
            .parse_line(&codex_item("2026-10-28T10:00:03.000Z", "Reasoning", t0 + 1_000, t0 + 3_000), &mut ctx)
            .is_none());
        let ev = parser
            .parse_line(&codex_token_count("2026-10-28T10:00:05.000Z", 200, 200, 0), &mut ctx)
            .and_then(|r| r.event)
            .expect("event");
        assert_eq!(ev.duration_ms, Some(5_000));
        assert_eq!(ev.ttft_ms, Some(1_000));
        assert!((ev.output_tps.expect("tps") - 50.0).abs() < 1e-6);
        // Step state resets after each emitted token_count.
        assert_eq!(ctx.codex_first_output_ts_ms, None);
        assert_eq!(ctx.codex_response_end_ts_ms, None);
        assert_eq!(ctx.last_prompt_ts_ms, Some(ms("2026-10-28T10:00:05.000Z")));
    }

    #[test]
    fn codex_login_status_parser_auth_errors_and_lody_binary_lookup() {
        assert_eq!(parse_codex_login_status(true, "Logged in using ChatGPT\n", ""), Ok(true));
        assert_eq!(parse_codex_login_status(false, "Not logged in\n", ""), Ok(false));
        assert_eq!(
            parse_codex_login_status(true, "\x1b[31mNot logged in\x1b[0m", ""),
            Ok(false)
        );
        assert!(parse_codex_login_status(false, "", "unexpected internal error").is_err());

        assert!(is_codex_auth_error("Not logged in"));
        assert!(is_codex_auth_error("Codex CLI 登录已失效，请在应用内重新登录"));
        assert!(is_codex_auth_error("invalid_grant while refreshing token"));
        assert!(!is_codex_auth_error("request timed out connecting to auth.openai.com"));
        assert!(!is_codex_auth_error("unexpected EOF"));

        let temp = tempfile::tempdir().expect("tempdir");
        let lody_codex = temp
            .path()
            .join(".lody")
            .join("agent-binaries")
            .join("codex")
            .join("0.177.3")
            .join("win32-x64")
            .join("bin");
        std::fs::create_dir_all(&lody_codex).expect("mkdir lody codex");
        let bin = lody_codex.join("codex.exe");
        std::fs::write(&bin, b"MZ").expect("write lody codex");
        assert_eq!(
            crate::providers::resolve_lody_managed_binary(temp.path(), "codex", &["codex.exe"])
                .as_ref(),
            Some(&bin)
        );
    }
}
