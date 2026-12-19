#[cfg(windows)]
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokvane_core::domain::provider_ids;

use crate::error::{CollectorError, CollectorResult};
use crate::providers::antigravity::{
    agy_probe_dir, parse_antigravity_cli_usage_output, resolve_agy_cli_binary,
    AGY_CLI_MISSING_MESSAGE,
};
use crate::providers::claude_cli::{claude_probe_dir, resolve_claude_cli_binary};
use crate::providers::codex::{codex_probe_dir, resolve_codex_cli_binary};
use crate::providers::now_ms;

const DEFAULT_AUTH_TIMEOUT_SECS: u64 = 60;
const BROWSER_CALLBACK_TIMEOUT_SECS: u64 = 300;
const AGY_STARTUP_WAIT_TIMEOUT: Duration = Duration::from_secs(12);
const BROWSER_STARTUP_WAIT_TIMEOUT: Duration = Duration::from_secs(4);
const SUBMIT_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Pseudo-terminal width: wide enough that CLIs never wrap OAuth URLs.
#[cfg(unix)]
const PTY_COLUMNS: u16 = 2048;
static LOGIN_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_session_id(provider_id: &str) -> String {
    let seq = LOGIN_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{provider_id}-login-{}-{seq}", now_ms())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliLoginSessionState {
    Idle,
    Starting,
    AwaitingCode,
    AwaitingBrowser,
    Submitting,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliLoginSessionStatus {
    pub provider_id: String,
    pub session_id: String,
    pub state: CliLoginSessionState,
    pub auth_url: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub message: Option<String>,
    pub error: Option<String>,
    #[serde(default)]
    pub supports_code_input: bool,
}

/// Strip ANSI/VT CSI and OSC escape sequences while turning cursor-positioning/erase CSI
/// commands into newlines so adjacent terminal lines stay separated.
pub fn strip_ansi_preserving_breaks(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    let mut final_byte = '\0';
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            final_byte = c;
                            break;
                        }
                    }
                    if matches!(final_byte, 'H' | 'f' | 'E' | 'F' | 'A' | 'B' | 'J')
                        && !out.ends_with('\n')
                    {
                        out.push('\n');
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek().copied() == Some('\\') {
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
        } else if ch == '\r' {
            if chars.peek().copied() != Some('\n') && !out.ends_with('\n') {
                out.push('\n');
            }
        } else if ch == '\n' || !ch.is_control() {
            out.push(ch);
        }
    }

    out
}

fn allowed_oauth_prefixes(provider_id: &str) -> &'static [&'static str] {
    match provider_id {
        provider_ids::ANTIGRAVITY => &["https://accounts.google.com/"],
        provider_ids::CLAUDE_CODE => &[
            "https://claude.ai/",
            "https://claude.com/",
            "https://platform.claude.com/",
            "https://console.anthropic.com/",
        ],
        provider_ids::CODEX => &["https://auth.openai.com/", "https://chatgpt.com/"],
        _ => &[],
    }
}

pub(crate) fn is_valid_oauth_url_for_provider(provider_id: &str, url: &str) -> bool {
    let prefixes = allowed_oauth_prefixes(provider_id);
    if prefixes.is_empty() {
        return false;
    }
    let has_allowed_prefix = prefixes
        .iter()
        .any(|prefix| url.starts_with(prefix) && url.len() > prefix.len());
    has_allowed_prefix
        && !url.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '"' | '\'' | '<' | '>' | '`' | '|' | ';')
        })
}

/// Extract and validate an official OAuth URL printed by the provider's CLI.
pub fn extract_provider_oauth_url(provider_id: &str, raw: &str) -> Option<String> {
    let prefixes = allowed_oauth_prefixes(provider_id);
    if prefixes.is_empty() {
        return None;
    }
    let cleaned = strip_ansi_preserving_breaks(raw);
    let idx = prefixes.iter().filter_map(|p| cleaned.find(p)).min()?;
    let rest = &cleaned[idx..];
    let candidate: String = rest
        .chars()
        .take_while(|c| {
            c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '<' | '>' | '`' | '|' | ';')
        })
        .collect();
    let trimmed = candidate
        .trim_end_matches(['.', ',', ';', ')', ']'])
        .to_string();
    is_valid_oauth_url_for_provider(provider_id, &trimmed).then_some(trimmed)
}

/// Extract `timeout Ns` from `agy` output (defaults to 60s, clamped to 15..=600s).
pub fn extract_agy_auth_timeout_secs(raw: &str) -> u64 {
    let cleaned = strip_ansi_preserving_breaks(raw);
    let lower = cleaned.to_ascii_lowercase();
    if let Some(pos) = lower.find("timeout ") {
        let rest = &lower[pos + "timeout ".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(secs) = digits.parse::<u64>() {
            return secs.clamp(15, 600);
        }
    }
    DEFAULT_AUTH_TIMEOUT_SECS
}

/// Detect whether `agy` has printed its authorization-code prompt.
pub fn agy_login_prompt_ready(raw: &str) -> bool {
    let lower = strip_ansi_preserving_breaks(raw).to_ascii_lowercase();
    lower.contains("paste the authorization code")
        || lower.contains("enter the authorization code")
        || lower.contains("waiting for authentication")
}

fn claude_code_prompt_ready(raw: &str) -> bool {
    let lower = strip_ansi_preserving_breaks(raw).to_ascii_lowercase();
    lower.contains("paste code here")
        || lower.contains("paste the code")
        || lower.contains("enter the code")
        || lower.contains("enter the authorization code")
        || lower.contains("paste the authorization code")
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = bytes[i + 1] as char;
            let h2 = bytes[i + 2] as char;
            if let (Some(d1), Some(d2)) = (h1.to_digit(16), h2.to_digit(16)) {
                out.push(((d1 << 4) | d2) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Normalize and validate an authorization code pasted by the user for a given CLI provider.
/// Accepts either the raw code (e.g. `4/0A...` or Claude's `code#state`) or a callback URL.
pub fn normalize_submitted_auth_code_for_provider(
    provider_id: &str,
    raw: &str,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入浏览器登录后获取的授权码".to_string());
    }
    if trimmed.chars().any(|c| c == '\r' || c == '\n' || c.is_control()) {
        return Err("授权码包含无效控制字符，请重新复制单行授权码".to_string());
    }

    let extracted = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let query = trimmed
            .split_once('?')
            .map(|(_, q)| q)
            .unwrap_or_default()
            .split('#')
            .next()
            .unwrap_or_default();
        let mut code_val: Option<String> = None;
        let mut state_val: Option<String> = None;
        for (k, v) in query.split('&').filter_map(|pair| pair.split_once('=')) {
            if k == "code" {
                code_val = Some(percent_decode(v));
            } else if k == "state" {
                state_val = Some(percent_decode(v));
            }
        }
        let clean_code = code_val.unwrap_or_default().trim().to_string();
        if clean_code.is_empty() {
            return Err("回调链接缺少 code 参数，请直接粘贴授权码".to_string());
        }
        if provider_id == provider_ids::CLAUDE_CODE {
            if let Some(clean_state) = state_val
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                format!("{clean_code}#{clean_state}")
            } else {
                clean_code
            }
        } else {
            clean_code
        }
    } else {
        trimmed.to_string()
    };

    if extracted.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("授权码不能包含空格或控制字符，请检查后重试".to_string());
    }

    Ok(extracted)
}

/// Extract a concise, user-readable failure line from captured CLI output.
pub fn extract_login_failure_detail(raw: &str) -> Option<String> {
    let cleaned = strip_ansi_preserving_breaks(raw);
    let lines: Vec<&str> = cleaned
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    for line in &lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("error:")
            || lower.contains("authentication failed")
            || lower.contains("token exchange failed")
            || lower.contains("oauth error")
            || lower.contains("login failed")
            || lower.contains("invalid_grant")
            || lower.contains("invalid code")
            || lower.contains("timed out")
        {
            return Some(line.chars().take(220).collect());
        }
    }

    lines
        .iter()
        .rev()
        .find(|l| !l.starts_with('{'))
        .map(|l| l.chars().take(220).collect())
}

fn should_fallback_from_agy_login(output: &str) -> bool {
    let lower = strip_ansi_preserving_breaks(output).to_ascii_lowercase();
    lower.contains("unknown subcommand")
        || lower.contains("unexpected argument \"login\"")
        || lower.contains("unknown flag")
}

fn should_fallback_from_claude_flags(output: &str) -> bool {
    let lower = strip_ansi_preserving_breaks(output).to_ascii_lowercase();
    lower.contains("unknown option")
        || lower.contains("unexpected argument")
        || lower.contains("unknown flag")
}

fn output_indicates_login_failure(output: &str) -> bool {
    let lower = strip_ansi_preserving_breaks(output).to_ascii_lowercase();
    lower.contains("authentication failed")
        || lower.contains("login failed")
        || lower.contains("oauth error")
        || lower.contains("\"status\":\"error\"")
}

fn output_indicates_login_success(provider_id: &str, output: &str) -> bool {
    let cleaned = strip_ansi_preserving_breaks(output);
    let lower = cleaned.to_ascii_lowercase();
    if output_indicates_login_failure(&cleaned) {
        return false;
    }
    if provider_id == provider_ids::ANTIGRAVITY
        && parse_antigravity_cli_usage_output(&cleaned, now_ms(), None).is_ok()
    {
        return true;
    }
    lower.contains("successfully logged in")
        || lower.contains("login succeeded")
        || lower.contains("login successful")
        || lower.contains("authentication successful")
        || lower.contains("authentication succeeded")
        || lower.contains("logged in as")
        || lower.contains("already signed in")
        || lower.contains("already logged in")
}

fn login_success_message(provider_id: &str) -> &'static str {
    match provider_id {
        provider_ids::ANTIGRAVITY => "Antigravity 登录成功",
        provider_ids::CLAUDE_CODE => "Claude Code 登录成功",
        provider_ids::CODEX => "Codex 登录成功",
        _ => "登录成功",
    }
}

/// Launch the validated OAuth URL for `provider_id` in the default browser without a shell.
pub fn open_validated_oauth_url_for_provider(provider_id: &str, url: &str) -> CollectorResult<()> {
    if !is_valid_oauth_url_for_provider(provider_id, url) {
        return Err(CollectorError::Compliance(
            "登录链接格式无效，已阻止打开浏览器".to_string(),
        ));
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let op_w: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
        let url_w: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
        // SAFETY: Both `op_w` and `url_w` are null-terminated UTF-16 strings; `ShellExecuteW`
        // opens the validated HTTPS URL directly with the system default browser without shell parsing.
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op_w.as_ptr(),
                url_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res as isize) <= 32 {
            return Err(CollectorError::Compliance(format!(
                "无法自动打开系统浏览器（错误码 {}）",
                res as isize
            )));
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        // `open` hands the URL to LaunchServices and exits right away, so waiting reaps it and
        // surfaces a missing default browser.
        let status = std::process::Command::new("/usr/bin/open")
            .arg(url)
            .status()
            .map_err(|e| CollectorError::Compliance(format!("打开系统浏览器失败: {e}")))?;
        if !status.success() {
            return Err(CollectorError::Compliance(format!(
                "无法自动打开系统浏览器（{status}）"
            )));
        }
        Ok(())
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|e| CollectorError::Compliance(format!("打开系统浏览器失败: {e}")))?;
        Ok(())
    }
}

#[cfg(any(windows, test))]
pub(crate) fn build_windows_conpty_command_line_str(
    bin_path: &Path,
    args: &[&str],
) -> CollectorResult<String> {
    let raw_path = bin_path.to_string_lossy();
    if raw_path.trim().is_empty() || raw_path.chars().any(|c| c.is_control()) {
        return Err(CollectorError::Compliance(
            "CLI 启动路径格式无效".to_string(),
        ));
    }

    let is_batch = bin_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));

    if is_batch
        && raw_path
            .chars()
            .any(|c| matches!(c, '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"' | ';' | '`'))
    {
        return Err(CollectorError::Compliance(
            "CLI 启动路径包含不允许的脚本字符".to_string(),
        ));
    }

    let mut cmd = if is_batch {
        format!("cmd.exe /d /c \"\"{}\"", raw_path)
    } else {
        format!("\"{}\"", raw_path)
    };
    for arg in args {
        cmd.push(' ');
        if arg.contains(' ') || arg.contains('"') {
            cmd.push('"');
            cmd.push_str(&arg.replace('"', "\\\""));
            cmd.push('"');
        } else {
            cmd.push_str(arg);
        }
    }
    if is_batch {
        cmd.push('"');
    }
    Ok(cmd)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, COORD, HPCON};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
        STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    use crate::cli_process::ChildProcessGuard;

    fn to_wide_null(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    fn build_unicode_env_block(
        env_overrides: &[(&str, &str)],
        remove_env_keys: &[&str],
    ) -> Vec<u16> {
        let mut map: BTreeMap<String, (OsString, OsString)> = BTreeMap::new();
        for (k, v) in std::env::vars_os() {
            let key_upper = k.to_string_lossy().to_ascii_uppercase();
            if remove_env_keys
                .iter()
                .any(|rm| rm.eq_ignore_ascii_case(&key_upper))
            {
                continue;
            }
            map.insert(key_upper, (k, v));
        }

        for &(k, v) in env_overrides {
            map.insert(
                k.to_ascii_uppercase(),
                (OsString::from(k), OsString::from(v)),
            );
        }

        if !map.contains_key("HTTP_PROXY")
            && !map.contains_key("HTTPS_PROXY")
            && !map.contains_key("ALL_PROXY")
        {
            if let Some(proxy) = crate::cli_process::resolve_os_system_proxy() {
                if let Some(http_url) = proxy.http_proxy {
                    map.insert(
                        "HTTP_PROXY".to_string(),
                        (OsString::from("HTTP_PROXY"), OsString::from(http_url)),
                    );
                }
                if let Some(https_url) = proxy.https_proxy {
                    map.insert(
                        "HTTPS_PROXY".to_string(),
                        (OsString::from("HTTPS_PROXY"), OsString::from(https_url)),
                    );
                }
                if !map.contains_key("NO_PROXY") {
                    map.insert(
                        "NO_PROXY".to_string(),
                        (OsString::from("NO_PROXY"), OsString::from(proxy.no_proxy)),
                    );
                }
            }
        }

        let mut block = Vec::with_capacity(4096);
        for (_, (k, v)) in map {
            block.extend(k.encode_wide());
            block.push(b'=' as u16);
            block.extend(v.encode_wide());
            block.push(0);
        }
        block.push(0);
        block
    }

    fn build_command_line(bin_path: &Path, args: &[&str]) -> CollectorResult<Vec<u16>> {
        let cmd = build_windows_conpty_command_line_str(bin_path, args)?;
        Ok(OsStr::new(&cmd).encode_wide().chain(Some(0)).collect())
    }

    pub struct ConPtySession {
        pub provider_id: String,
        pub session_id: String,
        pub supports_code_input: bool,
        pub auth_url: Option<String>,
        pub expires_at_ms: Option<i64>,
        h_pc: HPCON,
        h_process: HANDLE,
        h_thread: HANDLE,
        job_guard: ChildProcessGuard,
        in_write: Option<std::fs::File>,
        output_buf: Arc<Mutex<String>>,
        exited: Arc<AtomicBool>,
        reader_thread: Option<std::thread::JoinHandle<()>>,
        completed_cleanly: bool,
    }

    // SAFETY: Win32 HANDLEs / HPCON held by `ConPtySession` are owned exclusively and synchronized
    // behind `CliLoginSessionManager`'s `Mutex`.
    unsafe impl Send for ConPtySession {}

    impl ConPtySession {
        pub fn spawn(
            provider_id: &str,
            supports_code_input: bool,
            bin_path: &Path,
            cwd: &Path,
            args: &[&str],
            env_overrides: &[(&str, &str)],
            remove_env_keys: &[&str],
        ) -> CollectorResult<Self> {
            let mut cmd_w = build_command_line(bin_path, args)?;

            let mut in_read: HANDLE = null_mut();
            let mut in_write: HANDLE = null_mut();
            let mut out_read: HANDLE = null_mut();
            let mut out_write: HANDLE = null_mut();

            // SAFETY: Valid stack pointers for `CreatePipe`.
            if unsafe { CreatePipe(&mut in_read, &mut in_write, null(), 0) } == 0 {
                return Err(CollectorError::Compliance(
                    "创建 ConPTY 输入管道失败".to_string(),
                ));
            }
            // SAFETY: Valid stack pointers for `CreatePipe`.
            if unsafe { CreatePipe(&mut out_read, &mut out_write, null(), 0) } == 0 {
                // SAFETY: Close already opened input handles on failure.
                unsafe {
                    CloseHandle(in_read);
                    CloseHandle(in_write);
                }
                return Err(CollectorError::Compliance(
                    "创建 ConPTY 输出管道失败".to_string(),
                ));
            }

            let mut h_pc: HPCON = 0;
            // SAFETY: Valid COORD and pipe handles; closes `in_read` and `out_write` immediately after.
            let hr = unsafe {
                CreatePseudoConsole(COORD { X: 2048, Y: 40 }, in_read, out_write, 0, &mut h_pc)
            };
            unsafe {
                CloseHandle(in_read);
                CloseHandle(out_write);
            }
            if hr != 0 || h_pc == 0 {
                unsafe {
                    CloseHandle(in_write);
                    CloseHandle(out_read);
                }
                return Err(CollectorError::Compliance(format!(
                    "创建 Windows ConPTY 失败 (HRESULT {hr:#x})"
                )));
            }

            let mut attr_size: usize = 0;
            // SAFETY: Queries required buffer size for 1 thread attribute.
            unsafe {
                InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_size);
            }
            let mut attr_buf = vec![0u8; attr_size.max(64)];
            let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            // SAFETY: `attr_buf` is sized per `InitializeProcThreadAttributeList`.
            if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
                unsafe {
                    ClosePseudoConsole(h_pc);
                    CloseHandle(in_write);
                    CloseHandle(out_read);
                }
                return Err(CollectorError::Compliance(
                    "初始化 ConPTY 属性列表失败".to_string(),
                ));
            }

            // SAFETY: `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE` takes the `HPCON` value cast as pointer.
            if unsafe {
                UpdateProcThreadAttribute(
                    attr_list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    h_pc as *const core::ffi::c_void,
                    std::mem::size_of::<HPCON>(),
                    null_mut(),
                    null(),
                )
            } == 0
            {
                unsafe {
                    DeleteProcThreadAttributeList(attr_list);
                    ClosePseudoConsole(h_pc);
                    CloseHandle(in_write);
                    CloseHandle(out_read);
                }
                return Err(CollectorError::Compliance(
                    "绑定 ConPTY 属性失败".to_string(),
                ));
            }

            let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            // Setting STARTF_USESTDHANDLES with null std handles attaches ConPTY without parent pipes.
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.lpAttributeList = attr_list;

            let env_block = build_unicode_env_block(env_overrides, remove_env_keys);
            let cwd_w = to_wide_null(cwd.as_os_str());
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

            // SAFETY: All pointers (`cmd_w`, `env_block`, `cwd_w`, `si`, `pi`) stay valid across call.
            let created = unsafe {
                CreateProcessW(
                    null(),
                    cmd_w.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    env_block.as_ptr().cast(),
                    cwd_w.as_ptr(),
                    (&raw const si.StartupInfo),
                    &mut pi,
                )
            };

            unsafe {
                DeleteProcThreadAttributeList(attr_list);
            }

            if created == 0 || pi.hProcess.is_null() || pi.hProcess == INVALID_HANDLE_VALUE {
                let err = std::io::Error::last_os_error();
                unsafe {
                    ClosePseudoConsole(h_pc);
                    CloseHandle(in_write);
                    CloseHandle(out_read);
                }
                return Err(CollectorError::Compliance(format!(
                    "启动 {provider_id} 登录进程失败: {err}"
                )));
            }

            let job_guard = ChildProcessGuard::attach_raw_handle(pi.hProcess as RawHandle);

            // SAFETY: `in_write` and `out_read` are valid, exclusively owned pipe handles.
            let in_file = unsafe { std::fs::File::from_raw_handle(in_write as RawHandle) };
            let mut out_file = unsafe { std::fs::File::from_raw_handle(out_read as RawHandle) };

            let output_buf = Arc::new(Mutex::new(String::new()));
            let exited = Arc::new(AtomicBool::new(false));
            let buf_writer = Arc::clone(&output_buf);
            let exit_flag = Arc::clone(&exited);

            let reader_thread = std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                loop {
                    match out_file.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let piece = String::from_utf8_lossy(&chunk[..n]);
                            if let Ok(mut guard) = buf_writer.lock() {
                                guard.push_str(&piece);
                            }
                        }
                    }
                }
                exit_flag.store(true, Ordering::Release);
            });

            Ok(Self {
                provider_id: provider_id.to_string(),
                session_id: next_session_id(provider_id),
                supports_code_input,
                auth_url: None,
                expires_at_ms: None,
                h_pc,
                h_process: pi.hProcess,
                h_thread: pi.hThread,
                job_guard,
                in_write: Some(in_file),
                output_buf,
                exited,
                reader_thread: Some(reader_thread),
                completed_cleanly: false,
            })
        }

        pub fn output_snapshot(&self) -> String {
            self.output_buf
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }

        pub fn poll_exit_code(&self) -> Option<u32> {
            // SAFETY: `h_process` is valid for the lifetime of `ConPtySession`.
            let wait = unsafe { WaitForSingleObject(self.h_process, 0) };
            if wait == WAIT_OBJECT_0 {
                let mut code: u32 = 1;
                // SAFETY: `h_process` has exited; `code` is a valid stack pointer.
                if unsafe { GetExitCodeProcess(self.h_process, &mut code) } != 0 {
                    return Some(code);
                }
                return Some(1);
            }
            None
        }

        pub fn is_finished(&self) -> bool {
            self.poll_exit_code().is_some() || self.exited.load(Ordering::Acquire)
        }

        pub fn write_code_line(&mut self, code: &str) -> CollectorResult<()> {
            let Some(ref mut writer) = self.in_write else {
                return Err(CollectorError::Compliance(
                    "登录输入通道已关闭，请重新开始登录".to_string(),
                ));
            };
            writer
                .write_all(format!("{code}\r\n").as_bytes())
                .and_then(|()| writer.flush())
                .map_err(|e| CollectorError::Compliance(format!("发送授权码失败: {e}")))
        }

        pub fn mark_completed_cleanly(&mut self) {
            self.completed_cleanly = true;
            self.job_guard.disarm();
            self.close_pty_pipes();
        }

        fn close_pty_pipes(&mut self) {
            self.in_write.take();
            if self.h_pc != 0 {
                // SAFETY: `ClosePseudoConsole` drains/closes the ConPTY output pipe so reader thread exits.
                unsafe {
                    ClosePseudoConsole(self.h_pc);
                }
                self.h_pc = 0;
            }
        }

        pub fn terminate_and_close_pty(&mut self) {
            self.job_guard.terminate_tree();
            if !self.h_process.is_null() {
                // SAFETY: Terminating owned child process before closing ConPTY avoids hangs.
                unsafe {
                    TerminateProcess(self.h_process, 1);
                }
            }
            self.close_pty_pipes();
        }
    }

    impl Drop for ConPtySession {
        fn drop(&mut self) {
            if self.completed_cleanly {
                self.close_pty_pipes();
            } else {
                self.terminate_and_close_pty();
            }
            if let Some(handle) = self.reader_thread.take() {
                let _ = handle.join();
            }
            if !self.h_thread.is_null() {
                // SAFETY: `h_thread` is owned solely by this struct.
                unsafe {
                    CloseHandle(self.h_thread);
                }
                self.h_thread = null_mut();
            }
            if !self.h_process.is_null() {
                // SAFETY: `h_process` is owned solely by this struct.
                unsafe {
                    CloseHandle(self.h_process);
                }
                self.h_process = null_mut();
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;

    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Child, Command, Stdio};

    use crate::cli_process::{
        has_explicit_proxy_env_in, resolve_os_system_proxy, ChildProcessGuard,
    };

    /// Unix counterpart of the Windows ConPTY session: the official CLI runs as the leader of its
    /// own session with a pseudo-terminal as controlling terminal.
    pub struct ConPtySession {
        pub provider_id: String,
        pub session_id: String,
        pub supports_code_input: bool,
        pub auth_url: Option<String>,
        pub expires_at_ms: Option<i64>,
        child: Mutex<Child>,
        job_guard: ChildProcessGuard,
        master: Option<File>,
        output_buf: Arc<Mutex<String>>,
        exited: Arc<AtomicBool>,
        stop_reader: Arc<AtomicBool>,
        reader_thread: Option<std::thread::JoinHandle<()>>,
        completed_cleanly: bool,
    }

    fn pty_error(step: &str) -> CollectorError {
        CollectorError::Compliance(format!(
            "创建登录终端失败（{step}）: {}",
            std::io::Error::last_os_error()
        ))
    }

    /// Open a PTY pair wide enough that CLIs never wrap OAuth URLs.
    fn open_pty() -> CollectorResult<(OwnedFd, OwnedFd)> {
        let (mut master, mut slave) = (-1, -1);
        let mut size = libc::winsize {
            ws_row: 40,
            ws_col: PTY_COLUMNS,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: All out-pointers are valid stack locations; name and termios may be null.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if rc != 0 {
            return Err(pty_error("openpty"));
        }
        // SAFETY: `openpty` succeeded, so both descriptors are open and exclusively owned here.
        let (master, slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        for fd in [&master, &slave] {
            // SAFETY: `fd` is open; FD_CLOEXEC keeps it out of unrelated child processes.
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
                return Err(pty_error("fcntl"));
            }
        }
        Ok((master, slave))
    }

    /// Copy PTY output into `buf` until the terminal closes or `stop` is set. Polling with a
    /// timeout keeps shutdown bounded even if a detached helper still holds the terminal open.
    fn read_pty(mut master: File, buf: &Mutex<String>, stop: &AtomicBool) {
        let mut pending: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        while !stop.load(Ordering::Acquire) {
            let mut pfd = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` is one valid `pollfd` and `master` stays open for the call.
            let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
            if ready == 0 {
                continue;
            }
            let read = if ready < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                master.read(&mut chunk)
            };
            match read {
                Ok(0) => break,
                Ok(n) => pending.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                // Linux reports EIO once the last slave descriptor closes.
                Err(_) => break,
            }
            // Keep a multi-byte character split across reads until its remaining bytes arrive.
            let keep = match std::str::from_utf8(&pending) {
                Err(e) if e.error_len().is_none() => pending.len() - e.valid_up_to(),
                _ => 0,
            };
            let complete: Vec<u8> = pending.drain(..pending.len() - keep).collect();
            if let Ok(mut guard) = buf.lock() {
                guard.push_str(&String::from_utf8_lossy(&complete));
            }
        }
    }

    impl ConPtySession {
        pub fn spawn(
            provider_id: &str,
            supports_code_input: bool,
            bin_path: &Path,
            cwd: &Path,
            args: &[&str],
            env_overrides: &[(&str, &str)],
            remove_env_keys: &[&str],
        ) -> CollectorResult<Self> {
            let (master, slave) = open_pty()?;
            let dup_fd = |fd: &OwnedFd| {
                fd.try_clone()
                    .map_err(|e| CollectorError::Compliance(format!("创建登录终端失败: {e}")))
            };

            let mut cmd = Command::new(bin_path);
            cmd.args(args)
                .current_dir(cwd)
                .stdin(Stdio::from(dup_fd(&slave)?))
                .stdout(Stdio::from(dup_fd(&slave)?))
                .stderr(Stdio::from(slave))
                // GUI launches have no TERM; CLIs expect one when attached to a terminal.
                .env("TERM", "xterm-256color");
            for key in remove_env_keys {
                cmd.env_remove(key);
            }
            for (key, value) in env_overrides {
                cmd.env(key, value);
            }
            if !has_explicit_proxy_env_in(std::env::vars_os()) {
                if let Some(proxy) = resolve_os_system_proxy() {
                    if let Some(http_url) = proxy.http_proxy {
                        cmd.env("HTTP_PROXY", http_url);
                    }
                    if let Some(https_url) = proxy.https_proxy {
                        cmd.env("HTTPS_PROXY", https_url);
                    }
                    if std::env::var_os("NO_PROXY").is_none()
                        && std::env::var_os("no_proxy").is_none()
                    {
                        cmd.env("NO_PROXY", proxy.no_proxy);
                    }
                }
            }
            // SAFETY: Only async-signal-safe calls run between fork and exec. `setsid` makes the
            // child a session and process-group leader; stdin is already the PTY slave.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1
                        || libc::ioctl(0, libc::TIOCSCTTY as libc::c_ulong, 0) == -1
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }

            let child = cmd.spawn().map_err(|e| {
                CollectorError::Compliance(format!("启动 {provider_id} 登录进程失败: {e}"))
            })?;
            let job_guard = ChildProcessGuard::attach(&child);
            // `cmd` still owns the parent's slave descriptors; close them so EOF is observable.
            drop(cmd);

            let output_buf = Arc::new(Mutex::new(String::new()));
            let exited = Arc::new(AtomicBool::new(false));
            let stop_reader = Arc::new(AtomicBool::new(false));
            let mut session = Self {
                provider_id: provider_id.to_string(),
                session_id: next_session_id(provider_id),
                supports_code_input,
                auth_url: None,
                expires_at_ms: None,
                child: Mutex::new(child),
                job_guard,
                master: None,
                output_buf: Arc::clone(&output_buf),
                exited: Arc::clone(&exited),
                stop_reader: Arc::clone(&stop_reader),
                reader_thread: None,
                completed_cleanly: false,
            };
            let reader = File::from(dup_fd(&master)?);
            session.master = Some(File::from(master));
            session.reader_thread = Some(std::thread::spawn(move || {
                read_pty(reader, &output_buf, &stop_reader);
                exited.store(true, Ordering::Release);
            }));
            Ok(session)
        }

        pub fn output_snapshot(&self) -> String {
            self.output_buf
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }

        pub fn poll_exit_code(&self) -> Option<u32> {
            let Ok(mut child) = self.child.lock() else {
                return Some(1);
            };
            match child.try_wait() {
                Ok(None) => None,
                Ok(Some(status)) => Some(
                    status
                        .code()
                        .or_else(|| status.signal().map(|sig| 128 + sig))
                        .unwrap_or(1) as u32,
                ),
                Err(_) => Some(1),
            }
        }

        pub fn is_finished(&self) -> bool {
            self.poll_exit_code().is_some() || self.exited.load(Ordering::Acquire)
        }

        pub fn write_code_line(&mut self, code: &str) -> CollectorResult<()> {
            let Some(ref mut writer) = self.master else {
                return Err(CollectorError::Compliance(
                    "登录输入通道已关闭，请重新开始登录".to_string(),
                ));
            };
            // CR is what the Enter key sends: line mode maps it to NL, raw-mode prompts expect it.
            writer
                .write_all(format!("{code}\r").as_bytes())
                .and_then(|()| writer.flush())
                .map_err(|e| CollectorError::Compliance(format!("发送授权码失败: {e}")))
        }

        /// The CLI finished successfully: leave helpers it launched (the browser) running.
        pub fn mark_completed_cleanly(&mut self) {
            self.completed_cleanly = true;
            self.job_guard.disarm();
            self.close_pty();
        }

        fn close_pty(&mut self) {
            self.stop_reader.store(true, Ordering::Release);
            self.master.take();
        }

        pub fn terminate_and_close_pty(&mut self) {
            self.job_guard.terminate_tree();
            if let Ok(mut child) = self.child.lock() {
                let _ = child.kill();
                let _ = child.wait();
            }
            self.job_guard.disarm();
            self.close_pty();
        }
    }

    impl Drop for ConPtySession {
        fn drop(&mut self) {
            if self.completed_cleanly {
                self.close_pty();
            } else {
                self.terminate_and_close_pty();
            }
            if let Some(handle) = self.reader_thread.take() {
                let _ = handle.join();
            }
        }
    }
}

use platform::ConPtySession;

#[derive(Default)]
struct ManagerState {
    generation: u64,
    in_flight_provider: Option<String>,
    active: Option<ConPtySession>,
}

#[derive(Default)]
pub struct CliLoginSessionManager {
    state: Mutex<ManagerState>,
}

impl CliLoginSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn begin_attempt(&self, provider_id: &str) -> u64 {
        let (attempt_gen, stale) = match self.state.lock() {
            Ok(mut guard) => {
                guard.generation = guard.generation.saturating_add(1);
                guard.in_flight_provider = Some(provider_id.to_string());
                (guard.generation, guard.active.take())
            }
            Err(_) => (0, None),
        };
        drop(stale);
        attempt_gen
    }

    fn is_attempt_current(&self, attempt_gen: u64) -> bool {
        self.state
            .lock()
            .map(|g| g.generation == attempt_gen)
            .unwrap_or(false)
    }

    fn clear_in_flight_if_current(&self, attempt_gen: u64) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.generation == attempt_gen {
                guard.in_flight_provider = None;
            }
        }
    }

    fn register_active_session(&self, attempt_gen: u64, session: ConPtySession) -> bool {
        let mut stale_or_rejected = Some(session);
        let accepted = if let Ok(mut guard) = self.state.lock() {
            if guard.generation == attempt_gen {
                guard.in_flight_provider = None;
                guard.active = stale_or_rejected.take();
                true
            } else {
                false
            }
        } else {
            false
        };
        drop(stale_or_rejected);
        accepted
    }

    /// Terminate any active or starting login session immediately (filtered by `provider_id` when given).
    pub fn cancel(&self, provider_id: Option<&str>) {
        let target = provider_id.map(|p| p.trim().to_ascii_lowercase());
        let stale = self.state.lock().ok().and_then(|mut g| {
            let active_matches = match (g.active.as_ref(), target.as_deref()) {
                (Some(sess), Some(pid)) => sess.provider_id.eq_ignore_ascii_case(pid),
                (Some(_), None) => true,
                (None, _) => false,
            };
            let in_flight_matches = match (g.in_flight_provider.as_deref(), target.as_deref()) {
                (Some(cur), Some(pid)) => cur.eq_ignore_ascii_case(pid),
                (_, None) => true,
                (None, Some(_)) => false,
            };
            if in_flight_matches {
                g.generation = g.generation.saturating_add(1);
                g.in_flight_provider = None;
            }
            if active_matches {
                g.active.take()
            } else {
                None
            }
        });
        drop(stale);
    }

    /// Start a ConPTY CLI login session for `antigravity`, `claude_code`, or `codex`.
    pub fn start_session(&self, provider_id: &str) -> CollectorResult<CliLoginSessionStatus> {
        let pid = provider_id.trim().to_ascii_lowercase();
        let attempt_gen = self.begin_attempt(&pid);

        let res = match pid.as_str() {
            provider_ids::ANTIGRAVITY => self.start_antigravity_session(attempt_gen),
            provider_ids::CLAUDE_CODE => self.start_claude_session(attempt_gen),
            provider_ids::CODEX => self.start_codex_session(attempt_gen),
            _ => Err(CollectorError::Compliance(
                "该提供商请使用 API 密钥方式更新授权".to_string(),
            )),
        };
        if res.is_err() {
            self.clear_in_flight_if_current(attempt_gen);
        }
        res
    }

    fn cancelled_status(provider_id: &str) -> CliLoginSessionStatus {
        CliLoginSessionStatus {
            provider_id: provider_id.to_string(),
            session_id: String::new(),
            state: CliLoginSessionState::Failed,
            auth_url: None,
            expires_at_ms: None,
            message: None,
            error: Some("登录已取消".to_string()),
            supports_code_input: matches!(
                provider_id,
                provider_ids::ANTIGRAVITY | provider_ids::CLAUDE_CODE
            ),
        }
    }

    fn start_antigravity_session(
        &self,
        attempt_gen: u64,
    ) -> CollectorResult<CliLoginSessionStatus> {
        let bin_path = resolve_agy_cli_binary().ok_or_else(|| {
            CollectorError::Compliance(
                AGY_CLI_MISSING_MESSAGE.to_string(),
            )
        })?;
        let cwd = agy_probe_dir()?;

        match self.start_antigravity_attempt(attempt_gen, &bin_path, &cwd, &["login", "--no-browser"])? {
            PromptStartOutcome::Ready(status) => Ok(status),
            PromptStartOutcome::Cancelled => Ok(Self::cancelled_status(provider_ids::ANTIGRAVITY)),
            PromptStartOutcome::UnsupportedSubcommand => {
                match self.start_antigravity_attempt(
                    attempt_gen,
                    &bin_path,
                    &cwd,
                    &["-p", "/usage", "--output-format", "json"],
                )? {
                    PromptStartOutcome::Ready(status) => Ok(status),
                    PromptStartOutcome::Cancelled => {
                        Ok(Self::cancelled_status(provider_ids::ANTIGRAVITY))
                    }
                    PromptStartOutcome::UnsupportedSubcommand => {
                        self.clear_in_flight_if_current(attempt_gen);
                        Ok(CliLoginSessionStatus {
                            provider_id: provider_ids::ANTIGRAVITY.to_string(),
                            session_id: String::new(),
                            state: CliLoginSessionState::Failed,
                            auth_url: None,
                            expires_at_ms: None,
                            message: None,
                            error: Some("当前 agy CLI 版本暂无法启动交互式授权流程".to_string()),
                            supports_code_input: true,
                        })
                    }
                }
            }
        }
    }

    fn start_antigravity_attempt(
        &self,
        attempt_gen: u64,
        bin_path: &Path,
        cwd: &Path,
        args: &[&str],
    ) -> CollectorResult<PromptStartOutcome> {
        if !self.is_attempt_current(attempt_gen) {
            return Ok(PromptStartOutcome::Cancelled);
        }
        let env_overrides = [
            ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
            ("SSH_CONNECTION", "127.0.0.1 1 127.0.0.1 22"),
            ("SSH_CLIENT", "127.0.0.1 1 22"),
            ("SSH_TTY", "/dev/null"),
            ("NO_BROWSER", "true"),
            ("TERM", "dumb"),
        ];
        let mut session = ConPtySession::spawn(
            provider_ids::ANTIGRAVITY,
            true,
            bin_path,
            cwd,
            args,
            &env_overrides,
            &["BROWSER", "CI"],
        )?;
        let deadline = Instant::now() + AGY_STARTUP_WAIT_TIMEOUT;
        let mut first_url_seen_at: Option<Instant> = None;

        loop {
            if !self.is_attempt_current(attempt_gen) {
                drop(session);
                return Ok(PromptStartOutcome::Cancelled);
            }
            let output = session.output_snapshot();
            if let Some(url) = extract_provider_oauth_url(provider_ids::ANTIGRAVITY, &output) {
                if session.auth_url.as_deref() != Some(url.as_str()) {
                    session.auth_url = Some(url.clone());
                    first_url_seen_at = Some(Instant::now());
                }
                let first_seen = *first_url_seen_at.get_or_insert_with(Instant::now);
                if agy_login_prompt_ready(&output)
                    || first_seen.elapsed() >= Duration::from_millis(1200)
                {
                    let timeout_secs = extract_agy_auth_timeout_secs(&output);
                    let expires_at_ms = now_ms() + (timeout_secs as i64) * 1000;
                    let final_url = session.auth_url.clone().unwrap_or(url);
                    let session_id = session.session_id.clone();
                    session.expires_at_ms = Some(expires_at_ms);

                    if !self.register_active_session(attempt_gen, session) {
                        return Ok(PromptStartOutcome::Cancelled);
                    }

                    let browser_msg = match open_validated_oauth_url_for_provider(
                        provider_ids::ANTIGRAVITY,
                        &final_url,
                    ) {
                        Ok(()) => "已在浏览器打开 Google 登录页，完成授权后请粘贴授权码",
                        Err(_) => {
                            "请复制下方登录链接并在浏览器打开，完成授权后粘贴授权码"
                        }
                    };

                    return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                        provider_id: provider_ids::ANTIGRAVITY.to_string(),
                        session_id,
                        state: CliLoginSessionState::AwaitingCode,
                        auth_url: Some(final_url),
                        expires_at_ms: Some(expires_at_ms),
                        message: Some(browser_msg.to_string()),
                        error: None,
                        supports_code_input: true,
                    }));
                }
            }

            if let Some(code) = session.poll_exit_code() {
                std::thread::sleep(Duration::from_millis(80));
                let final_output = session.output_snapshot();
                let sid = session.session_id.clone();
                if code == 0 {
                    session.mark_completed_cleanly();
                }
                drop(session);

                if !self.is_attempt_current(attempt_gen) {
                    return Ok(PromptStartOutcome::Cancelled);
                }

                if should_fallback_from_agy_login(&final_output) {
                    return Ok(PromptStartOutcome::UnsupportedSubcommand);
                }

                self.clear_in_flight_if_current(attempt_gen);
                if code == 0
                    || output_indicates_login_success(provider_ids::ANTIGRAVITY, &final_output)
                {
                    return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                        provider_id: provider_ids::ANTIGRAVITY.to_string(),
                        session_id: sid,
                        state: CliLoginSessionState::Succeeded,
                        auth_url: None,
                        expires_at_ms: None,
                        message: Some("Antigravity CLI 已处于登录状态".to_string()),
                        error: None,
                        supports_code_input: true,
                    }));
                }

                let detail = extract_login_failure_detail(&final_output)
                    .unwrap_or_else(|| format!("agy 登录进程退出失败 (exit code {code})"));
                return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                    provider_id: provider_ids::ANTIGRAVITY.to_string(),
                    session_id: sid,
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some(detail),
                    supports_code_input: true,
                }));
            }

            if Instant::now() >= deadline {
                let final_output = session.output_snapshot();
                let sid = session.session_id.clone();
                drop(session);
                if !self.is_attempt_current(attempt_gen) {
                    return Ok(PromptStartOutcome::Cancelled);
                }
                self.clear_in_flight_if_current(attempt_gen);
                let detail = extract_login_failure_detail(&final_output)
                    .unwrap_or_else(|| "等待 agy 输出登录链接超时，请重试".to_string());
                return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                    provider_id: provider_ids::ANTIGRAVITY.to_string(),
                    session_id: sid,
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some(detail),
                    supports_code_input: true,
                }));
            }

            std::thread::sleep(Duration::from_millis(40));
        }
    }

    fn start_claude_session(&self, attempt_gen: u64) -> CollectorResult<CliLoginSessionStatus> {
        let bin_path = resolve_claude_cli_binary().ok_or_else(|| {
            CollectorError::Compliance("请先安装官方 Claude Code CLI（claude）".to_string())
        })?;
        let cwd = claude_probe_dir()?;
        let env_overrides = [
            ("DISABLE_AUTOUPDATER", "1"),
            ("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1"),
        ];
        let remove_env = ["CI", "NO_BROWSER", "SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"];

        match self.start_browser_callback_attempt(
            attempt_gen,
            provider_ids::CLAUDE_CODE,
            true,
            &bin_path,
            &cwd,
            &["auth", "login", "--claudeai"],
            &env_overrides,
            &remove_env,
            "已在浏览器打开 Claude 登录页，完成授权后将自动恢复同步",
            true,
        )? {
            PromptStartOutcome::Ready(status) => Ok(status),
            PromptStartOutcome::Cancelled => Ok(Self::cancelled_status(provider_ids::CLAUDE_CODE)),
            PromptStartOutcome::UnsupportedSubcommand => {
                match self.start_browser_callback_attempt(
                    attempt_gen,
                    provider_ids::CLAUDE_CODE,
                    true,
                    &bin_path,
                    &cwd,
                    &["auth", "login"],
                    &env_overrides,
                    &remove_env,
                    "已在浏览器打开 Claude 登录页，完成授权后将自动恢复同步",
                    false,
                )? {
                    PromptStartOutcome::Ready(status) => Ok(status),
                    PromptStartOutcome::Cancelled => {
                        Ok(Self::cancelled_status(provider_ids::CLAUDE_CODE))
                    }
                    PromptStartOutcome::UnsupportedSubcommand => {
                        self.clear_in_flight_if_current(attempt_gen);
                        Ok(CliLoginSessionStatus {
                            provider_id: provider_ids::CLAUDE_CODE.to_string(),
                            session_id: String::new(),
                            state: CliLoginSessionState::Failed,
                            auth_url: None,
                            expires_at_ms: None,
                            message: None,
                            error: Some("当前 Claude CLI 版本暂无法启动交互式授权流程".to_string()),
                            supports_code_input: true,
                        })
                    }
                }
            }
        }
    }

    fn start_codex_session(&self, attempt_gen: u64) -> CollectorResult<CliLoginSessionStatus> {
        let bin_path = resolve_codex_cli_binary()
            .ok_or_else(|| CollectorError::Compliance("请先安装官方 Codex CLI（codex）".to_string()))?;
        let cwd = codex_probe_dir()?;
        let remove_env = ["CI", "NO_BROWSER", "SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"];

        match self.start_browser_callback_attempt(
            attempt_gen,
            provider_ids::CODEX,
            false,
            &bin_path,
            &cwd,
            &["login"],
            &[],
            &remove_env,
            "已在浏览器打开 OpenAI 登录页，完成授权后将自动恢复同步",
            false,
        )? {
            PromptStartOutcome::Ready(status) => Ok(status),
            PromptStartOutcome::Cancelled => Ok(Self::cancelled_status(provider_ids::CODEX)),
            PromptStartOutcome::UnsupportedSubcommand => {
                self.clear_in_flight_if_current(attempt_gen);
                Ok(CliLoginSessionStatus {
                    provider_id: provider_ids::CODEX.to_string(),
                    session_id: String::new(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("当前 Codex CLI 版本暂无法启动交互式授权流程".to_string()),
                    supports_code_input: false,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_browser_callback_attempt(
        &self,
        attempt_gen: u64,
        provider_id: &str,
        supports_code_input: bool,
        bin_path: &Path,
        cwd: &Path,
        args: &[&str],
        env_overrides: &[(&str, &str)],
        remove_env_keys: &[&str],
        default_message: &str,
        allow_flag_fallback: bool,
    ) -> CollectorResult<PromptStartOutcome> {
        if !self.is_attempt_current(attempt_gen) {
            return Ok(PromptStartOutcome::Cancelled);
        }
        let mut session = ConPtySession::spawn(
            provider_id,
            supports_code_input,
            bin_path,
            cwd,
            args,
            env_overrides,
            remove_env_keys,
        )?;
        let deadline = Instant::now() + BROWSER_STARTUP_WAIT_TIMEOUT;
        let mut first_url_seen_at: Option<Instant> = None;

        loop {
            if !self.is_attempt_current(attempt_gen) {
                drop(session);
                return Ok(PromptStartOutcome::Cancelled);
            }
            if let Some(code) = session.poll_exit_code() {
                std::thread::sleep(Duration::from_millis(80));
                let final_output = session.output_snapshot();
                let sid = session.session_id.clone();
                let captured_url = extract_provider_oauth_url(provider_id, &final_output)
                    .or_else(|| session.auth_url.clone());
                if code == 0 {
                    session.mark_completed_cleanly();
                }
                drop(session);

                if !self.is_attempt_current(attempt_gen) {
                    return Ok(PromptStartOutcome::Cancelled);
                }

                if allow_flag_fallback && should_fallback_from_claude_flags(&final_output) {
                    return Ok(PromptStartOutcome::UnsupportedSubcommand);
                }

                self.clear_in_flight_if_current(attempt_gen);
                if code == 0 && !output_indicates_login_failure(&final_output) {
                    return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                        provider_id: provider_id.to_string(),
                        session_id: sid,
                        state: CliLoginSessionState::Succeeded,
                        auth_url: captured_url,
                        expires_at_ms: None,
                        message: Some(login_success_message(provider_id).to_string()),
                        error: None,
                        supports_code_input,
                    }));
                }

                let detail = extract_login_failure_detail(&final_output)
                    .unwrap_or_else(|| format!("{provider_id} 登录进程退出失败 (exit code {code})"));
                return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                    provider_id: provider_id.to_string(),
                    session_id: sid,
                    state: CliLoginSessionState::Failed,
                    auth_url: captured_url,
                    expires_at_ms: None,
                    message: None,
                    error: Some(detail),
                    supports_code_input,
                }));
            }

            let output = session.output_snapshot();
            if let Some(url) = extract_provider_oauth_url(provider_id, &output) {
                if session.auth_url.as_deref() != Some(url.as_str()) {
                    session.auth_url = Some(url);
                    first_url_seen_at = Some(Instant::now());
                }
            }

            let url_ready = first_url_seen_at
                .is_some_and(|seen| seen.elapsed() >= Duration::from_millis(450));
            if url_ready || Instant::now() >= deadline {
                let expires_at_ms = now_ms() + (BROWSER_CALLBACK_TIMEOUT_SECS as i64) * 1000;
                session.expires_at_ms = Some(expires_at_ms);
                let state = if supports_code_input
                    && provider_id == provider_ids::CLAUDE_CODE
                    && claude_code_prompt_ready(&output)
                {
                    CliLoginSessionState::AwaitingCode
                } else {
                    CliLoginSessionState::AwaitingBrowser
                };
                let auth_url = session.auth_url.clone();
                let session_id = session.session_id.clone();

                if !self.register_active_session(attempt_gen, session) {
                    return Ok(PromptStartOutcome::Cancelled);
                }

                return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                    provider_id: provider_id.to_string(),
                    session_id,
                    state,
                    auth_url,
                    expires_at_ms: Some(expires_at_ms),
                    message: Some(default_message.to_string()),
                    error: None,
                    supports_code_input,
                }));
            }

            std::thread::sleep(Duration::from_millis(40));
        }
    }

    /// Poll an active CLI login session for completion, newly printed OAuth URLs, or expiration.
    pub fn poll_session(
        &self,
        provider_id: &str,
        session_id: &str,
    ) -> CollectorResult<CliLoginSessionStatus> {
        let pid = provider_id.trim().to_ascii_lowercase();
        enum PollAction {
            Return(CliLoginSessionStatus),
            Completed(ConPtySession, u32),
            Expired(ConPtySession),
        }

        let action = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| CollectorError::Compliance("登录会话锁异常".to_string()))?;
            let Some(current) = guard.active.as_mut() else {
                return Ok(CliLoginSessionStatus {
                    provider_id: pid,
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("登录会话已过期或已关闭，请重新发起登录".to_string()),
                    supports_code_input: false,
                });
            };
            if current.provider_id != pid || current.session_id != session_id {
                return Ok(CliLoginSessionStatus {
                    provider_id: pid,
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("登录会话已更新，请使用最新窗口重新登录".to_string()),
                    supports_code_input: false,
                });
            }

            if let Some(code) = current.poll_exit_code() {
                let sess = guard.active.take().ok_or_else(|| {
                    CollectorError::Compliance("登录会话不可用".to_string())
                })?;
                PollAction::Completed(sess, code)
            } else if current
                .expires_at_ms
                .is_some_and(|exp| now_ms() >= exp)
            {
                let sess = guard.active.take().ok_or_else(|| {
                    CollectorError::Compliance("登录会话不可用".to_string())
                })?;
                PollAction::Expired(sess)
            } else {
                let output = current.output_snapshot();
                if let Some(url) = extract_provider_oauth_url(&pid, &output) {
                    if current
                        .auth_url
                        .as_deref()
                        .is_none_or(|old| url.len() > old.len())
                    {
                        current.auth_url = Some(url);
                    }
                }
                let state = if pid == provider_ids::ANTIGRAVITY
                    || (current.supports_code_input
                        && pid == provider_ids::CLAUDE_CODE
                        && claude_code_prompt_ready(&output))
                {
                    CliLoginSessionState::AwaitingCode
                } else {
                    CliLoginSessionState::AwaitingBrowser
                };
                let status_message = match pid.as_str() {
                    provider_ids::ANTIGRAVITY => {
                        "已在浏览器打开 Google 登录页，完成授权后请粘贴授权码"
                    }
                    provider_ids::CLAUDE_CODE => {
                        if state == CliLoginSessionState::AwaitingCode {
                            "请粘贴浏览器获取的 Claude 授权码"
                        } else {
                            "已在浏览器打开 Claude 登录页，完成授权后将自动恢复同步"
                        }
                    }
                    provider_ids::CODEX => {
                        "已在浏览器打开 OpenAI 登录页，完成授权后将自动恢复同步"
                    }
                    _ => "正在等待完成授权",
                };
                PollAction::Return(CliLoginSessionStatus {
                    provider_id: current.provider_id.clone(),
                    session_id: current.session_id.clone(),
                    state,
                    auth_url: current.auth_url.clone(),
                    expires_at_ms: current.expires_at_ms,
                    message: Some(status_message.to_string()),
                    error: None,
                    supports_code_input: current.supports_code_input,
                })
            }
        };

        match action {
            PollAction::Return(status) => Ok(status),
            PollAction::Expired(sess) => {
                let auth_url = sess.auth_url.clone();
                let expires_at_ms = sess.expires_at_ms;
                let supports_code_input = sess.supports_code_input;
                drop(sess);
                Ok(CliLoginSessionStatus {
                    provider_id: pid,
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url,
                    expires_at_ms,
                    message: None,
                    error: Some("浏览器授权超时，请点击重新发起登录".to_string()),
                    supports_code_input,
                })
            }
            PollAction::Completed(mut sess, code) => {
                std::thread::sleep(Duration::from_millis(80));
                let final_output = sess.output_snapshot();
                let auth_url = sess
                    .auth_url
                    .clone()
                    .or_else(|| extract_provider_oauth_url(&pid, &final_output));
                let expires_at_ms = sess.expires_at_ms;
                let supports_code_input = sess.supports_code_input;
                if code == 0 {
                    sess.mark_completed_cleanly();
                }
                drop(sess);

                if (code == 0 && !output_indicates_login_failure(&final_output))
                    || output_indicates_login_success(&pid, &final_output)
                {
                    return Ok(CliLoginSessionStatus {
                        provider_id: pid.clone(),
                        session_id: session_id.to_string(),
                        state: CliLoginSessionState::Succeeded,
                        auth_url,
                        expires_at_ms,
                        message: Some(login_success_message(&pid).to_string()),
                        error: None,
                        supports_code_input,
                    });
                }

                let detail = extract_login_failure_detail(&final_output)
                    .unwrap_or_else(|| format!("{pid} 登录进程退出失败 (exit code {code})"));
                Ok(CliLoginSessionStatus {
                    provider_id: pid,
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url,
                    expires_at_ms,
                    message: None,
                    error: Some(detail),
                    supports_code_input,
                })
            }
        }
    }

    /// Re-open the validated OAuth URL of the currently active session in the default browser.
    pub fn open_active_url(&self, provider_id: &str) -> CollectorResult<String> {
        let pid = provider_id.trim().to_ascii_lowercase();
        let url = {
            let guard = self
                .state
                .lock()
                .map_err(|_| CollectorError::Compliance("登录会话锁异常".to_string()))?;
            let Some(current) = guard.active.as_ref() else {
                return Err(CollectorError::Compliance(
                    "登录会话已结束，请重新发起登录".to_string(),
                ));
            };
            if current.provider_id != pid || current.is_finished() {
                return Err(CollectorError::Compliance(
                    "登录会话已结束，请重新发起登录".to_string(),
                ));
            }
            current.auth_url.clone().ok_or_else(|| {
                CollectorError::Compliance(
                    "正在等待授权链接生成，请稍候或重新发起登录".to_string(),
                )
            })?
        };
        open_validated_oauth_url_for_provider(&pid, &url)?;
        Ok(url)
    }

    /// Submit a pasted authorization code into the active ConPTY login session and await completion.
    pub fn submit_code(
        &self,
        provider_id: &str,
        session_id: &str,
        raw_code: &str,
    ) -> CollectorResult<CliLoginSessionStatus> {
        let pid = provider_id.trim().to_ascii_lowercase();
        let code = normalize_submitted_auth_code_for_provider(&pid, raw_code)
            .map_err(CollectorError::Compliance)?;

        let mut early_success = false;
        let mut session = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| CollectorError::Compliance("登录会话锁异常".to_string()))?;
            let Some(current) = guard.active.as_ref() else {
                return Ok(CliLoginSessionStatus {
                    provider_id: pid,
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("登录会话已过期或已关闭，请点击重新打开浏览器再次登录".to_string()),
                    supports_code_input: true,
                });
            };
            if current.provider_id != pid || current.session_id != session_id {
                return Ok(CliLoginSessionStatus {
                    provider_id: pid,
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("登录会话已更新，请使用最新窗口重新登录".to_string()),
                    supports_code_input: true,
                });
            }
            if !current.supports_code_input {
                return Err(CollectorError::Compliance(
                    "当前登录流程请在浏览器完成授权后自动返回".to_string(),
                ));
            }
            if current.poll_exit_code() == Some(0) {
                early_success = true;
            } else if current.is_finished() {
                guard.active.take();
                return Ok(CliLoginSessionStatus {
                    provider_id: pid,
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("登录会话已超时，请点击重新打开浏览器再次登录".to_string()),
                    supports_code_input: true,
                });
            }
            guard.active.take().ok_or_else(|| {
                CollectorError::Compliance("登录会话不可用".to_string())
            })?
        };

        let auth_url = session.auth_url.clone();
        let expires_at_ms = session.expires_at_ms;
        let supports_code_input = session.supports_code_input;

        if early_success {
            std::thread::sleep(Duration::from_millis(80));
            let final_output = session.output_snapshot();
            if !output_indicates_login_failure(&final_output) {
                session.mark_completed_cleanly();
                drop(session);
                return Ok(CliLoginSessionStatus {
                    provider_id: pid.clone(),
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Succeeded,
                    auth_url,
                    expires_at_ms,
                    message: Some(login_success_message(&pid).to_string()),
                    error: None,
                    supports_code_input,
                });
            }
            drop(session);
            let detail = extract_login_failure_detail(&final_output)
                .unwrap_or_else(|| "授权码校验失败，请重新打开浏览器再次登录".to_string());
            return Ok(CliLoginSessionStatus {
                provider_id: pid,
                session_id: session_id.to_string(),
                state: CliLoginSessionState::Failed,
                auth_url,
                expires_at_ms,
                message: None,
                error: Some(detail),
                supports_code_input,
            });
        }

        session.write_code_line(&code)?;

        let deadline = Instant::now() + SUBMIT_WAIT_TIMEOUT;
        let mut exit_code = None;
        while Instant::now() < deadline {
            if let Some(c) = session.poll_exit_code() {
                exit_code = Some(c);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        if exit_code.is_some() {
            std::thread::sleep(Duration::from_millis(120));
        } else {
            session.terminate_and_close_pty();
        }
        let final_output = session.output_snapshot();
        if exit_code == Some(0) && !output_indicates_login_failure(&final_output) {
            session.mark_completed_cleanly();
        }
        drop(session);

        if (exit_code == Some(0) && !output_indicates_login_failure(&final_output))
            || output_indicates_login_success(&pid, &final_output)
        {
            return Ok(CliLoginSessionStatus {
                provider_id: pid.clone(),
                session_id: session_id.to_string(),
                state: CliLoginSessionState::Succeeded,
                auth_url,
                expires_at_ms,
                message: Some(login_success_message(&pid).to_string()),
                error: None,
                supports_code_input,
            });
        }

        let detail = if exit_code.is_none() {
            "提交授权码后等待验证超时，请重新打开浏览器再次登录".to_string()
        } else {
            extract_login_failure_detail(&final_output)
                .unwrap_or_else(|| "授权码校验失败，请重新打开浏览器再次登录".to_string())
        };

        Ok(CliLoginSessionStatus {
            provider_id: pid,
            session_id: session_id.to_string(),
            state: CliLoginSessionState::Failed,
            auth_url,
            expires_at_ms,
            message: None,
            error: Some(detail),
            supports_code_input,
        })
    }
}

enum PromptStartOutcome {
    Ready(CliLoginSessionStatus),
    UnsupportedSubcommand,
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_CONPTY_CAPTURE: &str = "\x1b[?9001h\x1b[?1004h\x1b[?25l\x1b[2J\x1b[m\x1b[HAuthentication required. Please visit the URL to log in:\r\n  https://accounts.google.com/o/oauth2/auth?access_type=offline&client_id=1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com&code_challenge=RyhlS_7P_8vp1A0zhnKoQHOi_8e7zpBTdOrUQJ9xKd4&code_challenge_method=S256&prompt=consent&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcloud-platform+openid&state=AjEVNrhIiO5A6Hv0-KNJag\x1b[4;1HWaiting for authentication (timeout 60s)...\r\n\x1b]0;C:\\Users\\black\\AppData\\Local\\agy\\bin\\agy.exe \x07\x1b[?25hOr, paste the authorization code here and press Enter:\r\n";

    #[test]
    fn extracts_google_oauth_url_and_timeout_from_real_conpty_vt_capture() {
        let url = extract_provider_oauth_url(provider_ids::ANTIGRAVITY, SAMPLE_CONPTY_CAPTURE)
            .expect("extract oauth url");
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/auth?"));
        assert!(url.ends_with("&state=AjEVNrhIiO5A6Hv0-KNJag"));
        assert!(!url.contains("Waiting"));
        assert!(!url.contains('\x1b'));
        assert_eq!(extract_agy_auth_timeout_secs(SAMPLE_CONPTY_CAPTURE), 60);
        assert!(agy_login_prompt_ready(SAMPLE_CONPTY_CAPTURE));
    }

    #[test]
    fn extracts_claude_and_codex_oauth_urls_and_enforces_strict_provider_allowlists() {
        let claude_out = "\x1b[2J\x1b[HBrowser didn't open? Use the url below to sign in\r\nhttps://claude.ai/oauth/authorize?client_id=abc&state=xyz_123\r\nPaste code here if prompted >";
        assert_eq!(
            extract_provider_oauth_url(provider_ids::CLAUDE_CODE, claude_out).as_deref(),
            Some("https://claude.ai/oauth/authorize?client_id=abc&state=xyz_123")
        );
        assert!(claude_code_prompt_ready(claude_out));

        let claude_platform = "Open https://platform.claude.com/oauth/authorize?state=s1 to continue";
        assert_eq!(
            extract_provider_oauth_url(provider_ids::CLAUDE_CODE, claude_platform).as_deref(),
            Some("https://platform.claude.com/oauth/authorize?state=s1")
        );
        let claude_console = "Open https://console.anthropic.com/oauth/authorize?state=s2.";
        assert_eq!(
            extract_provider_oauth_url(provider_ids::CLAUDE_CODE, claude_console).as_deref(),
            Some("https://console.anthropic.com/oauth/authorize?state=s2")
        );

        let codex_out = "Starting local login server on http://localhost:1455.\r\nIf your browser didn't open, visit:\r\nhttps://auth.openai.com/oauth/authorize?response_type=code&state=codex1\r\n";
        assert_eq!(
            extract_provider_oauth_url(provider_ids::CODEX, codex_out).as_deref(),
            Some("https://auth.openai.com/oauth/authorize?response_type=code&state=codex1")
        );

        // Cross-provider and untrusted domain / non-HTTPS / shell metacharacter rejections
        assert_eq!(
            extract_provider_oauth_url(provider_ids::CLAUDE_CODE, SAMPLE_CONPTY_CAPTURE),
            None
        );
        assert_eq!(
            extract_provider_oauth_url(provider_ids::CODEX, claude_out),
            None
        );
        assert!(!is_valid_oauth_url_for_provider(
            provider_ids::ANTIGRAVITY,
            "https://evil.example.com/auth"
        ));
        assert!(!is_valid_oauth_url_for_provider(
            provider_ids::CODEX,
            "http://auth.openai.com/oauth/authorize?a=1"
        ));
        assert!(!is_valid_oauth_url_for_provider(
            provider_ids::CLAUDE_CODE,
            "https://claude.ai/oauth/authorize?a=1|whoami"
        ));
        assert!(!is_valid_oauth_url_for_provider(
            provider_ids::KIMI_CODE,
            "https://accounts.google.com/o/oauth2/auth"
        ));
    }

    #[test]
    fn normalizes_raw_auth_code_and_callback_url_for_antigravity_and_claude() {
        assert_eq!(
            normalize_submitted_auth_code_for_provider(
                provider_ids::ANTIGRAVITY,
                "  4/0AeanS0b123_xyz  "
            )
            .as_deref(),
            Ok("4/0AeanS0b123_xyz")
        );
        assert_eq!(
            normalize_submitted_auth_code_for_provider(
                provider_ids::ANTIGRAVITY,
                "https://antigravity.google/oauth-callback?state=abc&code=4%2F0AeanS0b_test&scope=openid"
            )
            .as_deref(),
            Ok("4/0AeanS0b_test")
        );

        // Claude Code preserves `code#state` both raw and reconstructed from callback URL
        assert_eq!(
            normalize_submitted_auth_code_for_provider(
                provider_ids::CLAUDE_CODE,
                "  abc_code#xyz_state  "
            )
            .as_deref(),
            Ok("abc_code#xyz_state")
        );
        assert_eq!(
            normalize_submitted_auth_code_for_provider(
                provider_ids::CLAUDE_CODE,
                "http://localhost:54321/callback?code=cl%5Fcode&state=st%5F123"
            )
            .as_deref(),
            Ok("cl_code#st_123")
        );

        // Reject whitespace/control smuggling including percent-encoded newlines
        assert!(normalize_submitted_auth_code_for_provider(provider_ids::ANTIGRAVITY, "   ").is_err());
        assert!(
            normalize_submitted_auth_code_for_provider(provider_ids::ANTIGRAVITY, "4/0A\nwhoami")
                .is_err()
        );
        assert!(
            normalize_submitted_auth_code_for_provider(
                provider_ids::CLAUDE_CODE,
                "http://localhost:54321/callback?code=abc%0Awhoami&state=ok"
            )
            .is_err()
        );
        assert!(
            normalize_submitted_auth_code_for_provider(
                provider_ids::ANTIGRAVITY,
                "https://antigravity.google/oauth-callback?state=abc"
            )
            .is_err()
        );
    }

    #[test]
    fn extracts_concise_failure_detail_and_detects_subcommand_fallback() {
        let err_out = "\x1b[?25h4/0A_dummy\r\nError: authentication failed: token exchange failed: invalid_grant\r\n{\"status\":\"ERROR\",\"error\":\"authentication failed or timed out\"}";
        assert_eq!(
            extract_login_failure_detail(err_out).as_deref(),
            Some("Error: authentication failed: token exchange failed: invalid_grant")
        );
        assert!(should_fallback_from_agy_login("Error: unknown subcommand: login"));
        assert!(should_fallback_from_agy_login(
            "Error: unexpected argument \"login\""
        ));
        assert!(!should_fallback_from_agy_login("Error: authentication failed"));
        assert!(should_fallback_from_claude_flags("error: unknown option '--claudeai'"));
        assert!(!should_fallback_from_claude_flags("Error: OAuth failed"));
    }

    #[test]
    fn in_flight_attempt_generation_isolates_cancellations_and_superseding_starts() {
        let mgr = CliLoginSessionManager::new();
        let claude_gen = mgr.begin_attempt(provider_ids::CLAUDE_CODE);
        assert!(mgr.is_attempt_current(claude_gen));

        // Cancelling a different provider must not disturb an in-flight attempt for Claude
        mgr.cancel(Some(provider_ids::CODEX));
        assert!(mgr.is_attempt_current(claude_gen));

        // Closing the Claude modal before startup finishes invalidates the attempt
        mgr.cancel(Some(provider_ids::CLAUDE_CODE));
        assert!(!mgr.is_attempt_current(claude_gen));

        // Starting Codex while a prior attempt was active supersedes it cleanly
        let first_gen = mgr.begin_attempt(provider_ids::CLAUDE_CODE);
        let codex_gen = mgr.begin_attempt(provider_ids::CODEX);
        assert!(!mgr.is_attempt_current(first_gen));
        assert!(mgr.is_attempt_current(codex_gen));

        // Global shutdown cancels every in-flight attempt
        mgr.cancel(None);
        assert!(!mgr.is_attempt_current(codex_gen));
    }

    #[test]
    fn chunked_oauth_url_extraction_upgrades_partial_capture_to_full_url() {
        let chunk1 = "https://auth.openai.com/oauth/authorize?response_type=code";
        let chunk2 = "https://auth.openai.com/oauth/authorize?response_type=code&client_id=abc&state=codex1\r\n";
        let first = extract_provider_oauth_url(provider_ids::CODEX, chunk1).expect("first chunk");
        let full = extract_provider_oauth_url(provider_ids::CODEX, chunk2).expect("full url");
        assert!(full.len() > first.len());
        assert_eq!(
            full,
            "https://auth.openai.com/oauth/authorize?response_type=code&client_id=abc&state=codex1"
        );
    }

    #[test]
    fn conpty_command_line_validates_cmd_shims_and_control_characters() {
        assert!(build_windows_conpty_command_line_str(
            Path::new("C:\\tmp\\%TEMP%&whoami.cmd"),
            &["login"]
        )
        .is_err());
        assert!(build_windows_conpty_command_line_str(
            Path::new("C:\\tmp\\bad^path.bat"),
            &["login"]
        )
        .is_err());
        assert!(build_windows_conpty_command_line_str(
            Path::new("C:\\tmp\\bad`tick.cmd"),
            &["login"]
        )
        .is_err());
        assert!(build_windows_conpty_command_line_str(
            Path::new("C:\\tmp\\claude\n.exe"),
            &["login"]
        )
        .is_err());
        assert!(build_windows_conpty_command_line_str(
            Path::new("C:\\Users\\dev\\AppData\\Roaming\\npm\\claude.cmd"),
            &["auth", "login", "--claudeai"]
        )
        .is_ok());
        assert!(build_windows_conpty_command_line_str(
            Path::new("C:\\Program Files (x86)\\codex\\codex.exe"),
            &["login"]
        )
        .is_ok());
    }

    #[cfg(unix)]
    fn spawn_sh(script: &str, env: &[(&str, &str)]) -> ConPtySession {
        ConPtySession::spawn(
            provider_ids::CLAUDE_CODE,
            true,
            Path::new("/bin/sh"),
            Path::new("/"),
            &["-c", script],
            env,
            &["CI"],
        )
        .expect("spawn pty session")
    }

    #[cfg(unix)]
    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_pty_session_is_a_tty_accepts_code_and_reports_exit() {
        let mut session = spawn_sh(
            "test -t 0 && test -t 1 && echo \"tty $(stty size) $MARK [$CI]\"; : </dev/tty && echo ctty; \
             read code; echo \"got <$code>\"; exit 7",
            &[("MARK", "授权")],
        );
        wait_until("prompt", || session.output_snapshot().contains("ctty"));
        assert!(session.output_snapshot().contains("tty 40 2048 授权 []"));
        assert_eq!(session.poll_exit_code(), None);
        session.write_code_line("abc#123").expect("write code");
        wait_until("exit", || session.poll_exit_code().is_some());
        assert_eq!(session.poll_exit_code(), Some(7));
        wait_until("output", || session.output_snapshot().contains("got <abc#123>"));
        assert!(session.is_finished());
    }

    #[cfg(unix)]
    #[test]
    fn unix_pty_session_drop_kills_tree_but_clean_completion_spares_helpers() {
        // SAFETY: Signal 0 only probes whether the PID exists.
        let alive = |pid: i32| unsafe { libc::kill(pid, 0) } == 0;
        let helper_pid = |session: &ConPtySession| {
            wait_until("helper pid", || session.output_snapshot().contains("end"));
            session
                .output_snapshot()
                .split_whitespace()
                .next()
                .and_then(|p| p.parse::<i32>().ok())
                .expect("helper pid")
        };

        let session = spawn_sh("sleep 30 & echo $! end; wait", &[]);
        let pid = helper_pid(&session);
        drop(session);
        wait_until("helper death", || !alive(pid));

        // A helper that ignores SIGHUP still holds the terminal open: drop must not block on it.
        let mut session = spawn_sh("trap '' HUP; sleep 30 & echo $! end; exit 0", &[]);
        let pid = helper_pid(&session);
        wait_until("exit", || session.poll_exit_code() == Some(0));
        session.mark_completed_cleanly();
        let started = Instant::now();
        drop(session);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(alive(pid));
        // SAFETY: `pid` is the `sleep` helper started by this test.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}
