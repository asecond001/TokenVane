//! Shared subprocess hiding, non-interactive environment hardening, OS system proxy
//! propagation, and Windows Job Object process-tree cleanup for CLI probes.

use std::ffi::OsStr;
use std::process::Command;

/// Resolved OS-level HTTP/HTTPS proxy settings propagated to headless CLI probes and HTTP clients
/// when no explicit `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` environment variable is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedSystemProxy {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub no_proxy: String,
}

/// Returns `true` when any explicit proxy environment variable (`HTTP_PROXY`, `HTTPS_PROXY`,
/// or `ALL_PROXY`, case-insensitive) already has a non-empty value.
pub(crate) fn has_explicit_proxy_env_in<I, K, V>(vars: I) -> bool
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    vars.into_iter().any(|(k, v)| {
        let key = k.as_ref().to_string_lossy();
        (key.eq_ignore_ascii_case("HTTP_PROXY")
            || key.eq_ignore_ascii_case("HTTPS_PROXY")
            || key.eq_ignore_ascii_case("ALL_PROXY"))
            && !v.as_ref().to_string_lossy().trim().is_empty()
    })
}

fn validate_and_normalize_proxy_url(raw: &str, default_scheme: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '"' | '\'' | '<' | '>' | '`' | '|' | ';')
        })
    {
        return None;
    }

    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("{default_scheme}://{trimmed}")
    };

    let (scheme, rest) = candidate.split_once("://")?;
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }

    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if host_port.is_empty() || host_port.starts_with(':') {
        return None;
    }
    if authority.starts_with('@') || authority.ends_with('@') {
        return None;
    }
    Some(candidate)
}

/// Parse a Windows `Internet Settings\ProxyServer` string into `(http_proxy, https_proxy)`.
pub(crate) fn parse_windows_proxy_server(raw: &str) -> Option<(Option<String>, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if !trimmed.contains('=') {
        let url = validate_and_normalize_proxy_url(trimmed, "http")?;
        return Some((Some(url.clone()), Some(url)));
    }

    let mut http_proxy: Option<String> = None;
    let mut https_proxy: Option<String> = None;
    let mut socks_proxy: Option<String> = None;

    for entry in trimmed.split(';') {
        let part = entry.trim();
        if part.is_empty() {
            continue;
        }
        let Some((scheme_raw, addr_raw)) = part.split_once('=') else {
            continue;
        };
        let scheme = scheme_raw.trim().to_ascii_lowercase();
        match scheme.as_str() {
            "http" => {
                if let Some(url) = validate_and_normalize_proxy_url(addr_raw, "http") {
                    http_proxy = Some(url);
                }
            }
            "https" => {
                // WinINET `https=host:port` specifies an HTTP CONNECT proxy endpoint.
                if let Some(url) = validate_and_normalize_proxy_url(addr_raw, "http") {
                    https_proxy = Some(url);
                }
            }
            "socks" | "socks5" => {
                if let Some(url) = validate_and_normalize_proxy_url(addr_raw, "socks5") {
                    socks_proxy = Some(url);
                }
            }
            _ => {}
        }
    }

    if http_proxy.is_none() {
        http_proxy = socks_proxy.clone();
    }
    if https_proxy.is_none() {
        https_proxy = socks_proxy;
    }

    (http_proxy.is_some() || https_proxy.is_some()).then_some((http_proxy, https_proxy))
}

/// Convert a Windows `Internet Settings\ProxyOverride` list into a standard `NO_PROXY` string
/// that always bypasses local loopback interfaces (`localhost`, `127.0.0.1`, `::1`).
pub(crate) fn normalize_windows_proxy_override(raw: Option<&str>) -> String {
    let mut entries: Vec<String> = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];

    let mut push_unique = |item: &str| {
        if !item.is_empty() && !entries.iter().any(|e| e.eq_ignore_ascii_case(item)) {
            entries.push(item.to_string());
        }
    };

    if let Some(raw_list) = raw {
        for tok in raw_list.split([';', ',', ' ', '\t']) {
            let trimmed = tok.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("<local>")
                || trimmed.chars().any(char::is_control)
            {
                continue;
            }
            if trimmed.eq_ignore_ascii_case("10.*") {
                push_unique("10.0.0.0/8");
                continue;
            }
            if trimmed.eq_ignore_ascii_case("192.168.*") {
                push_unique("192.168.0.0/16");
                continue;
            }
            if trimmed.eq_ignore_ascii_case("127.*") {
                continue;
            }
            if let Some(suffix) = trimmed.strip_prefix("*.") {
                if !suffix.is_empty() && !suffix.contains('*') {
                    push_unique(&format!(".{suffix}"));
                }
                continue;
            }
            if trimmed.contains('*') {
                continue;
            }
            push_unique(trimmed);
        }
    }

    entries.join(",")
}

#[cfg(windows)]
fn read_hkcu_registry_dword(subkey: &[u16], value_name: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD,
    };

    let val_w: Vec<u16> = OsStr::new(value_name)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: `subkey` and `val_w` are null-terminated UTF-16 strings and `data`/`size` are valid stack pointers.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            val_w.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut data).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(data)
}

#[cfg(windows)]
fn read_hkcu_registry_sz(subkey: &[u16], value_name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let val_w: Vec<u16> = OsStr::new(value_name)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut byte_len: u32 = 0;
    // SAFETY: Queries required buffer byte length for null-terminated UTF-16 registry string.
    let query_status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            val_w.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };
    if query_status != 0 || byte_len < 2 {
        return None;
    }

    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    // SAFETY: `buf` is sized to `byte_len` bytes and aligned for UTF-16 output.
    let read_status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            val_w.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut byte_len,
        )
    };
    if read_status != 0 {
        return None;
    }

    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

#[cfg(windows)]
fn query_windows_system_proxy_uncached() -> Option<ResolvedSystemProxy> {
    use std::os::windows::ffi::OsStrExt;

    let subkey_w: Vec<u16> =
        OsStr::new("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings")
            .encode_wide()
            .chain(Some(0))
            .collect();
    if read_hkcu_registry_dword(&subkey_w, "ProxyEnable") != Some(1) {
        return None;
    }
    let proxy_server = read_hkcu_registry_sz(&subkey_w, "ProxyServer")?;
    let (http_proxy, https_proxy) = parse_windows_proxy_server(&proxy_server)?;
    let proxy_override = read_hkcu_registry_sz(&subkey_w, "ProxyOverride");
    let no_proxy = normalize_windows_proxy_override(proxy_override.as_deref());
    Some(ResolvedSystemProxy {
        http_proxy,
        https_proxy,
        no_proxy,
    })
}

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

/// Resolve the OS-configured proxy (cached for 15s on Windows to avoid repeated registry lookups).
pub(crate) fn resolve_os_system_proxy() -> Option<ResolvedSystemProxy> {
    #[cfg(windows)]
    {
        use std::sync::{Mutex, OnceLock};
        use std::time::{Duration, Instant};

        const PROXY_CACHE_TTL: Duration = Duration::from_secs(15);
        type CachedProxy = Option<(Instant, Option<ResolvedSystemProxy>)>;
        static PROXY_CACHE: OnceLock<Mutex<CachedProxy>> = OnceLock::new();

        let cache = PROXY_CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock() {
            if let Some((checked_at, ref cached)) = *guard {
                if checked_at.elapsed() < PROXY_CACHE_TTL {
                    return cached.clone();
                }
            }
        }

        let resolved = query_windows_system_proxy_uncached();
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((Instant::now(), resolved.clone()));
        }
        resolved
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Apply Windows process creation flags that prevent flashing or visible console windows.
pub fn configure_hidden_cli_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW prevents creating a visible console window during background polling.
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Apply standard headless/non-interactive environment variables so CLI tools fail fast instead
/// of opening an interactive browser window or waiting on terminal prompts, and inherit the OS
/// system proxy when no explicit proxy env var is configured.
pub fn apply_headless_no_browser_env(cmd: &mut Command) {
    cmd.env("NO_BROWSER", "true")
        .env("CI", "true")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("TERM", "dumb")
        .env_remove("BROWSER");

    if !has_explicit_proxy_env_in(std::env::vars_os()) {
        if let Some(proxy) = resolve_os_system_proxy() {
            if let Some(ref http_url) = proxy.http_proxy {
                cmd.env("HTTP_PROXY", http_url);
            }
            if let Some(ref https_url) = proxy.https_proxy {
                cmd.env("HTTPS_PROXY", https_url);
            }
            if std::env::var_os("NO_PROXY").is_none() && std::env::var_os("no_proxy").is_none() {
                cmd.env("NO_PROXY", &proxy.no_proxy);
            }
        }
    }
}

/// Guard that binds a spawned child process (and its descendants, e.g. `conhost.exe` or loopback
/// sidecars) to an OS job/group on Windows so the entire process tree is cleaned up on timeout
/// or drop.
pub struct ChildProcessGuard {
    #[cfg(windows)]
    handle: Option<windows_sys::Win32::Foundation::HANDLE>,
}

impl ChildProcessGuard {
    /// Attach `child` to a kill-on-close Windows Job Object. Failures degrade gracefully to a
    /// no-op guard so callers never fail just because an outer sandbox already restricts job
    /// nesting on older Windows configurations.
    #[cfg(windows)]
    pub fn attach(child: &std::process::Child) -> Self {
        use std::os::windows::io::AsRawHandle;
        Self::attach_raw_handle(child.as_raw_handle())
    }

    /// Attach a raw Windows process `HANDLE` to a kill-on-close Job Object.
    #[cfg(windows)]
    pub fn attach_raw_handle(proc_handle: std::os::windows::io::RawHandle) -> Self {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // SAFETY: CreateJobObjectW with null security attributes and null name creates a new
        // anonymous job object handle owned by this guard.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() || job == INVALID_HANDLE_VALUE {
            return Self { handle: None };
        }

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        // SAFETY: `info` is a valid zero-initialized `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`
        // matching `JobObjectExtendedLimitInformation`.
        let set_ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set_ok == 0 {
            // SAFETY: `job` is a valid non-null handle returned by `CreateJobObjectW`.
            unsafe {
                CloseHandle(job);
            }
            return Self { handle: None };
        }

        // SAFETY: `job` and `proc_handle` are valid handles for the job object and live child.
        let assign_ok = unsafe { AssignProcessToJobObject(job, proc_handle) };
        if assign_ok == 0 {
            // SAFETY: `job` is a valid non-null handle returned by `CreateJobObjectW`.
            unsafe {
                CloseHandle(job);
            }
            return Self { handle: None };
        }

        Self { handle: Some(job) }
    }

    #[cfg(not(windows))]
    pub fn attach(_child: &std::process::Child) -> Self {
        Self {}
    }

    /// Clear kill-on-close so external processes (e.g. a browser launched during login)
    /// survive when the child CLI has already exited cleanly.
    pub fn disarm(&mut self) {
        #[cfg(windows)]
        if let Some(job) = self.handle.take() {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::JobObjects::{
                JobObjectExtendedLimitInformation, SetInformationJobObject,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            };
            let info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: `job` is an owned, open Job Object handle; zeroing LimitFlags clears
            // `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` before closing the handle.
            unsafe {
                let _ = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                CloseHandle(job);
            }
        }
    }

    /// Terminate the entire process tree associated with this guard immediately.
    pub fn terminate_tree(&self) {
        #[cfg(windows)]
        if let Some(job) = self.handle {
            // SAFETY: `job` is an owned, still-open handle created by `CreateJobObjectW`.
            unsafe {
                windows_sys::Win32::System::JobObjects::TerminateJobObject(job, 1);
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ChildProcessGuard {
    fn drop(&mut self) {
        if let Some(job) = self.handle.take() {
            // SAFETY: `job` is owned solely by this guard and closed once on drop.
            unsafe {
                windows_sys::Win32::System::JobObjects::TerminateJobObject(job, 1);
                windows_sys::Win32::Foundation::CloseHandle(job);
            }
        }
    }
}

/// Whether a Windows `QUERY_USER_NOTIFICATION_STATE` value indicates fullscreen game/presentation
/// mode (`QUNS_BUSY` = 2, `QUNS_RUNNING_D3D_FULL_SCREEN` = 3, `QUNS_PRESENTATION_MODE` = 4).
pub(crate) fn is_fullscreen_notification_state(state: i32) -> bool {
    matches!(state, 2..=4)
}

/// Returns `true` when Windows reports a fullscreen / D3D exclusive / presentation state so
/// background CLI polling can skip probing and avoid interrupting games or presentations.
pub fn is_fullscreen_busy() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::{
            SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE,
        };
        let mut state: QUERY_USER_NOTIFICATION_STATE = 0;
        // SAFETY: `SHQueryUserNotificationState` writes to a valid stack-allocated enum integer.
        let hr = unsafe { SHQueryUserNotificationState(&mut state) };
        if hr == 0 {
            return is_fullscreen_notification_state(state);
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn fullscreen_notification_state_detects_busy_d3d_and_presentation_modes() {
        assert!(!is_fullscreen_notification_state(1)); // QUNS_NOT_PRESENT
        assert!(is_fullscreen_notification_state(2)); // QUNS_BUSY
        assert!(is_fullscreen_notification_state(3)); // QUNS_RUNNING_D3D_FULL_SCREEN
        assert!(is_fullscreen_notification_state(4)); // QUNS_PRESENTATION_MODE
        assert!(!is_fullscreen_notification_state(5)); // QUNS_ACCEPTS_NOTIFICATIONS
        assert!(!is_fullscreen_notification_state(6)); // QUNS_QUIET_TIME
        assert!(!is_fullscreen_notification_state(7)); // QUNS_APP
    }

    #[test]
    fn apply_headless_no_browser_env_sets_non_interactive_vars_and_removes_browser() {
        let mut cmd = Command::new("placeholder");
        cmd.env("BROWSER", "chrome.exe");
        apply_headless_no_browser_env(&mut cmd);

        let envs: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| OsStr::to_string_lossy(val).into_owned()),
                )
            })
            .collect();

        assert!(envs.contains(&("NO_BROWSER".to_string(), Some("true".to_string()))));
        assert!(envs.contains(&("CI".to_string(), Some("true".to_string()))));
        assert!(envs.contains(&("GIT_TERMINAL_PROMPT".to_string(), Some("0".to_string()))));
        assert!(envs.contains(&("TERM".to_string(), Some("dumb".to_string()))));
        assert!(envs.contains(&("BROWSER".to_string(), None)));
    }

    #[cfg(windows)]
    #[test]
    fn child_process_guard_terminates_spawned_tree_promptly() {
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "ping -n 20 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_hidden_cli_command(&mut cmd);

        let mut child = cmd.spawn().expect("spawn ping subprocess");
        let guard = ChildProcessGuard::attach(&child);
        let started = Instant::now();
        guard.terminate_tree();
        let status = child.wait().expect("wait terminated child");
        drop(guard);

        assert!(!status.success());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn windows_proxy_server_and_override_parsers_handle_common_and_malformed_inputs() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7890"),
            Some((
                Some("http://127.0.0.1:7890".to_string()),
                Some("http://127.0.0.1:7890".to_string())
            ))
        );
        assert_eq!(
            parse_windows_proxy_server("http://127.0.0.1:7890"),
            Some((
                Some("http://127.0.0.1:7890".to_string()),
                Some("http://127.0.0.1:7890".to_string())
            ))
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7890;https=127.0.0.1:7891"),
            Some((
                Some("http://127.0.0.1:7890".to_string()),
                Some("http://127.0.0.1:7891".to_string())
            ))
        );
        assert_eq!(
            parse_windows_proxy_server("socks=127.0.0.1:1080"),
            Some((
                Some("socks5://127.0.0.1:1080".to_string()),
                Some("socks5://127.0.0.1:1080".to_string())
            ))
        );
        assert_eq!(parse_windows_proxy_server(""), None);
        assert_eq!(parse_windows_proxy_server("   "), None);
        assert_eq!(parse_windows_proxy_server("127.0.0.1:7890;whoami"), None);
        assert_eq!(parse_windows_proxy_server("http://"), None);
        assert_eq!(parse_windows_proxy_server(":7890"), None);
        assert_eq!(parse_windows_proxy_server("127.0.0.1:7890|calc"), None);

        assert_eq!(
            normalize_windows_proxy_override(None),
            "localhost,127.0.0.1,::1"
        );
        assert_eq!(
            normalize_windows_proxy_override(Some(
                "localhost;127.*;10.*;192.168.*;*.internal.corp;<local>;foo.*.bar"
            )),
            "localhost,127.0.0.1,::1,10.0.0.0/8,192.168.0.0/16,.internal.corp"
        );

        assert!(!has_explicit_proxy_env_in([("PATH", "C:\\Windows"), ("HTTPS_PROXY", "  ")]));
        assert!(has_explicit_proxy_env_in([("https_proxy", "http://127.0.0.1:7890")]));
        assert!(has_explicit_proxy_env_in([("HTTP_PROXY", "http://127.0.0.1:7890")]));
        assert!(has_explicit_proxy_env_in([("ALL_PROXY", "socks5://127.0.0.1:1080")]));
    }
}
