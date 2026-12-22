#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod catalog_sync;
pub(crate) mod cli_process;
pub mod credentials;
pub mod error;
pub mod otlp;
pub mod providers;
pub mod quota_refresh;
pub mod sync_client;
pub mod sync_provision;
pub mod watcher;

pub use catalog_sync::{
    sync_catalog_and_rate, sync_catalog_and_rate_with_endpoints, sync_catalog_and_rate_with_fetcher,
    CatalogSyncEndpoints, ReqwestTextFetcher, TextHttpFetcher,
};
#[cfg(target_os = "macos")]
pub use cli_process::hydrate_gui_path;
pub use cli_process::is_fullscreen_busy;
pub use credentials::{CredentialManager, MemoryCredentialStore, OsKeyringStore};
pub use error::{CollectorError, CollectorResult};
pub use otlp::{start_loopback_otlp_server, validate_loopback_addr, OtlpServerHandle};
pub use providers::cli_login::{
    CliLoginSessionManager, CliLoginSessionState, CliLoginSessionStatus,
};
pub use providers::{bump_provider_auth_epoch, current_provider_auth_epoch};
pub use providers::official_api::{
    is_cli_auth_pause_error, refresh_cli_quota_with_runner, refresh_provider_balance,
    refresh_provider_balance_force, refresh_provider_balance_with_fetcher, AuthHttpFetcher,
    BalanceApiEndpoints, BalanceRefreshOutcome, ReqwestAuthFetcher, BALANCE_COOLDOWN_MS,
};
pub use sync_client::{
    apply_sync_pairing, build_sync_pairing_uri, clear_sync_credentials, has_sync_credentials,
    normalize_worker_url, parse_sync_pairing_link, read_sync_status_view, run_sync_cycle_once, save_sync_connection,
    run_sync_cycle_with_transport, set_sync_credentials, worker_url_host, LiveConnection, ReqwestSyncTransport,
    SseByteStream, SyncBoxFuture, SyncClientHandle, SyncHttpTransport, SyncPairingPayload,
    SyncConnection, SyncRunReport, SyncStatusView, SYNC_BEARER_TOKEN_KEY,
    SYNC_CF_API_TOKEN_KEY, SYNC_E2EE_PASSPHRASE_KEY,
};
pub use sync_provision::{
    provision_worker, provision_worker_with, provision_worker_with_progress,
    CloudSyncProvisionRequest, CloudflareApiTransport, ProvisionMode, ProvisionProgress,
    ProvisionStep, ProvisionedWorkerArtifacts, WranglerCliRunner, WranglerCmdOutput,
};
pub use watcher::{CollectorCoordinator, ScanReport};

/// Construct a `reqwest::ClientBuilder` after ensuring the `rustls` ring `CryptoProvider`
/// is installed as process default (required by `reqwest` 0.13 `rustls-no-provider`), and
/// propagate the OS system proxy with loopback bypass when no explicit proxy env var is set.
pub(crate) fn http_client_builder() -> reqwest::ClientBuilder {
    let (builder, _) = http_client_builder_with_proxy_key();
    builder
}

fn http_client_builder_with_proxy_key() -> (reqwest::ClientBuilder, String) {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    let mut builder = reqwest::Client::builder();
    let mut proxy_key = String::from("env");
    if !cli_process::has_explicit_proxy_env_in(std::env::vars_os()) {
        if let Some(sys_proxy) = cli_process::resolve_os_system_proxy() {
            proxy_key = format!(
                "{:?}|{:?}|{}",
                sys_proxy.http_proxy, sys_proxy.https_proxy, sys_proxy.no_proxy
            );
            let no_proxy = reqwest::NoProxy::from_string(&sys_proxy.no_proxy);
            if let Some(http_url) = sys_proxy.http_proxy {
                if let Ok(proxy) = reqwest::Proxy::http(&http_url) {
                    builder = builder.proxy(proxy.no_proxy(no_proxy.clone()));
                }
            }
            if let Some(https_url) = sys_proxy.https_proxy {
                if let Ok(proxy) = reqwest::Proxy::https(&https_url) {
                    builder = builder.proxy(proxy.no_proxy(no_proxy));
                }
            }
        } else {
            proxy_key = String::from("direct");
        }
    }
    (builder, proxy_key)
}

/// Shared proxy-aware `reqwest::Client` pool keyed by `(timeout_secs, proxy_fingerprint)` so
/// periodic balance/catalog polls reuse TLS sessions and HTTP/2 connections instead of creating
/// a brand-new client pool on every poll.
pub(crate) fn shared_http_client(timeout_secs: u64) -> Result<reqwest::Client, reqwest::Error> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    static CLIENTS: OnceLock<Mutex<HashMap<(u64, String), reqwest::Client>>> = OnceLock::new();
    let (builder, proxy_key) = http_client_builder_with_proxy_key();
    let cache_key = (timeout_secs, proxy_key);
    let pool = CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = pool.lock() {
        if let Some(existing) = guard.get(&cache_key) {
            return Ok(existing.clone());
        }
    }
    let client = builder
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .user_agent(concat!("TokenVane/", env!("CARGO_PKG_VERSION")))
        .build()?;
    if let Ok(mut guard) = pool.lock() {
        if guard.len() > 8 {
            guard.clear();
        }
        guard.insert(cache_key, client.clone());
    }
    Ok(client)
}

#[cfg(test)]
mod tests {
    #[test]
    fn http_client_builder_installs_rustls_provider_without_panic() {
        let client = super::http_client_builder().build();
        assert!(client.is_ok(), "reqwest client should build with ring provider");
    }

    #[tokio::test]
    async fn loopback_requests_bypass_configured_system_proxy() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 512];
                let _ = stream.read(&mut req_buf);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });

        let no_proxy = reqwest::NoProxy::from_string(&super::cli_process::normalize_windows_proxy_override(None));
        let unreachable_proxy = reqwest::Proxy::http("http://127.0.0.1:1")
            .expect("valid dummy proxy")
            .no_proxy(no_proxy);
        let client = super::http_client_builder()
            .proxy(unreachable_proxy)
            .build()
            .expect("build proxy-aware client");

        let resp = client
            .get(format!("http://{addr}/health"))
            .send()
            .await
            .expect("loopback request should bypass proxy");
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.text().await.expect("body"), "ok");
        let _ = srv.join();
    }
}
