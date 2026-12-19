//! Shared subprocess hiding, non-interactive environment hardening, OS system proxy
//! propagation, and process-tree cleanup (Windows Job Objects / Unix process groups) for CLI
//! probes.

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

#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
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

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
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

#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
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
fn query_system_proxy_uncached() -> Option<ResolvedSystemProxy> {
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

/// Parse `scutil --proxy` output (macOS System Settings > Network > Proxies) into a resolved proxy.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_macos_scutil_proxy(raw: &str) -> Option<ResolvedSystemProxy> {
    let mut values: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    let mut exceptions: Vec<String> = Vec::new();
    let mut in_exceptions = false;

    for line in raw.lines().map(str::trim) {
        if line == "}" {
            in_exceptions = false;
            continue;
        }
        let Some((key, value)) = line.split_once(" : ") else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if value.ends_with('{') {
            in_exceptions = key == "ExceptionsList";
        } else if in_exceptions {
            exceptions.push(expand_short_ipv4_cidr(value));
        } else {
            values.insert(key, value);
        }
    }

    let endpoint = |prefix: &str, scheme: &str| -> Option<String> {
        if values.get(format!("{prefix}Enable").as_str()) != Some(&"1") {
            return None;
        }
        let host = *values.get(format!("{prefix}Proxy").as_str())?;
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        let addr = match values.get(format!("{prefix}Port").as_str()) {
            Some(port) => format!("{host}:{}", port.parse::<u16>().ok()?),
            None => host,
        };
        validate_and_normalize_proxy_url(&addr, scheme)
    };

    let socks = endpoint("SOCKS", "socks5");
    let http_proxy = endpoint("HTTP", "http").or_else(|| socks.clone());
    // The "Secure web proxy" entry is an HTTP CONNECT endpoint, same as WinINET's `https=`.
    let https_proxy = endpoint("HTTPS", "http").or(socks);
    if http_proxy.is_none() && https_proxy.is_none() {
        return None;
    }
    Some(ResolvedSystemProxy {
        http_proxy,
        https_proxy,
        no_proxy: normalize_windows_proxy_override(Some(&exceptions.join(","))),
    })
}

/// macOS abbreviates bypass networks (`169.254/16`); `NO_PROXY` consumers need all four octets.
#[cfg(any(target_os = "macos", test))]
fn expand_short_ipv4_cidr(entry: &str) -> String {
    let Some((net, bits)) = entry.split_once('/') else {
        return entry.to_string();
    };
    let octets: Vec<&str> = net.split('.').collect();
    if octets.len() >= 4 || octets.iter().any(|o| o.parse::<u8>().is_err()) {
        return entry.to_string();
    }
    let mut full = octets;
    full.resize(4, "0");
    format!("{}/{bits}", full.join("."))
}

#[cfg(target_os = "macos")]
fn query_system_proxy_uncached() -> Option<ResolvedSystemProxy> {
    let output = Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    parse_macos_scutil_proxy(&String::from_utf8_lossy(&output.stdout))
}

/// Resolve the OS-configured proxy (cached for 15s to avoid repeated registry / `scutil` lookups).
pub(crate) fn resolve_os_system_proxy() -> Option<ResolvedSystemProxy> {
    #[cfg(any(windows, target_os = "macos"))]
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

        let resolved = query_system_proxy_uncached();
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((Instant::now(), resolved.clone()));
        }
        resolved
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

#[cfg(any(target_os = "macos", all(unix, test)))]
const LOGIN_SHELL_ENV_MARKER: &str = "__TOKENVANE_ENV__";

/// Extract `PATH` from `env` output printed after the marker, ignoring anything shell startup
/// files printed before it.
#[cfg(any(target_os = "macos", all(unix, test)))]
fn parse_login_shell_path(output: &str) -> Option<String> {
    let (_, env_dump) = output.rsplit_once(LOGIN_SHELL_ENV_MARKER)?;
    env_dump
        .lines()
        .find_map(|line| line.strip_prefix("PATH="))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(ToString::to_string)
}

/// Merge PATH sources in priority order, dropping relative entries and duplicates.
#[cfg(any(target_os = "macos", all(unix, test)))]
fn merge_path_entries<I>(entries: I) -> Vec<std::path::PathBuf>
where
    I: IntoIterator<Item = std::path::PathBuf>,
{
    let mut merged: Vec<std::path::PathBuf> = Vec::new();
    for entry in entries {
        if entry.is_absolute() && !merged.contains(&entry) {
            merged.push(entry);
        }
    }
    merged
}

/// Ask the user's login shell for its `PATH`, giving up after `timeout`.
#[cfg(target_os = "macos")]
fn query_login_shell_path(timeout: std::time::Duration) -> Option<String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let shell = std::env::var_os("SHELL")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
        .unwrap_or_else(|| std::path::PathBuf::from("/bin/zsh"));
    let script = format!("echo {LOGIN_SHELL_ENV_MARKER}; /usr/bin/env");
    let mut cmd = Command::new(shell);
    // Interactive as well as login: nvm / fnm / Homebrew setup commonly lives in `.zshrc`.
    cmd.args(["-i", "-l", "-c", &script])
        .env("DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe. A new session detaches the interactive shell from any
    // controlling terminal, so it can neither stop on SIGTTOU nor steal the foreground group.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().ok()?;
    let guard = ChildProcessGuard::attach(&child);
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        // Report as soon as PATH is complete: a background job started by the shell's startup
        // files may keep the pipe open indefinitely.
        while let Ok(n) = stdout.read(&mut chunk) {
            buf.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&buf);
            let complete = text.rfind('\n').map_or("", |end| &text[..end]);
            if let Some(path) = parse_login_shell_path(complete) {
                let _ = tx.send(path);
                return;
            }
            if n == 0 {
                return;
            }
        }
    });
    let path = rx.recv_timeout(timeout).ok();
    guard.terminate_tree();
    let _ = child.wait();
    path
}

/// Apps launched from Finder, the Dock or a LaunchAgent inherit only launchd's minimal `PATH`, so
/// `claude` / `codex` / `npx` installed through Homebrew, npm or nvm (and the `node` their
/// `#!/usr/bin/env node` shims need) are invisible. Adopt the login shell's `PATH` plus the usual
/// install locations. Must run once at startup, before any other thread reads the environment.
#[cfg(target_os = "macos")]
pub fn hydrate_gui_path() {
    let split = |raw: &OsStr| std::env::split_paths(raw).collect::<Vec<_>>();
    let shell_path = query_login_shell_path(std::time::Duration::from_secs(3)).unwrap_or_default();
    let mut entries = split(OsStr::new(&shell_path));
    entries.extend(std::env::var_os("PATH").map(|p| split(&p)).unwrap_or_default());
    if let Some(home) = crate::providers::user_home_dir() {
        for sub in [
            ".local/bin",
            ".npm-global/bin",
            ".volta/bin",
            ".bun/bin",
            ".cargo/bin",
            "Library/pnpm",
        ] {
            entries.push(home.join(sub));
        }
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        entries.push(std::path::PathBuf::from(dir));
    }
    if let Ok(joined) = std::env::join_paths(merge_path_entries(entries)) {
        std::env::set_var("PATH", joined);
    }
}

/// Apply Windows process creation flags that prevent flashing or visible console windows. On Unix
/// the child becomes its own process-group leader so `ChildProcessGuard` can clean up its tree.
pub fn configure_hidden_cli_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW prevents creating a visible console window during background polling.
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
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
/// sidecars) to a Windows Job Object or Unix process group so the entire process tree is cleaned
/// up on timeout or drop.
pub struct ChildProcessGuard {
    #[cfg(windows)]
    handle: Option<windows_sys::Win32::Foundation::HANDLE>,
    #[cfg(unix)]
    pgid: Option<libc::pid_t>,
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

    /// Track `child`'s process group. Degrades to a no-op guard unless the child leads its own
    /// group, so TokenVane can never signal the group it runs in itself.
    #[cfg(unix)]
    pub fn attach(child: &std::process::Child) -> Self {
        let pid = child.id() as libc::pid_t;
        if pid <= 1 {
            return Self { pgid: None };
        }
        // SAFETY: `getpgid` only reads kernel state for the given PID.
        let pgid = unsafe { libc::getpgid(pid) };
        // A child that already exited but is not reaped yet reports ESRCH; its group can still
        // hold descendants, and the unreaped PID cannot have been recycled.
        let exited = pgid == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        Self {
            pgid: (pgid == pid || exited).then_some(pid),
        }
    }

    /// Clear kill-on-close so external processes (e.g. a browser launched during login)
    /// survive when the child CLI has already exited cleanly.
    pub fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.pgid = None;
        }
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
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            // SAFETY: `pgid` is the group led by the child this guard was attached to (> 1).
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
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

#[cfg(unix)]
impl Drop for ChildProcessGuard {
    fn drop(&mut self) {
        self.terminate_tree();
    }
}

/// Whether a Windows `QUERY_USER_NOTIFICATION_STATE` value indicates fullscreen game/presentation
/// mode (`QUNS_BUSY` = 2, `QUNS_RUNNING_D3D_FULL_SCREEN` = 3, `QUNS_PRESENTATION_MODE` = 4).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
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

    #[cfg(unix)]
    #[test]
    fn child_process_guard_kills_descendants_and_disarm_spares_them() {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        let spawn_tree = || {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", "sleep 30 & echo $!; wait"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped());
            configure_hidden_cli_command(&mut cmd);
            let mut child = cmd.spawn().expect("spawn shell");
            let mut line = String::new();
            BufReader::new(child.stdout.take().expect("stdout"))
                .read_line(&mut line)
                .expect("read descendant pid");
            (child, line.trim().parse::<libc::pid_t>().expect("pid"))
        };
        // SAFETY: Signal 0 only probes whether the PID exists.
        let alive = |pid| unsafe { libc::kill(pid, 0) } == 0;

        let (mut child, descendant) = spawn_tree();
        drop(ChildProcessGuard::attach(&child));
        assert!(!child.wait().expect("wait").success());
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(descendant) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(descendant), "descendant must die with the group");

        let (mut child, descendant) = spawn_tree();
        let mut guard = ChildProcessGuard::attach(&child);
        guard.disarm();
        drop(guard);
        assert!(alive(descendant));
        ChildProcessGuard::attach(&child).terminate_tree();
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn child_process_guard_never_targets_a_shared_process_group() {
        let mut child = Command::new("/bin/sleep").arg("30").spawn().expect("spawn");
        let guard = ChildProcessGuard::attach(&child);
        assert_eq!(guard.pgid, None);
        drop(guard);
        assert!(child.try_wait().expect("try_wait").is_none());
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn macos_scutil_proxy_parser_handles_enabled_disabled_and_socks_fallback() {
        let raw = "<dictionary> {\n  ExceptionsList : <array> {\n    0 : *.local\n    1 : 169.254/16\n    2 : 192.168.0.0/16\n  }\n  FTPPassive : 1\n  HTTPEnable : 1\n  HTTPPort : 7890\n  HTTPProxy : 127.0.0.1\n  HTTPSEnable : 1\n  HTTPSPort : 7891\n  HTTPSProxy : 127.0.0.1\n  SOCKSEnable : 0\n  SOCKSPort : 1080\n  SOCKSProxy : 127.0.0.1\n}\n";
        assert_eq!(
            parse_macos_scutil_proxy(raw),
            Some(ResolvedSystemProxy {
                http_proxy: Some("http://127.0.0.1:7890".to_string()),
                https_proxy: Some("http://127.0.0.1:7891".to_string()),
                no_proxy: "localhost,127.0.0.1,::1,.local,169.254.0.0/16,192.168.0.0/16"
                    .to_string(),
            })
        );
        let socks_only = "<dictionary> {\n  HTTPEnable : 0\n  SOCKSEnable : 1\n  SOCKSPort : 1080\n  SOCKSProxy : ::1\n}";
        let resolved = parse_macos_scutil_proxy(socks_only).expect("socks");
        assert_eq!(resolved.http_proxy.as_deref(), Some("socks5://[::1]:1080"));
        assert_eq!(resolved.https_proxy, resolved.http_proxy);
        assert_eq!(parse_macos_scutil_proxy("<dictionary> {\n  FTPPassive : 1\n}"), None);
        assert_eq!(
            parse_macos_scutil_proxy("  HTTPEnable : 1\n  HTTPProxy : a;whoami\n  HTTPPort : 1"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn login_shell_path_ignores_startup_noise_and_merges_without_duplicates() {
        let out = format!("welcome\nPATH=/noise\n{LOGIN_SHELL_ENV_MARKER}\nHOME=/Users/a\nPATH=/n/bin:/usr/bin\n");
        assert_eq!(parse_login_shell_path(&out).as_deref(), Some("/n/bin:/usr/bin"));
        assert_eq!(parse_login_shell_path("PATH=/usr/bin"), None);
        let merged = merge_path_entries(
            ["/n/bin", "relative", "/usr/bin", "/n/bin", ""].map(std::path::PathBuf::from),
        );
        assert_eq!(merged, ["/n/bin", "/usr/bin"].map(std::path::PathBuf::from));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn login_shell_path_query_returns_absolute_entries() {
        let path = query_login_shell_path(std::time::Duration::from_secs(10)).expect("shell PATH");
        assert!(path.split(':').any(|p| p == "/usr/bin"));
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
