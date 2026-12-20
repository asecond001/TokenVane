//! Claude Code official CLI subscription + quota probe.
//!
//! Compliance boundary (AGENTS.md §3.1.4): only the documented, non-interactive public CLI
//! commands `claude auth status --json` and `claude -p -- /usage` are spawned. `/usage` is a local
//! slash command (`num_turns = 0`, zero tokens), so probing never consumes subscription quota.
//! TokenVane never reads `~/.claude/.credentials.json`, never touches OAuth tokens and never calls
//! private Anthropic endpoints.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use serde_json::Value;
use tokvane_core::account_quota::compute_account_key;
use tokvane_core::domain::{provider_ids, ObservedRateLimitWindow, ProviderBalanceSnapshot};

use crate::error::{CollectorError, CollectorResult};
use crate::providers::user_home_dir;

/// Human-readable endpoint label reported in refresh outcomes.
pub const CLAUDE_CLI_ENDPOINT: &str = "claude auth status --json + claude -p -- /usage";

const AUTH_STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const USAGE_TIMEOUT: Duration = Duration::from_secs(40);
const CLAUDE_BACKOFF_BASE: Duration = Duration::from_secs(5 * 60);
const CLAUDE_BACKOFF_MAX: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Default)]
struct ClaudeProbeBackoff {
    auth_paused: Option<String>,
    consecutive_failures: u32,
    retry_after: Option<Instant>,
}

static CLAUDE_BACKOFF: Mutex<ClaudeProbeBackoff> = Mutex::new(ClaudeProbeBackoff {
    auth_paused: None,
    consecutive_failures: 0,
    retry_after: None,
});

/// Drop the cached `claude auth status` result and resume probing (e.g. after manual sync or login).
pub fn invalidate_claude_auth_cache() {
    if let Ok(mut guard) = CLAUDE_BACKOFF.lock() {
        *guard = ClaudeProbeBackoff::default();
    }
}

pub(crate) fn claude_backoff_delay(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let factor = 1u32
        .checked_shl(failures.saturating_sub(1).min(16))
        .unwrap_or(u32::MAX);
    CLAUDE_BACKOFF_BASE
        .checked_mul(factor)
        .map_or(CLAUDE_BACKOFF_MAX, |d| d.min(CLAUDE_BACKOFF_MAX))
}

fn paused_claude_auth_error() -> Option<String> {
    CLAUDE_BACKOFF.lock().ok()?.auth_paused.clone()
}

fn claude_backoff_remaining() -> Option<Duration> {
    let guard = CLAUDE_BACKOFF.lock().ok()?;
    let until = guard.retry_after?;
    until.checked_duration_since(Instant::now())
}

fn pause_claude_probes(reason: &str) {
    if let Ok(mut guard) = CLAUDE_BACKOFF.lock() {
        guard.auth_paused = Some(reason.to_string());
        guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
        guard.retry_after = None;
    }
}

fn record_claude_probe_result(err_msg: Option<&str>) {
    if let Ok(mut guard) = CLAUDE_BACKOFF.lock() {
        match err_msg {
            None => {
                *guard = ClaudeProbeBackoff::default();
            }
            Some(msg) if is_claude_auth_error(msg) => {
                guard.auth_paused = Some(msg.to_string());
                guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
                guard.retry_after = None;
            }
            Some(_) => {
                guard.consecutive_failures = guard.consecutive_failures.saturating_add(1);
                guard.retry_after =
                    Some(Instant::now() + claude_backoff_delay(guard.consecutive_failures));
            }
        }
    }
}

/// Hardening flags: user-level settings only, no MCP servers, no tools, no session persistence.
const USAGE_ARGS: &[&str] = &[
    "--setting-sources",
    "user",
    "--strict-mcp-config",
    "--tools",
    "",
    "--no-session-persistence",
    "-p",
    "--output-format",
    "json",
    "--",
    "/usage",
];

/// Parsed subset of `claude auth status --json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClaudeAuthStatus {
    pub logged_in: bool,
    pub auth_method: Option<String>,
    pub subscription_type: Option<String>,
    pub plan_tier: Option<String>,
    /// One-way fingerprint of organization + e-mail; the raw identity is dropped while parsing.
    pub account_key: Option<String>,
}

impl ClaudeAuthStatus {
    /// Combined plan hint consumed by auto-subscription discovery (e.g. `"pro"`, `"max max_20x"`).
    pub fn plan_hint(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        for raw in [&self.subscription_type, &self.plan_tier].into_iter().flatten() {
            let trimmed = raw.trim().to_ascii_lowercase();
            if !trimmed.is_empty() && !parts.contains(&trimmed) {
                parts.push(trimmed);
            }
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    fn uses_subscription(&self) -> bool {
        self.auth_method
            .as_deref()
            .map(|m| m.eq_ignore_ascii_case("claude.ai"))
            .unwrap_or(false)
            || self.subscription_type.is_some()
    }
}

#[cfg(any(windows, test))]
fn npm_native_claude_exe(dir: &Path) -> PathBuf {
    dir.join("node_modules")
        .join("@anthropic-ai")
        .join("claude-code")
        .join("bin")
        .join("claude.exe")
}

#[cfg(any(windows, test))]
fn resolve_windows_claude_candidates(
    home: Option<&Path>,
    path_dirs: &[PathBuf],
    app_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = home {
        candidates.push(home.join(".local").join("bin").join("claude.exe"));
    }
    for dir in path_dirs {
        candidates.push(dir.join("claude.exe"));
        candidates.push(npm_native_claude_exe(dir));
        candidates.push(dir.join("claude.cmd"));
    }
    if let Some(app_data) = app_data {
        let npm_dir = app_data.join("npm");
        candidates.push(npm_native_claude_exe(&npm_dir));
        candidates.push(npm_dir.join("claude.cmd"));
    }
    if let Some(home) = home {
        candidates.push(home.join(".claude").join("local").join("claude.exe"));
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local_app_data)
                .join("Programs")
                .join("claude")
                .join("claude.exe"),
        );
    }
    candidates
}

/// Locate the official Claude Code CLI executable (native installer or npm shim).
pub fn resolve_claude_cli_binary() -> Option<PathBuf> {
    if let Some(override_bin) = std::env::var_os("TOKENVANE_CLAUDE_BIN") {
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
        candidates.extend(resolve_windows_claude_candidates(
            home.as_deref(),
            &path_dirs,
            app_data.as_deref(),
        ));
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = user_home_dir() {
            candidates.push(home.join(".local").join("bin").join("claude"));
            candidates.push(home.join(".claude").join("local").join("claude"));
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/claude"));
        candidates.push(PathBuf::from("/usr/local/bin/claude"));
        if let Some(path_env) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_env) {
                candidates.push(dir.join("claude"));
            }
        }
    }

    if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(found);
    }

    #[cfg(windows)]
    let lody_bins: &[&str] = &["claude.exe", "claude.cmd"];
    #[cfg(not(windows))]
    let lody_bins: &[&str] = &["claude"];
    user_home_dir().and_then(|home| {
        crate::providers::resolve_lody_managed_binary(&home, "claude-code", lody_bins)
    })
}

/// Dedicated private working directory for CLI probes so no project-level settings are loaded.
pub(crate) fn claude_probe_dir() -> CollectorResult<PathBuf> {
    crate::providers::provider_probe_dir("claude-probe")
}

struct CliOutput {
    success: bool,
    status_desc: String,
    stdout: String,
    stderr: String,
}

fn run_claude_cli_blocking(
    bin_path: &Path,
    args: &[&str],
    cwd: &Path,
    timeout: Duration,
) -> CollectorResult<CliOutput> {
    // Rust std escapes arguments for `.cmd` / `.bat` shims safely (including empty strings).
    let mut cmd = std::process::Command::new(bin_path);
    cmd.args(args)
        .current_dir(cwd)
        .env("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1")
        // Documented Claude Code switches: a read-only probe must never self-update the user's CLI
        // or start telemetry/error-reporting helpers, which also keeps background helper
        // processes (and any console windows they might create) to a minimum.
        .env("DISABLE_AUTOUPDATER", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    crate::cli_process::apply_headless_no_browser_env(&mut cmd);
    crate::cli_process::configure_hidden_cli_command(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| CollectorError::Compliance(format!("启动 Claude Code CLI 失败: {e}")))?;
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

        let deadline = std::time::Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        job_guard.terminate_tree();
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(CollectorError::Compliance(format!(
                            "调用 Claude Code CLI 超时（>{}s）",
                            timeout.as_secs()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(e) => {
                    job_guard.terminate_tree();
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(CollectorError::Compliance(format!(
                        "等待 Claude Code CLI 退出失败: {e}"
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
    Ok(CliOutput {
        success: status.success(),
        status_desc: status.to_string(),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

fn stderr_snippet(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Warning: no stdin"))
        .take(2)
        .collect::<Vec<_>>()
        .join(" | ")
        .chars()
        .take(180)
        .collect()
}

fn extract_json_object(raw: &str) -> Option<Value> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end < start {
        return None;
    }
    serde_json::from_str(&raw[start..=end]).ok()
}

fn non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Parse `claude auth status --json`. Personal identity fields (email, org) only feed the one-way
/// `account_key` and are never kept.
pub fn parse_claude_auth_status(raw: &str) -> CollectorResult<ClaudeAuthStatus> {
    let root = extract_json_object(raw).ok_or_else(|| {
        CollectorError::Compliance("claude auth status 待返回有效 JSON".to_string())
    })?;
    Ok(ClaudeAuthStatus {
        logged_in: root.get("loggedIn").and_then(|v| v.as_bool()).unwrap_or(false),
        auth_method: non_empty_str(root.get("authMethod")),
        subscription_type: non_empty_str(root.get("subscriptionType")),
        plan_tier: non_empty_str(root.get("planTier")),
        account_key: non_empty_str(root.get("orgId"))
            .zip(non_empty_str(root.get("email")))
            .and_then(|(org, email)| {
                compute_account_key(
                    provider_ids::CLAUDE_CODE,
                    &[&org.to_ascii_lowercase(), &email.to_ascii_lowercase()],
                )
            }),
    })
}

/// Classify a `/usage` quota line into `(window_name, window_minutes)`.
fn classify_usage_line(label: &str) -> Option<(String, i64)> {
    let lower = label.trim().to_ascii_lowercase();
    if lower.starts_with("current session") {
        return Some(("5h".to_string(), 300));
    }
    if lower.starts_with("current week") {
        let scope = label
            .find('(')
            .and_then(|s| label[s + 1..].find(')').map(|e| label[s + 1..s + 1 + e].trim()))
            .unwrap_or("");
        let scope_lower = scope.to_ascii_lowercase();
        if scope.is_empty() || scope_lower.contains("all models") {
            return Some(("7d".to_string(), 10_080));
        }
        let pretty = scope
            .trim_end_matches(" only")
            .trim_end_matches(" Only")
            .trim();
        return Some((format!("{pretty} · 7d 周限额"), 10_080));
    }
    None
}

fn parse_used_percent(rest: &str) -> Option<f64> {
    let pct_idx = rest.find('%')?;
    let num_str: String = rest[..pct_idx]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let value: f64 = num_str.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    let after = rest[pct_idx + 1..].trim_start().to_ascii_lowercase();
    let used = if after.starts_with("left") || after.starts_with("remaining") {
        100.0 - value
    } else {
        value
    };
    Some(used.clamp(0.0, 100.0))
}

fn parse_month(token: &str) -> Option<u32> {
    let lower = token.trim_end_matches('.').to_ascii_lowercase();
    if lower.len() < 3 {
        return None;
    }
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    MONTHS
        .iter()
        .position(|m| lower.starts_with(m))
        .map(|i| i as u32 + 1)
}

fn parse_clock(token: &str, meridiem: Option<&str>) -> Option<NaiveTime> {
    let lower = token.to_ascii_lowercase();
    let (body, suffix) = if let Some(b) = lower.strip_suffix("am") {
        (b.to_string(), Some("am"))
    } else if let Some(b) = lower.strip_suffix("pm") {
        (b.to_string(), Some("pm"))
    } else {
        (lower.clone(), meridiem)
    };
    let mut parts = body.split(':');
    let hour: u32 = parts.next()?.trim().parse().ok()?;
    let minute: u32 = match parts.next() {
        Some(m) => m.trim().parse().ok()?,
        None => 0,
    };
    let hour24 = match suffix {
        Some("am") => {
            if hour == 12 {
                0
            } else {
                hour
            }
        }
        Some("pm") => {
            if hour == 12 {
                12
            } else {
                hour + 12
            }
        }
        _ => {
            // Bare numbers without `:` are not clock values (avoid matching day numbers).
            if !body.contains(':') {
                return None;
            }
            hour
        }
    };
    NaiveTime::from_hms_opt(hour24, minute, 0)
}

fn strip_ansi_codes(input: &str) -> String {
    crate::providers::strip_ansi_codes(input)
}

fn parse_relative_reset_ms(phrase: &str, now_ms: i64) -> Option<i64> {
    let cleaned = phrase
        .split('(')
        .next()
        .unwrap_or(phrase)
        .replace(',', " ");
    let mut tokens = cleaned.split_whitespace().peekable();
    if matches!(tokens.peek(), Some(&tok) if tok.eq_ignore_ascii_case("in")) {
        tokens.next();
    } else if !cleaned.to_ascii_lowercase().contains("in ") {
        // Still allow bare relative tokens like "4h 30m" when no clock/date is present,
        // checked safely below by requiring explicit unit suffixes.
    }

    let mut total_secs: i64 = 0;
    let mut matched = false;
    let token_vec: Vec<&str> = tokens.collect();
    let mut idx = 0;
    while idx < token_vec.len() {
        let tok = token_vec[idx].to_ascii_lowercase();
        let mut consumed_unit = false;
        let split_pos = tok.find(|c: char| !c.is_ascii_digit());
        if let Some(pos) = split_pos {
            if pos > 0 {
                if let Ok(val) = tok[..pos].parse::<i64>() {
                    let unit = tok[pos..].trim_end_matches('.');
                    let mult = match unit {
                        "d" | "day" | "days" => Some(86_400),
                        "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600),
                        "m" | "min" | "mins" | "minute" | "minutes" => Some(60),
                        "s" | "sec" | "secs" | "second" | "seconds" => Some(1),
                        _ => None,
                    };
                    if let Some(m) = mult {
                        total_secs = total_secs.saturating_add(val.saturating_mul(m));
                        matched = true;
                        consumed_unit = true;
                    }
                }
            }
        } else if let Ok(val) = tok.parse::<i64>() {
            if let Some(next_tok) = token_vec.get(idx + 1) {
                let unit = next_tok.to_ascii_lowercase();
                let unit = unit.trim_end_matches('.');
                let mult = match unit {
                    "d" | "day" | "days" => Some(86_400),
                    "h" | "hr" | "hrs" | "hour" | "hours" => Some(3_600),
                    "m" | "min" | "mins" | "minute" | "minutes" => Some(60),
                    "s" | "sec" | "secs" | "second" | "seconds" => Some(1),
                    _ => None,
                };
                if let Some(m) = mult {
                    total_secs = total_secs.saturating_add(val.saturating_mul(m));
                    matched = true;
                    consumed_unit = true;
                    idx += 1;
                }
            }
        }
        if !consumed_unit && tok.contains(':') {
            return None;
        }
        idx += 1;
    }

    (matched && total_secs > 0).then(|| now_ms.saturating_add(total_secs.saturating_mul(1_000)))
}

/// Parse a reset phrase such as `Nov 18, 6:20am (Asia/Shanghai)`, `6:20am (UTC)`, or `in 4h 30m`.
/// The CLI renders times in the machine's local zone; `(UTC)` is honored explicitly.
fn parse_reset_ms(phrase: &str, now_ms: i64) -> Option<i64> {
    if let Some(rel_ms) = parse_relative_reset_ms(phrase, now_ms) {
        return Some(rel_ms);
    }
    let (body, zone) = match phrase.find('(') {
        Some(idx) => (
            &phrase[..idx],
            phrase[idx + 1..].trim_end_matches(')').trim().to_string(),
        ),
        None => (phrase, String::new()),
    };
    let is_utc = zone.eq_ignore_ascii_case("utc") || zone.eq_ignore_ascii_case("etc/utc");

    let cleaned = body.replace(',', " ");
    let tokens: Vec<&str> = cleaned
        .split_whitespace()
        .filter(|t| !t.eq_ignore_ascii_case("at") && !t.eq_ignore_ascii_case("on"))
        .collect();

    let mut month: Option<u32> = None;
    let mut day: Option<u32> = None;
    let mut time: Option<NaiveTime> = None;
    for (i, tok) in tokens.iter().enumerate() {
        if month.is_none() {
            if let Some(m) = parse_month(tok) {
                month = Some(m);
                continue;
            }
        }
        if time.is_none() {
            let next = tokens.get(i + 1).map(|t| t.to_ascii_lowercase());
            let meridiem = match next.as_deref() {
                Some("am") => Some("am"),
                Some("pm") => Some("pm"),
                _ => None,
            };
            if let Some(t) = parse_clock(tok, meridiem) {
                time = Some(t);
                continue;
            }
        }
        if month.is_some() && day.is_none() {
            if let Ok(d) = tok.parse::<u32>() {
                if (1..=31).contains(&d) {
                    day = Some(d);
                }
            }
        }
    }
    let time = time?;

    let to_ms = |date: NaiveDate| -> Option<i64> {
        let ndt = date.and_time(time);
        if is_utc {
            Some(Utc.from_utc_datetime(&ndt).timestamp_millis())
        } else {
            Local
                .from_local_datetime(&ndt)
                .earliest()
                .map(|dt| dt.timestamp_millis())
        }
    };

    let now_date = if is_utc {
        Utc.timestamp_millis_opt(now_ms).single()?.date_naive()
    } else {
        Local.timestamp_millis_opt(now_ms).single()?.date_naive()
    };

    match (month, day) {
        (Some(m), Some(d)) => {
            let mut candidate = to_ms(NaiveDate::from_ymd_opt(now_date.year(), m, d)?)?;
            // Year rollover (e.g. printed `Jan 2` while it is late December).
            if candidate < now_ms - 86_400_000 {
                candidate = to_ms(NaiveDate::from_ymd_opt(now_date.year() + 1, m, d)?)?;
            }
            Some(candidate)
        }
        _ => {
            let today = to_ms(now_date)?;
            if today >= now_ms {
                Some(today)
            } else {
                to_ms(now_date.succ_opt()?)
            }
        }
    }
}

fn split_usage_label_and_rest(trimmed: &str) -> Option<(&str, &str)> {
    if let Some(colon) = trimmed.find(':') {
        let (label, rest) = trimmed.split_at(colon);
        return Some((label, &rest[1..]));
    }
    if let Some(dot_idx) = trimmed.find('·') {
        let (label, rest) = trimmed.split_at(dot_idx);
        return Some((label, &rest['·'.len_utf8()..]));
    }
    None
}

fn push_parsed_usage_window(
    windows: &mut Vec<ObservedRateLimitWindow>,
    window_name: String,
    window_minutes: i64,
    used_percent: f64,
    rest: &str,
    now_ms: i64,
    plan_hint: &Option<String>,
) {
    if windows.iter().any(|w| w.window_name == window_name) {
        return;
    }
    let resets_at_ms = rest
        .to_ascii_lowercase()
        .find("resets")
        .and_then(|idx| parse_reset_ms(rest[idx + "resets".len()..].trim(), now_ms));
    windows.push(ObservedRateLimitWindow {
        provider_id: provider_ids::CLAUDE_CODE.to_string(),
        window_name,
        used_percent,
        window_minutes: Some(window_minutes),
        resets_at_ms,
        observed_at_ms: now_ms,
        source: Some("official_cli".to_string()),
        plan_hint: plan_hint.clone(),
        account_key: None,
    });
}

/// Parse the `/usage` output (plain text or `--output-format json` envelope) into quota windows.
pub fn parse_claude_usage_output(
    raw: &str,
    now_ms: i64,
    plan_hint: Option<String>,
) -> CollectorResult<Vec<ObservedRateLimitWindow>> {
    let raw_text = match extract_json_object(raw) {
        Some(root) => {
            if root.get("is_error").and_then(|v| v.as_bool()) == Some(true) {
                let detail = non_empty_str(root.get("result"))
                    .unwrap_or_else(|| "CLI 返回错误".to_string());
                return Err(CollectorError::Compliance(format!(
                    "Claude CLI /usage 返回错误: {}",
                    detail.chars().take(160).collect::<String>()
                )));
            }
            non_empty_str(root.get("result")).unwrap_or_default()
        }
        None => raw.to_string(),
    };
    let text = strip_ansi_codes(&raw_text);

    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let mut windows: Vec<ObservedRateLimitWindow> = Vec::new();
    let mut idx = 0;
    while idx < lines.len() {
        let trimmed = lines[idx];
        if let Some((label, rest)) = split_usage_label_and_rest(trimmed) {
            if let Some((window_name, window_minutes)) = classify_usage_line(label) {
                if let Some(used_percent) = parse_used_percent(rest) {
                    push_parsed_usage_window(
                        &mut windows,
                        window_name,
                        window_minutes,
                        used_percent,
                        rest,
                        now_ms,
                        &plan_hint,
                    );
                    idx += 1;
                    continue;
                }
            }
        }

        // Fallback for multi-line wrapped TUI / terminal layout: label on one line,
        // `% used` and optional `resets ...` on the next 1-2 non-empty lines.
        let label_only = trimmed.trim_end_matches(':').trim();
        if let Some((window_name, window_minutes)) = classify_usage_line(label_only) {
            let mut lookahead: Vec<&str> = Vec::new();
            let mut j = idx + 1;
            while j < lines.len() && lookahead.len() < 2 {
                if !lines[j].is_empty() {
                    if classify_usage_line(lines[j].trim_end_matches(':').trim()).is_some()
                        || split_usage_label_and_rest(lines[j])
                            .and_then(|(l, _)| classify_usage_line(l))
                            .is_some()
                    {
                        break;
                    }
                    lookahead.push(lines[j]);
                }
                j += 1;
            }
            let combined = lookahead.join(" · ");
            if let Some(used_percent) = parse_used_percent(&combined) {
                push_parsed_usage_window(
                    &mut windows,
                    window_name,
                    window_minutes,
                    used_percent,
                    &combined,
                    now_ms,
                    &plan_hint,
                );
                idx = j;
                continue;
            }
        }

        idx += 1;
    }

    if windows.is_empty() {
        return Err(CollectorError::Compliance(
            "Claude CLI /usage 输出待适配（未识别到会话或周配额）".to_string(),
        ));
    }
    Ok(windows)
}

/// Run both official CLI probes and return a quota snapshot plus authoritative windows.
pub async fn collect_claude_cli_usage(
    now_ms: i64,
) -> CollectorResult<(ProviderBalanceSnapshot, Vec<ObservedRateLimitWindow>)> {
    let bin_path = resolve_claude_cli_binary().ok_or_else(|| {
        CollectorError::Compliance("请先安装官方 Claude Code CLI（claude）".to_string())
    })?;

    tokio::task::spawn_blocking(move || collect_claude_cli_usage_blocking(&bin_path, now_ms))
        .await
        .map_err(|e| CollectorError::Compliance(format!("执行 Claude CLI 后台任务异常: {e}")))?
}

fn probe_auth_status(bin_path: &Path, cwd: &Path) -> CollectorResult<ClaudeAuthStatus> {
    let auth_out = run_claude_cli_blocking(
        bin_path,
        &["auth", "status", "--json"],
        cwd,
        AUTH_STATUS_TIMEOUT,
    )?;
    parse_claude_auth_status(&auth_out.stdout).map_err(|err| {
        let snippet = stderr_snippet(&auth_out.stderr);
        if snippet.is_empty() {
            err
        } else {
            CollectorError::Compliance(format!(
                "claude auth status 退出失败 ({}): {snippet}",
                auth_out.status_desc
            ))
        }
    })
}

pub(crate) fn is_claude_auth_error(msg: &str) -> bool {
    if crate::providers::is_transient_network_error(msg) {
        return false;
    }
    let lower = msg.to_ascii_lowercase();
    lower.contains("not logged in")
        || lower.contains("not signed in")
        || lower.contains("unauthenticated")
        || lower.contains("unauthorized")
        || lower.contains("authentication")
        || lower.contains("invalid_grant")
        || lower.contains("invalid_token")
        || lower.contains("token expired")
        || lower.contains("token has been expired")
        || lower.contains("oauth error")
        || lower.contains("oauth failed")
        || lower.contains("oauth token")
        || lower.contains("please run /login")
        || lower.contains("re-authenticate")
        || lower.contains("reauthenticate")
        || lower.contains("login required")
        || lower.contains("sign in required")
        || msg.contains("待登录")
        || msg.contains("API 计费登录")
        || msg.contains("登录已失效")
        || msg.contains("重新登录")
}

fn collect_claude_cli_usage_blocking(
    bin_path: &Path,
    now_ms: i64,
) -> CollectorResult<(ProviderBalanceSnapshot, Vec<ObservedRateLimitWindow>)> {
    if let Some(reason) = paused_claude_auth_error() {
        return Err(CollectorError::Compliance(reason));
    }
    if let Some(remaining) = claude_backoff_remaining() {
        let minutes = remaining.as_secs().div_ceil(60).max(1);
        return Err(CollectorError::Compliance(format!(
            "Claude Code 配额同步退避中，约 {minutes} 分钟后自动重试，可点击同步立即重试"
        )));
    }

    let cwd = claude_probe_dir()?;

    // Asked every time: the user can switch accounts in a terminal between two readings, and quotas
    // filed under the previous account would be merged with the wrong devices.
    let auth = match probe_auth_status(bin_path, &cwd) {
        Ok(status) => status,
        Err(err) => {
            let msg = err.to_string();
            record_claude_probe_result(Some(&msg));
            return Err(err);
        }
    };
    if !auth.logged_in {
        let msg = "Claude Code 待登录，已暂停自动探测；请在「用量」完成登录后点击同步".to_string();
        pause_claude_probes(&msg);
        return Err(CollectorError::Compliance(msg));
    }
    if !auth.uses_subscription() {
        let msg =
            "Claude Code 当前为 API 计费登录，订阅配额需使用 Claude 账户登录（已暂停自动探测）"
                .to_string();
        pause_claude_probes(&msg);
        return Err(CollectorError::Compliance(msg));
    }
    let plan_hint = auth.plan_hint();

    let usage_out = match run_claude_cli_blocking(bin_path, USAGE_ARGS, &cwd, USAGE_TIMEOUT) {
        Ok(out) => out,
        Err(err) => {
            let msg = err.to_string();
            record_claude_probe_result(Some(&msg));
            return Err(err);
        }
    };
    let windows = match parse_claude_usage_output(&usage_out.stdout, now_ms, plan_hint) {
        Ok(mut windows) => {
            record_claude_probe_result(None);
            for window in &mut windows {
                window.account_key = auth.account_key.clone();
            }
            windows
        }
        Err(err) => {
            let err_to_return = if usage_out.success {
                err
            } else {
                let snippet = stderr_snippet(&usage_out.stderr);
                if snippet.is_empty() {
                    err
                } else {
                    CollectorError::Compliance(format!(
                        "Claude CLI /usage 退出失败 ({}): {snippet}",
                        usage_out.status_desc
                    ))
                }
            };
            let msg = err_to_return.to_string();
            if is_claude_auth_error(&msg) {
                // Login state may have changed; re-probe `auth status` on the next attempt.
                invalidate_claude_auth_cache();
                pause_claude_probes(&msg);
            } else {
                record_claude_probe_result(Some(&msg));
            }
            return Err(err_to_return);
        }
    };

    let snapshot = ProviderBalanceSnapshot {
        provider_id: provider_ids::CLAUDE_CODE.to_string(),
        currency: "QUOTA".to_string(),
        total_balance_micro: None,
        granted_balance_micro: None,
        topped_up_balance_micro: None,
        daily_quota_used_micro: None,
        daily_quota_limit_micro: None,
        fetched_at_ms: now_ms,
    };
    Ok((snapshot, windows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_ms(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        Local
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .earliest()
            .expect("valid local time")
            .timestamp_millis()
    }

    #[test]
    fn auth_status_extracts_plan_and_ignores_identity() {
        let raw = r#"{
          "loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty",
          "email": "someone@example.com", "orgId": "x", "subscriptionType": "pro", "planTier": "pro"
        }"#;
        let status = parse_claude_auth_status(raw).expect("parse");
        assert!(status.logged_in);
        assert!(status.uses_subscription());
        assert_eq!(status.plan_hint().as_deref(), Some("pro"));
        let key = status.account_key.clone().expect("account key");
        assert!(!format!("{status:?}").contains("someone"), "identity must not be kept");
        let same = parse_claude_auth_status(
            r#"{"loggedIn":true,"email":"Someone@Example.com","orgId":"X"}"#,
        )
        .expect("parse");
        assert_eq!(same.account_key.as_ref(), Some(&key));
        // A colleague in the same organization has a separate quota.
        let colleague =
            parse_claude_auth_status(r#"{"loggedIn":true,"email":"b@example.com","orgId":"x"}"#)
                .expect("parse");
        assert_ne!(colleague.account_key, Some(key));
        let no_org = parse_claude_auth_status(r#"{"loggedIn":true,"email":"b@example.com"}"#)
            .expect("parse");
        assert_eq!(no_org.account_key, None);

        let max = parse_claude_auth_status(
            r#"{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max","planTier":"max_20x"}"#,
        )
        .expect("parse");
        assert_eq!(max.plan_hint().as_deref(), Some("max max_20x"));

        let api = parse_claude_auth_status(r#"{"loggedIn":true,"authMethod":"console"}"#)
            .expect("parse");
        assert!(!api.uses_subscription());
    }

    #[test]
    fn usage_json_envelope_parses_session_and_weekly_windows() {
        let now = local_ms(2026, 11, 18, 5, 22);
        let raw = r#"{"is_error":false,"num_turns":0,"total_cost_usd":0,"local_command":"usage","result":"You are currently using your subscription to power your Claude Code usage\n\nCurrent session: 49% used · resets Nov 18, 6:20am (Asia/Shanghai)\nCurrent week (all models): 7% used · resets Nov 24, 2am (Asia/Shanghai)\nCurrent week (Sonnet only): 3% used · resets Nov 24, 2am (Asia/Shanghai)\n\nLast 24h · 293 requests · 3 sessions\n  65%  Start fresh when you switch tasks · run /clear"}"#;
        let windows =
            parse_claude_usage_output(raw, now, Some("pro".to_string())).expect("windows");
        assert_eq!(windows.len(), 3);

        let session = &windows[0];
        assert_eq!(session.window_name, "5h");
        assert_eq!(session.window_minutes, Some(300));
        assert!((session.used_percent - 49.0).abs() < f64::EPSILON);
        assert_eq!(session.resets_at_ms, Some(local_ms(2026, 11, 18, 6, 20)));
        assert_eq!(session.source.as_deref(), Some("official_cli"));
        assert_eq!(session.plan_hint.as_deref(), Some("pro"));

        let week = &windows[1];
        assert_eq!(week.window_name, "7d");
        assert_eq!(week.window_minutes, Some(10_080));
        assert!((week.used_percent - 7.0).abs() < f64::EPSILON);
        assert_eq!(week.resets_at_ms, Some(local_ms(2026, 11, 24, 2, 0)));

        assert_eq!(windows[2].window_name, "Sonnet · 7d 周限额");
    }

    #[test]
    fn usage_plain_text_handles_time_only_and_year_rollover() {
        let now = local_ms(2026, 12, 31, 22, 0);
        let raw = "Current session: 100% used · resets 1am (Asia/Shanghai)\nCurrent week (all models): 12.5% used · resets Jan 3, 9:30pm (Asia/Shanghai)";
        let windows = parse_claude_usage_output(raw, now, None).expect("windows");
        assert_eq!(windows[0].resets_at_ms, Some(local_ms(2027, 1, 1, 1, 0)));
        assert!((windows[0].used_percent - 100.0).abs() < f64::EPSILON);
        assert_eq!(windows[1].resets_at_ms, Some(local_ms(2027, 1, 3, 21, 30)));
        assert!((windows[1].used_percent - 12.5).abs() < f64::EPSILON);
    }

    #[test]
    fn usage_errors_are_reported_without_fabricating_windows() {
        let now = local_ms(2026, 11, 18, 5, 0);
        assert!(parse_claude_usage_output(r#"{"is_error":true,"result":"Not logged in"}"#, now, None).is_err());
        assert!(parse_claude_usage_output("Hello there", now, None).is_err());
    }

    #[test]
    fn utc_zone_is_respected() {
        let now = Utc
            .with_ymd_and_hms(2026, 11, 18, 0, 0, 0)
            .single()
            .expect("utc")
            .timestamp_millis();
        let reset = parse_reset_ms("Nov 18, 6:20am (UTC)", now).expect("reset");
        let expected = Utc
            .with_ymd_and_hms(2026, 11, 18, 6, 20, 0)
            .single()
            .expect("utc")
            .timestamp_millis();
        assert_eq!(reset, expected);
    }

    #[test]
    fn claude_auth_pause_stops_probes_until_cache_invalidated_and_backs_off_timeouts() {
        assert!(is_claude_auth_error("Not logged in"));
        assert!(is_claude_auth_error("Claude Code 当前为 API 计费登录"));
        assert!(!is_claude_auth_error("调用 Claude Code CLI 超时（>40s）"));
        assert!(!is_claude_auth_error("temporary parse glitch"));
        assert!(!is_claude_auth_error(
            r#"Get "https://api.anthropic.com/authentication": EOF"#
        ));

        invalidate_claude_auth_cache();
        assert!(paused_claude_auth_error().is_none());
        assert!(claude_backoff_remaining().is_none());

        // Timeout enters in-memory exponential backoff without permanent auth pause
        record_claude_probe_result(Some("调用 Claude Code CLI 超时（>40s）"));
        assert!(paused_claude_auth_error().is_none());
        assert!(claude_backoff_remaining().is_some());
        let backoff_err = collect_claude_cli_usage_blocking(Path::new("nonexistent-claude"), 0)
            .expect_err("backed-off probe must short-circuit without spawning");
        assert!(backoff_err.to_string().contains("退避中"));

        pause_claude_probes("Claude Code 待登录");
        assert_eq!(
            paused_claude_auth_error().as_deref(),
            Some("Claude Code 待登录")
        );

        let err = collect_claude_cli_usage_blocking(Path::new("nonexistent-claude"), 0)
            .expect_err("paused probe must short-circuit without spawning");
        assert!(err.to_string().contains("Claude Code 待登录"));

        invalidate_claude_auth_cache();
        assert!(paused_claude_auth_error().is_none());
        assert!(claude_backoff_remaining().is_none());
    }

    #[test]
    fn parses_idle_zero_session_relative_resets_ansi_and_multiline_usage() {
        let now = local_ms(2026, 12, 3, 2, 0);
        // 1. Live Claude CLI 2.1.x idle 0% session without reset time
        let idle_raw = r#"{"is_error":false,"num_turns":0,"result":"You are currently using your subscription to power your Claude Code usage\n\nCurrent session: 0% used\nCurrent week (all models): 14% used · resets Dec 8, 2am (Asia/Shanghai)"}"#;
        let idle_windows = parse_claude_usage_output(idle_raw, now, Some("pro".to_string()))
            .expect("idle windows");
        assert_eq!(idle_windows.len(), 2);
        assert_eq!(idle_windows[0].window_name, "5h");
        assert_eq!(idle_windows[0].used_percent, 0.0);
        assert_eq!(idle_windows[0].resets_at_ms, None);
        assert_eq!(idle_windows[1].window_name, "7d");
        assert_eq!(idle_windows[1].used_percent, 14.0);
        assert_eq!(idle_windows[1].resets_at_ms, Some(local_ms(2026, 12, 8, 2, 0)));

        // 2. Relative reset durations (`in 4h 30m`, `in 2d 5h`) + ANSI escape sequences
        let ansi_raw = "\x1b[1mCurrent session\x1b[0m: \x1b[32m25% used\x1b[0m · resets in 4h 30m\nCurrent week (all models): 10% used · resets in 2d 5h";
        let rel_windows = parse_claude_usage_output(ansi_raw, now, None).expect("relative windows");
        assert_eq!(rel_windows.len(), 2);
        assert_eq!(rel_windows[0].used_percent, 25.0);
        assert_eq!(
            rel_windows[0].resets_at_ms,
            Some(now + (4 * 3600 + 30 * 60) * 1000)
        );
        assert_eq!(rel_windows[1].used_percent, 10.0);
        assert_eq!(
            rel_windows[1].resets_at_ms,
            Some(now + (2 * 86_400 + 5 * 3600) * 1000)
        );

        // 3. Multi-line TUI-wrapped usage block
        let multiline_raw = "Current session\n12% used\nResets in 1 hour 15 minutes\n\nCurrent week (all models)\n40% left\nResets in 3 days";
        let ml_windows = parse_claude_usage_output(multiline_raw, now, None).expect("multiline");
        assert_eq!(ml_windows.len(), 2);
        assert_eq!(ml_windows[0].used_percent, 12.0);
        assert_eq!(
            ml_windows[0].resets_at_ms,
            Some(now + (3600 + 15 * 60) * 1000)
        );
        assert_eq!(ml_windows[1].used_percent, 60.0);
        assert_eq!(ml_windows[1].resets_at_ms, Some(now + 3 * 86_400 * 1000));
    }

    #[test]
    fn windows_claude_resolution_prefers_native_npm_binary_over_cmd_shim() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let app_data = temp.path().join("appdata");
        let npm_dir = app_data.join("npm");
        let native_exe = npm_native_claude_exe(&npm_dir);
        let cmd_shim = npm_dir.join("claude.cmd");
        let home_exe = home.join(".local").join("bin").join("claude.exe");

        std::fs::create_dir_all(&npm_dir).expect("mkdir npm");
        std::fs::write(&cmd_shim, "@echo off\r\n").expect("write shim");

        let pick = |path_dirs: &[PathBuf]| {
            resolve_windows_claude_candidates(Some(&home), path_dirs, Some(&app_data))
                .into_iter()
                .find(|p| p.is_file())
        };

        assert_eq!(pick(std::slice::from_ref(&npm_dir)).as_ref(), Some(&cmd_shim));

        std::fs::create_dir_all(native_exe.parent().expect("parent")).expect("mkdir native bin");
        std::fs::write(&native_exe, b"MZ").expect("write native exe");
        assert_eq!(pick(std::slice::from_ref(&npm_dir)).as_ref(), Some(&native_exe));
        assert_eq!(pick(&[]).as_ref(), Some(&native_exe));

        std::fs::create_dir_all(home_exe.parent().expect("parent")).expect("mkdir local bin");
        std::fs::write(&home_exe, b"MZ").expect("write home exe");
        assert_eq!(pick(std::slice::from_ref(&npm_dir)).as_ref(), Some(&home_exe));
    }

    #[test]
    fn claude_auth_error_detection_and_lody_fallback_resolution() {
        assert!(is_claude_auth_error("OAuth error: invalid_grant"));
        assert!(is_claude_auth_error("OAuth token has expired, please run /login"));
        assert!(is_claude_auth_error("Please re-authenticate your session"));
        assert!(is_claude_auth_error("Claude Code 登录已失效，请重新登录"));
        assert!(!is_claude_auth_error(
            "OAuth token refresh failed: connection reset by peer (ECONNRESET)"
        ));
        assert!(!is_claude_auth_error("HTTP 503 service unavailable"));

        let temp = tempfile::tempdir().expect("tempdir");
        let lody_bin_dir = temp
            .path()
            .join(".lody")
            .join("agent-binaries")
            .join("claude-code")
            .join("2.1.341")
            .join("win32-x64");
        std::fs::create_dir_all(&lody_bin_dir).expect("mkdir lody bin");
        let bin = lody_bin_dir.join("claude.exe");
        std::fs::write(&bin, b"MZ").expect("write lody claude");
        assert_eq!(
            crate::providers::resolve_lody_managed_binary(
                temp.path(),
                "claude-code",
                &["claude.exe"]
            )
            .as_ref(),
            Some(&bin)
        );
    }
}
