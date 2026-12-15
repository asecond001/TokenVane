use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{CollectorError, CollectorResult};
use crate::providers::antigravity::{
    agy_probe_dir, parse_antigravity_cli_usage_output, resolve_agy_cli_binary,
};
use crate::providers::now_ms;

const DEFAULT_AUTH_TIMEOUT_SECS: u64 = 60;
const STARTUP_WAIT_TIMEOUT: Duration = Duration::from_secs(12);
const SUBMIT_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const EXPECTED_OAUTH_PREFIX: &str = "https://accounts.google.com/";
static LOGIN_SESSION_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_session_id() -> String {
    let seq = LOGIN_SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("agy-login-{}-{seq}", now_ms())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliLoginSessionState {
    Idle,
    Starting,
    AwaitingCode,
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

/// Extract and validate the Google OAuth URL printed by `agy`.
pub fn extract_agy_oauth_url(raw: &str) -> Option<String> {
    let cleaned = strip_ansi_preserving_breaks(raw);
    let idx = cleaned.find(EXPECTED_OAUTH_PREFIX)?;
    let rest = &cleaned[idx..];
    let candidate: String = rest
        .chars()
        .take_while(|c| {
            c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '<' | '>' | '`')
        })
        .collect();
    let trimmed = candidate
        .trim_end_matches(['.', ',', ';', ')', ']'])
        .to_string();
    if is_valid_google_oauth_url(&trimmed) {
        Some(trimmed)
    } else {
        None
    }
}

pub(crate) fn is_valid_google_oauth_url(url: &str) -> bool {
    url.starts_with(EXPECTED_OAUTH_PREFIX)
        && url.len() > EXPECTED_OAUTH_PREFIX.len()
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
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

/// Normalize and validate an authorization code pasted by the user.
/// Accepts either the raw code (e.g. `4/0A...`) or a full callback URL containing `?code=...`.
pub fn normalize_submitted_auth_code(raw: &str) -> Result<String, String> {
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
        let code_val = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find_map(|(k, v)| (k == "code").then(|| percent_decode(v)))
            .unwrap_or_default();
        if code_val.trim().is_empty() {
            return Err("回调链接中未找到有效的 code 参数，请直接粘贴授权码".to_string());
        }
        code_val.trim().to_string()
    } else {
        trimmed.to_string()
    };

    if extracted.chars().any(char::is_whitespace) {
        return Err("授权码不能包含空格，请检查后重试".to_string());
    }

    Ok(extracted)
}

/// Extract a concise, user-readable failure line from captured CLI output.
pub fn extract_agy_login_failure_detail(raw: &str) -> Option<String> {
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
            || lower.contains("invalid_grant")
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

fn should_fallback_from_login_subcommand(output: &str) -> bool {
    let lower = strip_ansi_preserving_breaks(output).to_ascii_lowercase();
    lower.contains("unknown subcommand")
        || lower.contains("unexpected argument \"login\"")
        || lower.contains("unknown flag")
}

fn agy_output_indicates_login_success(output: &str) -> bool {
    let cleaned = strip_ansi_preserving_breaks(output);
    let lower = cleaned.to_ascii_lowercase();
    if lower.contains("authentication failed") || lower.contains("status\":\"error\"") {
        return false;
    }
    if parse_antigravity_cli_usage_output(&cleaned, now_ms(), None).is_ok() {
        return true;
    }
    lower.contains("successfully logged in")
        || lower.contains("authentication successful")
        || lower.contains("authentication succeeded")
        || lower.contains("logged in as")
        || lower.contains("already signed in")
}

/// Launch the validated Google OAuth URL in the user's default browser without invoking `cmd.exe`.
pub fn open_validated_oauth_url(url: &str) -> CollectorResult<()> {
    if !is_valid_google_oauth_url(url) {
        return Err(CollectorError::Compliance(
            "Antigravity 登录链接格式无效，已阻止打开浏览器".to_string(),
        ));
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let op_w: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
        let url_w: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
        // SAFETY: Both `op_w` and `url_w` are valid null-terminated UTF-16 strings; `ShellExecuteW`
        // opens the HTTPS URL directly with the system default browser without shell parsing.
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
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|e| CollectorError::Compliance(format!("打开系统浏览器失败: {e}")))?;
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

    fn build_unicode_env_block() -> Vec<u16> {
        let mut map: BTreeMap<String, (OsString, OsString)> = BTreeMap::new();
        for (k, v) in std::env::vars_os() {
            let key_upper = k.to_string_lossy().to_ascii_uppercase();
            if matches!(key_upper.as_str(), "BROWSER" | "CI") {
                continue;
            }
            map.insert(key_upper, (k, v));
        }

        let overrides = [
            ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
            ("SSH_CONNECTION", "127.0.0.1 1 127.0.0.1 22"),
            ("SSH_CLIENT", "127.0.0.1 1 22"),
            ("SSH_TTY", "/dev/null"),
            ("NO_BROWSER", "true"),
            ("TERM", "dumb"),
        ];
        for (k, v) in overrides {
            map.insert(
                k.to_ascii_uppercase(),
                (OsString::from(k), OsString::from(v)),
            );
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

    fn build_command_line(bin_path: &Path, args: &[&str]) -> Vec<u16> {
        let is_batch = bin_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));

        let mut cmd = if is_batch {
            format!("cmd.exe /d /c \"\"{}\"", bin_path.display())
        } else {
            format!("\"{}\"", bin_path.display())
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
        OsStr::new(&cmd).encode_wide().chain(Some(0)).collect()
    }

    pub struct ConPtySession {
        pub session_id: String,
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
    }

    // SAFETY: Win32 HANDLEs / HPCON held by `ConPtySession` are owned exclusively and synchronized
    // behind `AgyLoginSessionManager`'s `Mutex`.
    unsafe impl Send for ConPtySession {}

    impl ConPtySession {
        pub fn spawn(bin_path: &Path, cwd: &Path, args: &[&str]) -> CollectorResult<Self> {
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
            // Setting STARTF_USESTDHANDLES with null std handles ensures ConPTY attaches without inheriting parent pipes.
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.lpAttributeList = attr_list;

            let mut cmd_w = build_command_line(bin_path, args);
            let env_block = build_unicode_env_block();
            let cwd_w = to_wide_null(cwd.as_os_str());
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

            // SAFETY: All pointers (`cmd_w`, `env_block`, `cwd_w`, `si`, `pi`) remain valid across the call.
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
                    "启动 agy 登录进程失败: {err}"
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
                session_id: next_session_id(),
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
                .map_err(|e| CollectorError::Compliance(format!("向 agy 发送授权码失败: {e}")))
        }

        pub fn terminate_and_close_pty(&mut self) {
            self.job_guard.terminate_tree();
            if !self.h_process.is_null() {
                // SAFETY: Terminating owned child process before closing ConPTY avoids hangs.
                unsafe {
                    TerminateProcess(self.h_process, 1);
                }
            }
            if self.h_pc != 0 {
                // SAFETY: `ClosePseudoConsole` drains/closes the ConPTY output pipe so reader thread exits.
                unsafe {
                    ClosePseudoConsole(self.h_pc);
                }
                self.h_pc = 0;
            }
            self.in_write.take();
        }
    }

    impl Drop for ConPtySession {
        fn drop(&mut self) {
            self.terminate_and_close_pty();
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

#[cfg(not(windows))]
mod platform {
    use super::*;

    pub struct ConPtySession {
        pub session_id: String,
        pub auth_url: Option<String>,
        pub expires_at_ms: Option<i64>,
    }

    impl ConPtySession {
        pub fn spawn(_bin_path: &Path, _cwd: &Path, _args: &[&str]) -> CollectorResult<Self> {
            Err(CollectorError::Compliance(
                "当前平台请直接在系统终端运行 agy login 完成登录".to_string(),
            ))
        }

        pub fn output_snapshot(&self) -> String {
            String::new()
        }

        pub fn poll_exit_code(&self) -> Option<u32> {
            Some(1)
        }

        pub fn is_finished(&self) -> bool {
            true
        }

        pub fn write_code_line(&mut self, _code: &str) -> CollectorResult<()> {
            Err(CollectorError::Compliance(
                "当前平台请直接在系统终端运行 agy login 完成登录".to_string(),
            ))
        }

        pub fn terminate_and_close_pty(&mut self) {}
    }
}

use platform::ConPtySession;

#[derive(Default)]
pub struct AgyLoginSessionManager {
    active: Mutex<Option<ConPtySession>>,
}

impl AgyLoginSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Terminate any running login session immediately.
    pub fn cancel(&self) {
        let stale = self.active.lock().ok().and_then(|mut g| g.take());
        drop(stale);
    }

    /// Start a headless ConPTY login session for `agy`, extract the Google OAuth URL, open the
    /// user's default browser once, and hold the live ConPTY session ready for the authorization code.
    pub fn start_session(&self) -> CollectorResult<CliLoginSessionStatus> {
        self.cancel();

        let bin_path = resolve_agy_cli_binary().ok_or_else(|| {
            CollectorError::Compliance(
                "请先安装官方 agy CLI（默认路径 %LOCALAPPDATA%\\agy\\bin\\agy.exe）".to_string(),
            )
        })?;
        let cwd = agy_probe_dir()?;

        let first_attempt = self.run_until_prompt_or_exit(
            &bin_path,
            &cwd,
            &["login", "--no-browser"],
        )?;
        match first_attempt {
            PromptStartOutcome::Ready(status) => Ok(status),
            PromptStartOutcome::UnsupportedSubcommand => {
                match self.run_until_prompt_or_exit(
                    &bin_path,
                    &cwd,
                    &["-p", "/usage", "--output-format", "json"],
                )? {
                    PromptStartOutcome::Ready(status) => Ok(status),
                    PromptStartOutcome::UnsupportedSubcommand => Ok(CliLoginSessionStatus {
                        provider_id: "antigravity".to_string(),
                        session_id: String::new(),
                        state: CliLoginSessionState::Failed,
                        auth_url: None,
                        expires_at_ms: None,
                        message: None,
                        error: Some("当前 agy CLI 版本暂无法启动交互式授权流程".to_string()),
                    }),
                }
            }
        }
    }

    fn run_until_prompt_or_exit(
        &self,
        bin_path: &Path,
        cwd: &Path,
        args: &[&str],
    ) -> CollectorResult<PromptStartOutcome> {
        let mut session = ConPtySession::spawn(bin_path, cwd, args)?;
        let deadline = Instant::now() + STARTUP_WAIT_TIMEOUT;
        let mut first_url_seen_at: Option<Instant> = None;

        loop {
            let output = session.output_snapshot();
            if let Some(url) = extract_agy_oauth_url(&output) {
                let first_seen = *first_url_seen_at.get_or_insert_with(Instant::now);
                if agy_login_prompt_ready(&output)
                    || first_seen.elapsed() >= Duration::from_millis(1200)
                {
                    let timeout_secs = extract_agy_auth_timeout_secs(&output);
                    let expires_at_ms = now_ms() + (timeout_secs as i64) * 1000;
                    session.auth_url = Some(url.clone());
                    session.expires_at_ms = Some(expires_at_ms);

                    let browser_msg = match open_validated_oauth_url(&url) {
                        Ok(()) => "已在浏览器打开 Google 登录页，完成授权后请粘贴授权码",
                        Err(_) => "请复制下方登录链接并在浏览器打开，完成授权后粘贴授权码",
                    };

                    let status = CliLoginSessionStatus {
                        provider_id: "antigravity".to_string(),
                        session_id: session.session_id.clone(),
                        state: CliLoginSessionState::AwaitingCode,
                        auth_url: Some(url),
                        expires_at_ms: Some(expires_at_ms),
                        message: Some(browser_msg.to_string()),
                        error: None,
                    };

                    if let Ok(mut guard) = self.active.lock() {
                        *guard = Some(session);
                    }
                    return Ok(PromptStartOutcome::Ready(status));
                }
            }

            if let Some(code) = session.poll_exit_code() {
                // Give reader thread a short moment to flush trailing bytes.
                std::thread::sleep(Duration::from_millis(80));
                let final_output = session.output_snapshot();
                let sid = session.session_id.clone();
                drop(session);

                if should_fallback_from_login_subcommand(&final_output) {
                    return Ok(PromptStartOutcome::UnsupportedSubcommand);
                }

                if code == 0 || agy_output_indicates_login_success(&final_output) {
                    return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                        provider_id: "antigravity".to_string(),
                        session_id: sid,
                        state: CliLoginSessionState::Succeeded,
                        auth_url: None,
                        expires_at_ms: None,
                        message: Some("Antigravity CLI 已处于登录状态".to_string()),
                        error: None,
                    }));
                }

                let detail = extract_agy_login_failure_detail(&final_output)
                    .unwrap_or_else(|| format!("agy 登录进程退出失败 (exit code {code})"));
                return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                    provider_id: "antigravity".to_string(),
                    session_id: sid,
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some(detail),
                }));
            }

            if Instant::now() >= deadline {
                let final_output = session.output_snapshot();
                let sid = session.session_id.clone();
                drop(session);
                let detail = extract_agy_login_failure_detail(&final_output)
                    .unwrap_or_else(|| "等待 agy 输出登录链接超时，请重试".to_string());
                return Ok(PromptStartOutcome::Ready(CliLoginSessionStatus {
                    provider_id: "antigravity".to_string(),
                    session_id: sid,
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some(detail),
                }));
            }

            std::thread::sleep(Duration::from_millis(40));
        }
    }

    /// Submit a pasted authorization code into the active ConPTY login session and await completion.
    pub fn submit_code(
        &self,
        session_id: &str,
        raw_code: &str,
    ) -> CollectorResult<CliLoginSessionStatus> {
        let code = normalize_submitted_auth_code(raw_code)
            .map_err(CollectorError::Compliance)?;

        let mut session = {
            let mut guard = self.active.lock().map_err(|_| {
                CollectorError::Compliance("Antigravity 登录会话锁异常".to_string())
            })?;
            let Some(current) = guard.as_ref() else {
                return Ok(CliLoginSessionStatus {
                    provider_id: "antigravity".to_string(),
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("登录会话已过期或已关闭，请点击重新打开浏览器再次登录".to_string()),
                });
            };
            if current.session_id != session_id {
                return Ok(CliLoginSessionStatus {
                    provider_id: "antigravity".to_string(),
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("登录会话已更新，请使用最新窗口重新登录".to_string()),
                });
            }
            if current.is_finished() {
                guard.take();
                return Ok(CliLoginSessionStatus {
                    provider_id: "antigravity".to_string(),
                    session_id: session_id.to_string(),
                    state: CliLoginSessionState::Failed,
                    auth_url: None,
                    expires_at_ms: None,
                    message: None,
                    error: Some("登录会话已超时，请点击重新打开浏览器再次登录".to_string()),
                });
            }
            guard.take().ok_or_else(|| {
                CollectorError::Compliance("登录会话不可用".to_string())
            })?
        };

        let auth_url = session.auth_url.clone();
        let expires_at_ms = session.expires_at_ms;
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
        drop(session);

        if exit_code == Some(0) || agy_output_indicates_login_success(&final_output) {
            return Ok(CliLoginSessionStatus {
                provider_id: "antigravity".to_string(),
                session_id: session_id.to_string(),
                state: CliLoginSessionState::Succeeded,
                auth_url,
                expires_at_ms,
                message: Some("Antigravity 登录成功".to_string()),
                error: None,
            });
        }

        let detail = if exit_code.is_none() {
            "提交授权码后等待验证超时，请重新打开浏览器再次登录".to_string()
        } else {
            extract_agy_login_failure_detail(&final_output)
                .unwrap_or_else(|| "授权码校验失败，请重新打开浏览器再次登录".to_string())
        };

        Ok(CliLoginSessionStatus {
            provider_id: "antigravity".to_string(),
            session_id: session_id.to_string(),
            state: CliLoginSessionState::Failed,
            auth_url,
            expires_at_ms,
            message: None,
            error: Some(detail),
        })
    }
}

enum PromptStartOutcome {
    Ready(CliLoginSessionStatus),
    UnsupportedSubcommand,
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_CONPTY_CAPTURE: &str = "\x1b[?9001h\x1b[?1004h\x1b[?25l\x1b[2J\x1b[m\x1b[HAuthentication required. Please visit the URL to log in:\r\n  https://accounts.google.com/o/oauth2/auth?access_type=offline&client_id=1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com&code_challenge=RyhlS_7P_8vp1A0zhnKoQHOi_8e7zpBTdOrUQJ9xKd4&code_challenge_method=S256&prompt=consent&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcloud-platform+openid&state=AjEVNrhIiO5A6Hv0-KNJag\x1b[4;1HWaiting for authentication (timeout 60s)...\r\n\x1b]0;C:\\Users\\black\\AppData\\Local\\agy\\bin\\agy.exe \x07\x1b[?25hOr, paste the authorization code here and press Enter:\r\n";

    #[test]
    fn extracts_google_oauth_url_and_timeout_from_real_conpty_vt_capture() {
        let url = extract_agy_oauth_url(SAMPLE_CONPTY_CAPTURE).expect("extract oauth url");
        assert!(url.starts_with("https://accounts.google.com/o/oauth2/auth?"));
        assert!(url.ends_with("&state=AjEVNrhIiO5A6Hv0-KNJag"));
        assert!(!url.contains("Waiting"));
        assert!(!url.contains('\x1b'));
        assert_eq!(extract_agy_auth_timeout_secs(SAMPLE_CONPTY_CAPTURE), 60);
        assert!(agy_login_prompt_ready(SAMPLE_CONPTY_CAPTURE));
    }

    #[test]
    fn rejects_non_google_or_malformed_oauth_urls() {
        assert!(!is_valid_google_oauth_url("https://evil.example.com/auth"));
        assert!(!is_valid_google_oauth_url("http://accounts.google.com/o/oauth2/auth"));
        assert!(!is_valid_google_oauth_url("https://accounts.google.com/auth\nwhoami"));
        assert_eq!(
            extract_agy_oauth_url("Please visit https://evil.example.com/login"),
            None
        );
    }

    #[test]
    fn normalizes_raw_auth_code_and_callback_url_safely() {
        assert_eq!(
            normalize_submitted_auth_code("  4/0AeanS0b123_xyz  ").as_deref(),
            Ok("4/0AeanS0b123_xyz")
        );
        assert_eq!(
            normalize_submitted_auth_code(
                "https://antigravity.google/oauth-callback?state=abc&code=4%2F0AeanS0b_test&scope=openid"
            )
            .as_deref(),
            Ok("4/0AeanS0b_test")
        );
        assert!(normalize_submitted_auth_code("   ").is_err());
        assert!(normalize_submitted_auth_code("4/0A\nwhoami").is_err());
        assert!(normalize_submitted_auth_code("4/0A bad code").is_err());
        assert!(normalize_submitted_auth_code("https://antigravity.google/oauth-callback?state=abc").is_err());
    }

    #[test]
    fn extracts_concise_failure_detail_and_detects_subcommand_fallback() {
        let err_out = "\x1b[?25h4/0A_dummy\r\nError: authentication failed: token exchange failed: invalid_grant\r\n{\"status\":\"ERROR\",\"error\":\"authentication failed or timed out\"}";
        assert_eq!(
            extract_agy_login_failure_detail(err_out).as_deref(),
            Some("Error: authentication failed: token exchange failed: invalid_grant")
        );
        assert!(should_fallback_from_login_subcommand("Error: unknown subcommand: login"));
        assert!(should_fallback_from_login_subcommand("Error: unexpected argument \"login\""));
        assert!(!should_fallback_from_login_subcommand("Error: authentication failed"));
    }
}
