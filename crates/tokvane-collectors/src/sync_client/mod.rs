mod live;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{compiler_fence, AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Mutex, Notify, OwnedMutexGuard};
use tokio::time::Instant;
use tokvane_core::domain::{
    EncryptedSyncEnvelopeV1, SyncConfigState, SyncDeletedHourlyBucket, SyncEnvelopeV1,
    SyncHourlyDelta,
};
use tokvane_core::storage::{split_sync_envelope_batches, MAX_SYNC_BUCKETS_PER_ENVELOPE};
use tokvane_core::sync_crypto::{
    clear_key_cache, decrypt_sync_envelope_v1_cached, derive_e2ee_key,
    encrypt_sync_envelope_v1_with_key, generate_kdf_salt_hex,
};
use tokvane_core::{CoreResult, Storage};

use live::LiveEnd;

use crate::credentials::CredentialManager;
use crate::error::{CollectorError, CollectorResult};

pub const SYNC_BEARER_TOKEN_KEY: &str = "__cloud_sync_bearer_token__";
pub const SYNC_E2EE_PASSPHRASE_KEY: &str = "__cloud_sync_e2ee_passphrase__";
pub const SYNC_CF_API_TOKEN_KEY: &str = "__cloud_sync_cf_api_token__";

const PUSH_DEBOUNCE_SECS: u64 = 3;
/// Steady changes may hold an upload back this long at most.
const PUSH_DEBOUNCE_MAX: Duration = Duration::from_secs(15);
/// Shortest gap between automatic uploads, so a busy day stays within the Worker's free quota.
const AUTO_PUSH_MIN_INTERVAL: Duration = Duration::from_secs(60);
/// How long quota readings may stay unsent when only their time has moved on.
const SNAPSHOT_TIME_REFRESH: Duration = Duration::from_secs(15 * 60);
const SSE_BACKOFF_SECS: [u64; 4] = [2, 5, 15, 60];
/// A stream that lasted this long counts as working, so the next reconnect starts quickly again.
const SSE_STABLE_AFTER: Duration = Duration::from_secs(60);
/// An event stream is given up after this long to see whether the live channel works by now.
const SSE_MAX_AGE: Duration = Duration::from_secs(15 * 60);
/// Failed attempts at the live channel before the event stream fills in.
const LIVE_ATTEMPTS: usize = 3;
const MAX_PULL_PAGES: usize = 10;
/// Largest integer the JavaScript Worker represents exactly; pulling after it returns nothing.
const MAX_SAFE_SEQ: i64 = 9_007_199_254_740_991;
const SSE_IDLE_TIMEOUT_SECS: u64 = 65;

pub use live::LiveConnection;

pub type SyncBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Stream abstraction yielding raw SSE chunk bytes so SSE reconnect & parsing can run offline in tests.
pub trait SseByteStream: Send {
    fn next_chunk(&mut self) -> SyncBoxFuture<'_, CollectorResult<Option<Vec<u8>>>>;
}

/// Transport abstraction over Cloudflare Worker HTTP & SSE endpoints.
pub trait SyncHttpTransport: Send + Sync {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
        json_body: &'a str,
    ) -> SyncBoxFuture<'a, CollectorResult<(u16, String)>>;

    fn get_with_bearer<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> SyncBoxFuture<'a, CollectorResult<(u16, String)>>;

    fn open_sse_stream<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> SyncBoxFuture<'a, CollectorResult<(u16, Box<dyn SseByteStream>)>>;

    /// Open the two-way live channel. `None` with the HTTP status if the Worker refuses it, which
    /// every Worker from before the channel existed does.
    fn open_live<'a>(
        &'a self,
        _url: &'a str,
        _bearer_token: &'a str,
    ) -> SyncBoxFuture<'a, CollectorResult<(u16, Option<LiveConnection>)>> {
        Box::pin(async { Ok((404, None)) })
    }
}

struct ReqwestSseStream {
    response: reqwest::Response,
}

impl SseByteStream for ReqwestSseStream {
    fn next_chunk(&mut self) -> SyncBoxFuture<'_, CollectorResult<Option<Vec<u8>>>> {
        Box::pin(async move {
            match self.response.chunk().await {
                Ok(Some(bytes)) => Ok(Some(bytes.to_vec())),
                Ok(None) => Ok(None),
                Err(err) => Err(CollectorError::Http(err)),
            }
        })
    }
}

/// Production HTTP + SSE transport backed by lazily initialized `reqwest::Client` instances
/// so startup pays zero TLS / OS-proxy overhead when Cloud Sync is disabled.
#[derive(Clone, Default)]
pub struct ReqwestSyncTransport {
    http_client: Arc<OnceLock<reqwest::Client>>,
    sse_client: Arc<OnceLock<reqwest::Client>>,
    live_client: Arc<OnceLock<reqwest::Client>>,
}

impl ReqwestSyncTransport {
    pub fn new() -> CollectorResult<Self> {
        Ok(Self::default())
    }

    fn http(&self) -> CollectorResult<&reqwest::Client> {
        if let Some(c) = self.http_client.get() {
            return Ok(c);
        }
        let built = crate::http_client_builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .user_agent(concat!("TokenVane/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let _ = self.http_client.set(built);
        self.http_client
            .get()
            .ok_or_else(|| CollectorError::Compliance("HTTP sync client init failed".to_string()))
    }

    fn sse(&self) -> CollectorResult<&reqwest::Client> {
        if let Some(c) = self.sse_client.get() {
            return Ok(c);
        }
        let built = crate::http_client_builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("TokenVane-SSE/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let _ = self.sse_client.set(built);
        self.sse_client
            .get()
            .ok_or_else(|| CollectorError::Compliance("SSE sync client init failed".to_string()))
    }

    fn live(&self) -> CollectorResult<&reqwest::Client> {
        if let Some(c) = self.live_client.get() {
            return Ok(c);
        }
        // Only HTTP/1.1 connections can be upgraded to a WebSocket.
        let built = crate::http_client_builder()
            .http1_only()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("TokenVane-Live/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let _ = self.live_client.set(built);
        self.live_client
            .get()
            .ok_or_else(|| CollectorError::Compliance("Live sync client init failed".to_string()))
    }
}

impl SyncHttpTransport for ReqwestSyncTransport {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
        json_body: &'a str,
    ) -> SyncBoxFuture<'a, CollectorResult<(u16, String)>> {
        Box::pin(async move {
            let client = self.http()?;
            let resp = client
                .post(url)
                .bearer_auth(bearer_token)
                .header("Content-Type", "application/json")
                .body(json_body.to_string())
                .send()
                .await?;
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            Ok((status, text))
        })
    }

    fn get_with_bearer<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> SyncBoxFuture<'a, CollectorResult<(u16, String)>> {
        Box::pin(async move {
            let client = self.http()?;
            let resp = client
                .get(url)
                .bearer_auth(bearer_token)
                .header("Accept", "application/json")
                .send()
                .await?;
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            Ok((status, text))
        })
    }

    fn open_sse_stream<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> SyncBoxFuture<'a, CollectorResult<(u16, Box<dyn SseByteStream>)>> {
        Box::pin(async move {
            let client = self.sse()?;
            let resp = client
                .get(url)
                .bearer_auth(bearer_token)
                .header("Accept", "text/event-stream")
                .send()
                .await?;
            let status = resp.status().as_u16();
            Ok((status, Box::new(ReqwestSseStream { response: resp }) as Box<dyn SseByteStream>))
        })
    }

    fn open_live<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> SyncBoxFuture<'a, CollectorResult<(u16, Option<LiveConnection>)>> {
        Box::pin(async move {
            let client = self.live()?;
            live::connect(client, url, bearer_token).await
        })
    }
}

/// Persistent + runtime sync status DTO returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusView {
    pub enabled: bool,
    pub worker_url: Option<String>,
    pub e2ee_enabled: bool,
    pub e2ee_kdf_salt_hex: Option<String>,
    pub has_bearer_token: bool,
    pub has_e2ee_passphrase: bool,
    #[serde(default)]
    pub has_cf_api_token: bool,
    pub sse_connected: bool,
    pub last_push_watermark_ms: i64,
    pub last_pull_watermark_ms: i64,
    pub last_sync_at_ms: Option<i64>,
    pub last_sync_error: Option<String>,
    pub updated_at_ms: i64,
}

/// Summary returned after one push+pull synchronization cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRunReport {
    pub pushed_hourly_deltas: usize,
    #[serde(default)]
    pub pushed_deleted_buckets: usize,
    pub pushed_subscriptions: usize,
    pub pulled_items: usize,
    pub applied_hourly_buckets: usize,
    #[serde(default)]
    pub deleted_hourly_buckets: usize,
    pub applied_subscriptions: usize,
    pub server_seq_ms: Option<i64>,
    pub synced_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SyncPushRequestV1 {
    mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    envelope: Option<SyncEnvelopeV1>,
    #[serde(skip_serializing_if = "Option::is_none")]
    encrypted_envelope: Option<EncryptedSyncEnvelopeV1>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    replace_device_rollups: bool,
    /// Store and announce the snapshots even if they equal the Worker's: other devices may have
    /// seen different ones live in between.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    refresh_snapshots: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct SyncPushResponseV1 {
    ok: bool,
    server_seq_ms: i64,
    #[serde(default)]
    rollup_replace_supported: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct SyncPullItemV1 {
    mode: String,
    #[allow(dead_code)]
    seq_ms: i64,
    #[allow(dead_code)]
    device_id: String,
    envelope: Option<SyncEnvelopeV1>,
    encrypted_envelope: Option<EncryptedSyncEnvelopeV1>,
}

#[derive(Debug, Clone, Deserialize)]
struct SyncPullResponseV1 {
    ok: bool,
    server_seq_ms: i64,
    next_since_ms: i64,
    has_more: bool,
    items: Vec<SyncPullItemV1>,
}

/// Longest a change to a bucket may take from its timestamp to being visible in the database.
const COMMIT_DELAY_MAX_MS: i64 = 5_000;

#[derive(Debug, Clone, Deserialize)]
struct SseUpdateEvent {
    #[allow(dead_code)]
    seq_ms: i64,
    device_id: String,
}

/// Store non-empty cloud sync secrets inside the OS native credential manager.
pub fn set_sync_credentials(
    credentials: &dyn CredentialManager,
    bearer_token: Option<&str>,
    e2ee_passphrase: Option<&str>,
) -> CollectorResult<()> {
    if let Some(tok) = bearer_token.map(str::trim).filter(|s| !s.is_empty()) {
        credentials.set_api_key(SYNC_BEARER_TOKEN_KEY, tok)?;
    }
    if let Some(pass) = e2ee_passphrase.map(str::trim).filter(|s| !s.is_empty()) {
        credentials.set_api_key(SYNC_E2EE_PASSPHRASE_KEY, pass)?;
    }
    Ok(())
}

/// The Worker this device syncs with. Secrets left empty keep the saved ones, but only as long as
/// the address stays the same.
#[derive(Debug, Clone, Default)]
pub struct SyncConnection {
    pub enabled: bool,
    pub worker_url: Option<String>,
    pub bearer_token: Option<String>,
    pub e2ee_enabled: bool,
    pub e2ee_passphrase: Option<String>,
}

/// Switch to `connection` while holding `SyncClientHandle::lock_configuration`. One Worker's token
/// must never reach another, whichever step fails or is the last one to run. So an outdated token
/// goes before anything else changes, and its successor is stored last: without a token nothing is
/// sent.
pub fn save_sync_connection(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    connection: &SyncConnection,
) -> CollectorResult<()> {
    let invalid = |message: &str| Err(CollectorError::Compliance(message.to_string()));
    let given = |secret: &Option<String>| {
        let secret = secret.as_deref().map(str::trim).filter(|s| !s.is_empty());
        secret.map(ToString::to_string)
    };
    let worker_url = match given(&connection.worker_url) {
        Some(url) => Some(normalize_worker_url(Some(&url))?),
        None if connection.enabled => return invalid("请填写 Worker 服务地址"),
        None => None,
    };
    let cfg = storage.get_sync_config_state()?;
    let old_token = credentials.get_api_key(SYNC_BEARER_TOKEN_KEY)?;
    let old_passphrase = credentials.get_api_key(SYNC_E2EE_PASSPHRASE_KEY)?;
    let switches = worker_url.is_some() && worker_url != cfg.worker_url;
    let keep = |old: &Option<String>| given(old).filter(|_| !switches);
    let token = given(&connection.bearer_token);
    let passphrase = given(&connection.e2ee_passphrase).or_else(|| keep(&old_passphrase));
    if connection.enabled && token.is_none() && keep(&old_token).is_none() {
        return invalid(if given(&old_token).is_some() {
            "Worker 地址已更换，请填写新 Worker 的访问令牌"
        } else {
            "请填写或生成访问令牌 (SYNC_TOKEN)"
        });
    }
    if connection.enabled && connection.e2ee_enabled && passphrase.is_none() {
        return invalid("开启端到端加密时请填写或生成加密口令");
    }
    let token_outdated = old_token.is_some() && (switches || token.is_some() && token != given(&old_token));
    let passphrase_changed = passphrase != given(&old_passphrase);
    let salt = match given(&cfg.e2ee_kdf_salt_hex) {
        None if connection.e2ee_enabled => Some(generate_kdf_salt_hex()?),
        _ => None,
    };

    let write = || -> CollectorResult<()> {
        if token_outdated {
            credentials.delete_api_key(SYNC_BEARER_TOKEN_KEY)?;
        }
        if passphrase_changed {
            if connection.e2ee_enabled {
                // What the Worker holds is unreadable with a new passphrase.
                storage.request_full_rollup_push(Utc::now().timestamp_millis())?;
            }
            match &passphrase {
                Some(passphrase) => credentials.set_api_key(SYNC_E2EE_PASSPHRASE_KEY, passphrase)?,
                None => credentials.delete_api_key(SYNC_E2EE_PASSPHRASE_KEY)?,
            }
        }
        storage.update_sync_config_state(
            connection.enabled,
            worker_url.as_deref(),
            connection.e2ee_enabled,
            salt.as_deref(),
        )?;
        Ok(())
    };
    if let Err(err) = write() {
        // Keep the old Worker usable, unless its address is already gone.
        let is_old_address = storage
            .get_sync_config_state()
            .is_ok_and(|current| current.worker_url == cfg.worker_url);
        if is_old_address {
            let restored = match &old_passphrase {
                Some(old) if passphrase_changed => {
                    credentials.set_api_key(SYNC_E2EE_PASSPHRASE_KEY, old)
                }
                None if passphrase_changed => credentials.delete_api_key(SYNC_E2EE_PASSPHRASE_KEY),
                _ => Ok(()),
            }
            .and_then(|()| match &old_token {
                Some(old) if token_outdated => credentials.set_api_key(SYNC_BEARER_TOKEN_KEY, old),
                _ => Ok(()),
            });
            if let Err(err) = restored {
                tracing::warn!("failed to restore cloud sync credentials: {err}");
            }
        }
        return Err(err);
    }
    match token {
        Some(token) if token_outdated || old_token.is_none() => {
            credentials.set_api_key(SYNC_BEARER_TOKEN_KEY, &token)
        }
        _ => Ok(()),
    }
}

/// Remove cloud sync Bearer token, E2EE passphrase, and Cloudflare API token from the OS credential store.
pub fn clear_sync_credentials(credentials: &dyn CredentialManager) -> CollectorResult<()> {
    credentials.delete_api_key(SYNC_BEARER_TOKEN_KEY)?;
    credentials.delete_api_key(SYNC_E2EE_PASSPHRASE_KEY)?;
    credentials.delete_api_key(SYNC_CF_API_TOKEN_KEY)?;
    Ok(())
}

/// Check whether cloud sync Bearer token and E2EE passphrase exist in the OS credential store.
pub fn has_sync_credentials(credentials: &dyn CredentialManager) -> CollectorResult<(bool, bool)> {
    Ok((
        credentials.has_api_key(SYNC_BEARER_TOKEN_KEY)?,
        credentials.has_api_key(SYNC_E2EE_PASSPHRASE_KEY)?,
    ))
}

pub fn normalize_worker_url(raw: Option<&str>) -> CollectorResult<String> {
    let trimmed = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CollectorError::Compliance("Cloud sync Worker URL is not configured".to_string())
        })?;
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| {
        CollectorError::Compliance(format!("Invalid Cloud sync Worker URL '{trimmed}': {e}"))
    })?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(CollectorError::Compliance(
            "Cloud sync Worker URL must start with http:// or https://".to_string(),
        ));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// Build a compact `tokenvane://pair?...` deep-link URI for mobile QR/clipboard onboarding.
pub fn build_sync_pairing_uri(
    worker_url: &str,
    bearer_token: &str,
    e2ee_enabled: bool,
    e2ee_passphrase: Option<&str>,
) -> CollectorResult<String> {
    let clean_url = normalize_worker_url(Some(worker_url))?;
    let clean_token = bearer_token.trim();
    if clean_token.is_empty() {
        return Err(CollectorError::Compliance(
            "Cloud sync Bearer token is required to build pairing URI".to_string(),
        ));
    }
    let mut uri = reqwest::Url::parse("tokenvane://pair")
        .map_err(|e| CollectorError::Compliance(format!("Failed to initialize pairing URI: {e}")))?;
    {
        let mut qp = uri.query_pairs_mut();
        qp.append_pair("v", "1");
        qp.append_pair("url", &clean_url);
        qp.append_pair("token", clean_token);
        qp.append_pair("e2ee", if e2ee_enabled { "1" } else { "0" });
        if e2ee_enabled {
            if let Some(pass) = e2ee_passphrase.map(str::trim).filter(|s| !s.is_empty()) {
                qp.append_pair("key", pass);
            }
        }
    }
    // Encode spaces as `%20` rather than `+`: iOS `URLComponents` keeps `+` literal.
    let query = uri.query().unwrap_or_default().replace('+', "%20");
    uri.set_query(Some(&query));
    Ok(uri.to_string())
}

/// Validated contents of a pairing link copied from another device. Holds secrets, so it
/// deliberately does not implement `Debug`.
#[derive(Clone)]
pub struct SyncPairingPayload {
    pub worker_url: String,
    pub bearer_token: String,
    pub e2ee_enabled: bool,
    pub e2ee_passphrase: Option<String>,
}

impl SyncPairingPayload {
    /// Worker host (with a non-default port) for display.
    pub fn worker_host(&self) -> String {
        worker_url_host(&self.worker_url)
    }
}

/// Host part of a Worker URL for display, falling back to the raw value.
pub fn worker_url_host(worker_url: &str) -> String {
    reqwest::Url::parse(worker_url)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?.to_string();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_else(|| worker_url.to_string())
}

/// Parse a `tokenvane://pair?...` link or its JSON form, mirroring iOS `DesktopPairingPayload.parse`.
pub fn parse_sync_pairing_link(raw: &str) -> CollectorResult<SyncPairingPayload> {
    #[derive(Deserialize)]
    struct PairingJson {
        v: i64,
        url: String,
        token: String,
        e2ee: bool,
        key: Option<String>,
    }

    let invalid =
        || CollectorError::Compliance("未识别到有效的 TokenVane 配对链接".to_string());
    let trimmed = raw.trim();
    let payload = if trimmed.starts_with('{') {
        serde_json::from_str::<PairingJson>(trimmed).map_err(|_| invalid())?
    } else {
        let mut uri = reqwest::Url::parse(trimmed).map_err(|_| invalid())?;
        if !matches!(uri.scheme(), "tokenvane" | "tokentracker")
            || !uri.host_str().is_some_and(|h| h.eq_ignore_ascii_case("pair"))
        {
            return Err(invalid());
        }
        // Links made by iOS may contain a literal `+`, which form decoding would turn into a space.
        let query = uri.query().ok_or_else(invalid)?.replace('+', "%2B");
        uri.set_query(Some(&query));
        let map: std::collections::HashMap<String, String> = uri
            .query_pairs()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.into_owned()))
            .collect();
        let pick = |long: &str, short: &str| map.get(long).or_else(|| map.get(short)).cloned();
        PairingJson {
            v: map.get("v").map_or(Some(1), |v| v.parse().ok()).unwrap_or(0),
            url: pick("url", "u").unwrap_or_default(),
            token: pick("token", "t").unwrap_or_default(),
            e2ee: matches!(
                pick("e2ee", "e").unwrap_or_default().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            ),
            key: pick("key", "k"),
        }
    };

    if payload.v != 1 {
        return Err(CollectorError::Compliance(format!(
            "需更新 TokenVane 以支持 v{} 配对链接",
            payload.v
        )));
    }
    let worker_url = normalize_worker_url(Some(&payload.url)).map_err(|_| invalid())?;
    let parsed_url = reqwest::Url::parse(&worker_url).map_err(|_| invalid())?;
    let is_loopback = matches!(parsed_url.host_str(), Some("127.0.0.1" | "localhost"));
    if parsed_url.scheme() != "https" && !is_loopback {
        return Err(CollectorError::Compliance(
            "配对链接中的 Worker 地址需为 https://".to_string(),
        ));
    }
    let bearer_token = payload.token.trim().to_string();
    if bearer_token.is_empty() {
        return Err(CollectorError::Compliance(
            "配对链接缺少访问令牌，请重新复制".to_string(),
        ));
    }
    let e2ee_passphrase = payload
        .key
        .map(|k| k.trim().to_string())
        .filter(|k| payload.e2ee && !k.is_empty());
    Ok(SyncPairingPayload {
        worker_url,
        bearer_token,
        e2ee_enabled: payload.e2ee,
        e2ee_passphrase,
    })
}

/// Store the secrets and configuration from a pairing link and enable cloud sync.
/// Nothing is changed when the link cannot produce a working configuration.
pub fn apply_sync_pairing(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    pairing: &SyncPairingPayload,
) -> CollectorResult<()> {
    let cfg = storage.get_sync_config_state()?;
    if pairing.e2ee_enabled && pairing.e2ee_passphrase.is_none() {
        // A passphrase saved for another Worker would upload data the other devices cannot read.
        let can_reuse_stored = cfg.worker_url.as_deref() == Some(pairing.worker_url.as_str())
            && credentials.has_api_key(SYNC_E2EE_PASSPHRASE_KEY)?;
        if !can_reuse_stored {
            return Err(CollectorError::Compliance(
                "配对链接不含加密口令，请在原设备勾选「配对码包含口令」后重新复制".to_string(),
            ));
        }
    }
    storage.request_full_rollup_push(Utc::now().timestamp_millis())?;
    save_sync_connection(
        storage,
        credentials,
        &SyncConnection {
            enabled: true,
            worker_url: Some(pairing.worker_url.clone()),
            bearer_token: Some(pairing.bearer_token.clone()),
            e2ee_enabled: pairing.e2ee_enabled,
            e2ee_passphrase: pairing.e2ee_passphrase.clone(),
        },
    )
}

fn extract_http_error_message(body_text: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body_text) {
        if let Some(msg) = val.get("message").and_then(|v| v.as_str()) {
            return msg.to_string();
        }
        if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
            return err.to_string();
        }
    }
    let trimmed = body_text.trim();
    if trimmed.is_empty() {
        "empty error response".to_string()
    } else {
        trimmed.chars().take(200).collect()
    }
}

/// What a sync cycle uploads before it pulls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushMode {
    /// Only pull. Reacting to another device's upload must never upload in turn: that would
    /// notify the other device, which would answer again, without end.
    Skip,
    IfChanged,
    Force,
}

/// Quota and balance snapshots the Worker is known to hold. They carry no watermark of their own,
/// so this is what tells changed ones from unchanged ones.
struct PushedSnapshots {
    values: String,
    with_times: String,
    at: Instant,
}

#[derive(Default)]
struct PushState {
    /// `None` while the Worker's copy is unknown: before the first upload, and after one whose
    /// answer never arrived.
    known: Option<PushedSnapshots>,
    /// Viewers were sent snapshots live that the Worker did not hold. Even if these return to the
    /// stored values, one more upload has to correct the viewers.
    viewers_ahead: bool,
}

type LastPushedSnapshots = StdMutex<PushState>;

impl PushedSnapshots {
    fn of(envelope: &SyncEnvelopeV1) -> CollectorResult<Self> {
        let name = &envelope.device_display_name;
        let mut subscriptions = envelope.subscription_snapshots.clone();
        let mut payg = envelope.payg_snapshots.clone();
        let with_times = serde_json::to_string(&(name, &subscriptions, &payg))?;
        for snapshot in &mut subscriptions {
            snapshot.observed_at_ms = None;
        }
        for snapshot in &mut payg {
            snapshot.fetched_at_ms = None;
            snapshot.updated_at_ms = 0;
        }
        Ok(Self {
            values: serde_json::to_string(&(name, &subscriptions, &payg))?,
            with_times,
            at: Instant::now(),
        })
    }

    /// Reading times matter too, since devices sharing an account show the latest reading, but a
    /// new time alone is not worth an upload each time.
    fn needs_upload_after(&self, known: &Self) -> bool {
        self.values != known.values
            || (self.with_times != known.with_times
                && known.at.elapsed() >= SNAPSHOT_TIME_REFRESH)
    }
}

/// Execute one synchronous push+pull cycle using the default production reqwest transport.
pub async fn run_sync_cycle_once(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    force_push: bool,
) -> CollectorResult<SyncRunReport> {
    let transport = ReqwestSyncTransport::new()?;
    run_sync_cycle_with_transport(storage, credentials, &transport, force_push).await
}

/// Execute one synchronous push+pull cycle using a pluggable transport (live reqwest or mock).
pub async fn run_sync_cycle_with_transport(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    transport: &dyn SyncHttpTransport,
    force_push: bool,
) -> CollectorResult<SyncRunReport> {
    let push_mode = if force_push {
        PushMode::Force
    } else {
        PushMode::IfChanged
    };
    run_sync_cycle(
        storage,
        credentials,
        transport,
        push_mode,
        &LastPushedSnapshots::default(),
    )
    .await
}

async fn run_sync_cycle(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    transport: &dyn SyncHttpTransport,
    push_mode: PushMode,
    last_pushed: &LastPushedSnapshots,
) -> CollectorResult<SyncRunReport> {
    let res = try_run_sync_cycle(storage, credentials, transport, push_mode, last_pushed).await;
    if let Err(ref err) = res {
        let now_ms = Utc::now().timestamp_millis();
        let _ = storage.record_sync_error(Some(&err.to_string()), now_ms);
    }
    res
}

async fn try_run_sync_cycle(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    transport: &dyn SyncHttpTransport,
    push_mode: PushMode,
    last_pushed: &LastPushedSnapshots,
) -> CollectorResult<SyncRunReport> {
    let cfg = storage.get_sync_config_state()?;
    let worker_url = normalize_worker_url(cfg.worker_url.as_deref())?;
    let bearer_token = credentials
        .get_api_key(SYNC_BEARER_TOKEN_KEY)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CollectorError::Compliance(
                "Cloud sync Bearer token is not configured in OS keyring".to_string(),
            )
        })?;

    let local_device = storage.local_device()?;
    let now_ms = Utc::now().timestamp_millis();

    let (e2ee_passphrase, e2ee_salt_hex) = if cfg.e2ee_enabled {
        let pass = credentials
            .get_api_key(SYNC_E2EE_PASSPHRASE_KEY)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CollectorError::Compliance(
                    "E2EE is enabled but sync passphrase is missing in OS keyring".to_string(),
                )
            })?;
        let salt = match cfg
            .e2ee_kdf_salt_hex
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(existing) => existing.to_string(),
            None => {
                let generated = generate_kdf_salt_hex()?;
                storage.update_sync_config_state(
                    cfg.enabled,
                    Some(&worker_url),
                    true,
                    Some(&generated),
                )?;
                generated
            }
        };
        (Some(pass), Some(salt))
    } else {
        (None, None)
    };

    let mut report = SyncRunReport {
        synced_at_ms: now_ms,
        ..SyncRunReport::default()
    };

    // 1. Incremental or Full-Replacement Push Phase
    if push_mode != PushMode::Skip {
        push_local_changes(
            storage,
            transport,
            &cfg,
            &worker_url,
            &bearer_token,
            e2ee_passphrase.as_deref().zip(e2ee_salt_hex.as_deref()),
            push_mode == PushMode::Force,
            last_pushed,
            &mut report,
        )
        .await?;
    }

    // 2. Incremental Pull Phase
    let pull_summary = pull_remote_delta_pages(
        storage,
        credentials,
        transport,
        &worker_url,
        &bearer_token,
        &local_device.device_id,
        cfg.last_pull_watermark_ms,
        cfg.pull_history_since_ms,
        e2ee_passphrase.as_deref(),
    )
    .await?;

    report.pulled_items = pull_summary.pulled_items;
    report.applied_hourly_buckets = pull_summary.applied_hourly_buckets;
    report.deleted_hourly_buckets = pull_summary.deleted_hourly_buckets;
    report.applied_subscriptions = pull_summary.applied_subscriptions;
    if pull_summary.server_seq_ms.is_some() {
        report.server_seq_ms = pull_summary.server_seq_ms;
    }

    Ok(report)
}

#[allow(clippy::too_many_arguments)]
async fn push_local_changes(
    storage: &Storage,
    transport: &dyn SyncHttpTransport,
    cfg: &SyncConfigState,
    worker_url: &str,
    bearer_token: &str,
    e2ee: Option<(&str, &str)>,
    force_push: bool,
    last_pushed: &LastPushedSnapshots,
    report: &mut SyncRunReport,
) -> CollectorResult<()> {
    let now_ms = report.synced_at_ms;
    let needs_full_replace = cfg.last_push_watermark_ms == 0
        || cfg.full_rollup_push_state == 1
        || (force_push && cfg.full_rollup_push_state == 2);
    let push_since = if needs_full_replace {
        0
    } else {
        cfg.last_push_watermark_ms
    };
    let push_epoch = cfg.full_rollup_push_epoch;

    // Checked before the envelope is put together: live numbers sent from here on need an upload
    // of their own.
    {
        let mut state = last_pushed.lock().expect("last pushed lock");
        if std::mem::take(&mut state.viewers_ahead) {
            state.known = None;
        }
    }
    let storage_for_build = storage.clone();
    let envelope = tokio::task::spawn_blocking(move || {
        storage_for_build.build_sync_envelope_v1(push_since, now_ms)
    })
    .await
    .map_err(|e| CollectorError::Compliance(format!("Sync build worker failed: {e}")))??;
    let delta_count = envelope.hourly_deltas.len();
    let deleted_count = envelope.deleted_hourly_buckets.len();
    let sub_count = envelope.subscription_snapshots.len();
    let snapshots = PushedSnapshots::of(&envelope)?;
    let (snapshots_changed, refresh_snapshots) = {
        let state = last_pushed.lock().expect("last pushed lock");
        let known = state.known.as_ref();
        (known.is_none_or(|known| snapshots.needs_upload_after(known)), known.is_none())
    };
    let should_push = force_push
        || needs_full_replace
        || delta_count > 0
        || deleted_count > 0
        || snapshots_changed;

    if should_push {
        // The Worker may store this upload even if its answer gets lost.
        last_pushed.lock().expect("last pushed lock").known = None;
        let recent_since = push_since.max(now_ms - COMMIT_DELAY_MAX_MS);
        let sent_recent_hourly: HashMap<(String, String, i64), SyncHourlyDelta> = envelope
            .hourly_deltas
            .iter()
            .filter(|d| d.updated_at_ms > recent_since)
            .map(|d| ((d.provider_id.clone(), d.model_id.clone(), d.bucket_start_ms), d.clone()))
            .collect();
        let sent_recent_deleted: HashSet<(String, String, i64, i64)> = envelope
            .deleted_hourly_buckets
            .iter()
            .filter(|d| d.deleted_at_ms > recent_since)
            .map(|d| {
                (
                    d.provider_id.clone(),
                    d.model_id.clone(),
                    d.bucket_start_ms,
                    d.deleted_at_ms,
                )
            })
            .collect();
        let batches = split_sync_envelope_batches(
            envelope,
            needs_full_replace,
            MAX_SYNC_BUCKETS_PER_ENVELOPE,
        );
        // Derive the 210k-iteration PBKDF2 key ONCE off the async worker before encrypting batches.
        let mut derived_e2ee_key: Option<([u8; 32], String)> = if let Some((pass, salt)) = e2ee {
            let pass_owned = pass.to_string();
            let salt_owned = salt.to_string();
            let key = tokio::task::spawn_blocking(move || derive_e2ee_key(&pass_owned, &salt_owned))
                .await
                .map_err(|e| CollectorError::Compliance(format!("E2EE KDF worker failed: {e}")))??;
            Some((key, salt.to_string()))
        } else {
            None
        };
        let mut worker_acked_replace = false;
        let mut total_pushed_deltas = 0usize;
        let mut total_pushed_deleted = 0usize;

        let push_result: CollectorResult<()> = async {
            for (batch_idx, batch) in batches.into_iter().enumerate() {
                total_pushed_deltas += batch.hourly_deltas.len();
                total_pushed_deleted += batch.deleted_hourly_buckets.len();
                let replace_device_rollups = batch.replace_all_rollups && derived_e2ee_key.is_some();

                let push_body = if let Some((ref key, ref salt)) = derived_e2ee_key {
                    let seq_ms = now_ms.saturating_add(batch_idx as i64);
                    let encrypted = encrypt_sync_envelope_v1_with_key(&batch, key, salt, seq_ms)?;
                    SyncPushRequestV1 {
                        mode: "e2ee".to_string(),
                        envelope: None,
                        encrypted_envelope: Some(encrypted),
                        replace_device_rollups,
                        refresh_snapshots,
                    }
                } else {
                    SyncPushRequestV1 {
                        mode: "plaintext".to_string(),
                        envelope: Some(batch),
                        encrypted_envelope: None,
                        replace_device_rollups: false,
                        refresh_snapshots,
                    }
                };

                let json_body = serde_json::to_string(&push_body)?;
                let (status, text) = transport
                    .post_json(&format!("{worker_url}/v1/sync/push"), bearer_token, &json_body)
                    .await?;

                if !(200..300).contains(&status) {
                    return Err(CollectorError::Compliance(format!(
                        "Worker sync push rejected (HTTP {status}): {}",
                        extract_http_error_message(&text)
                    )));
                }

                let parsed: SyncPushResponseV1 = serde_json::from_str(&text)?;
                if !parsed.ok {
                    return Err(CollectorError::Compliance(
                        "Worker sync push returned ok=false".to_string(),
                    ));
                }
                if batch_idx == 0 {
                    worker_acked_replace = parsed.rollup_replace_supported;
                }
                report.server_seq_ms = Some(parsed.server_seq_ms);
            }
            Ok(())
        }
        .await;

        if let Some((ref mut key, _)) = derived_e2ee_key {
            key.fill(0);
            compiler_fence(Ordering::SeqCst);
        }
        push_result?;

        report.pushed_hourly_deltas = total_pushed_deltas;
        report.pushed_deleted_buckets = total_pushed_deleted;
        report.pushed_subscriptions = sub_count;
        // A change stamped before this upload may have been committed after it was put together.
        // Query only deltas/tombstones since `recent_since` (skips rebuilding PAYG/subscriptions).
        let storage_for_check = storage.clone();
        let (cur_hourly, cur_deleted): (Vec<SyncHourlyDelta>, Vec<SyncDeletedHourlyBucket>) =
            tokio::task::spawn_blocking(move || {
                storage_for_check.list_local_sync_deltas_since(recent_since)
            })
            .await
            .map_err(|e| CollectorError::Compliance(format!("Sync check worker failed: {e}")))??;
        let missed_hourly = cur_hourly
            .iter()
            .filter(|d| {
                sent_recent_hourly
                    .get(&(d.provider_id.clone(), d.model_id.clone(), d.bucket_start_ms))
                    != Some(*d)
            })
            .map(|d| d.updated_at_ms);
        let missed_deletions = cur_deleted
            .iter()
            .filter(|d| {
                !sent_recent_deleted.contains(&(
                    d.provider_id.clone(),
                    d.model_id.clone(),
                    d.bucket_start_ms,
                    d.deleted_at_ms,
                ))
            })
            .map(|d| d.deleted_at_ms);
        let watermark_ms = missed_hourly
            .chain(missed_deletions)
            .map(|missed_at_ms| missed_at_ms - 1)
            .fold(now_ms, i64::min);
        let storage_for_rec = storage.clone();
        tokio::task::spawn_blocking(move || {
            storage_for_rec.record_sync_push_outcome(
                watermark_ms,
                now_ms,
                needs_full_replace,
                push_epoch,
                worker_acked_replace,
            )
        })
        .await
        .map_err(|e| CollectorError::Compliance(format!("Sync record worker failed: {e}")))??;
        last_pushed.lock().expect("last pushed lock").known = Some(snapshots);
    }
    Ok(())
}

#[derive(Debug, Default)]
struct PullSummary {
    pulled_items: usize,
    applied_hourly_buckets: usize,
    deleted_hourly_buckets: usize,
    applied_subscriptions: usize,
    server_seq_ms: Option<i64>,
}

#[allow(clippy::too_many_arguments)]
async fn pull_remote_delta_pages(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    transport: &dyn SyncHttpTransport,
    worker_url: &str,
    bearer_token: &str,
    local_device_id: &str,
    initial_since_ms: i64,
    initial_history_since_ms: Option<i64>,
    cached_passphrase: Option<&str>,
) -> CollectorResult<PullSummary> {
    let mut summary = PullSummary::default();
    let mut since = initial_since_ms.max(0);
    let history_since = initial_history_since_ms
        .unwrap_or(since)
        .min(since)
        .max(0);
    let mut loaded_passphrase = cached_passphrase.map(ToString::to_string);
    struct KeyCacheGuard(std::collections::HashMap<String, [u8; 32]>);
    impl Drop for KeyCacheGuard {
        fn drop(&mut self) {
            clear_key_cache(&mut self.0);
        }
    }
    let mut key_cache = KeyCacheGuard(std::collections::HashMap::new());

    for _ in 0..MAX_PULL_PAGES {
        let mut pull_url = reqwest::Url::parse(&format!("{worker_url}/v1/sync/pull"))
            .map_err(|e| CollectorError::Compliance(format!("Invalid pull URL: {e}")))?;
        {
            let mut qp = pull_url.query_pairs_mut();
            qp.append_pair("since", &since.to_string())
                .append_pair("exclude_device", local_device_id)
                .append_pair("limit", "100");
            if since != history_since {
                qp.append_pair("history_since", &history_since.to_string());
            }
        }

        let (status, text) = transport
            .get_with_bearer(pull_url.as_str(), bearer_token)
            .await?;

        if !(200..300).contains(&status) {
            return Err(CollectorError::Compliance(format!(
                "Worker sync pull failed (HTTP {status}): {}",
                extract_http_error_message(&text)
            )));
        }

        let parsed: SyncPullResponseV1 = serde_json::from_str(&text)?;
        if !parsed.ok {
            return Err(CollectorError::Compliance(
                "Worker sync pull returned ok=false".to_string(),
            ));
        }

        let now_ms = Utc::now().timestamp_millis();
        summary.server_seq_ms = Some(parsed.server_seq_ms);

        let needs_e2ee_pass = parsed.items.iter().any(|it| it.mode == "e2ee");
        if needs_e2ee_pass && loaded_passphrase.is_none() {
            let from_creds = credentials
                .get_api_key(SYNC_E2EE_PASSPHRASE_KEY)?
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CollectorError::Compliance(
                        "Received E2EE envelope but local passphrase is not configured".to_string(),
                    )
                })?;
            loaded_passphrase = Some(from_creds);
        }

        let item_count = parsed.items.len();
        summary.pulled_items += item_count;
        if item_count > 0 {
            let items = parsed.items;
            let pass_opt = loaded_passphrase.clone();
            let mut moved_cache = std::mem::take(&mut key_cache.0);
            let storage_for_apply = storage.clone();
            let (returned_cache, applied_res) = tokio::task::spawn_blocking(move || {
                let mut decoded: Vec<(SyncEnvelopeV1, bool)> = Vec::with_capacity(items.len());
                for item in items {
                    let is_e2ee = item.mode == "e2ee";
                    let envelope = match item.mode.as_str() {
                        "plaintext" => match item.envelope {
                            Some(env) => env,
                            None => {
                                return (
                                    moved_cache,
                                    Err(CollectorError::Compliance(
                                        "Worker returned plaintext pull item without envelope"
                                            .to_string(),
                                    )),
                                );
                            }
                        },
                        "e2ee" => {
                            let encrypted = match item.encrypted_envelope {
                                Some(enc) => enc,
                                None => {
                                    return (
                                        moved_cache,
                                        Err(CollectorError::Compliance(
                                            "Worker returned e2ee pull item without encrypted_envelope"
                                                .to_string(),
                                        )),
                                    );
                                }
                            };
                            let Some(pass) = pass_opt.as_deref() else {
                                return (
                                    moved_cache,
                                    Err(CollectorError::Compliance(
                                        "Received E2EE envelope but local passphrase is not configured"
                                            .to_string(),
                                    )),
                                );
                            };
                            match decrypt_sync_envelope_v1_cached(&encrypted, pass, &mut moved_cache) {
                                Ok(env) => env,
                                Err(err) => return (moved_cache, Err(err.into())),
                            }
                        }
                        other => {
                            return (
                                moved_cache,
                                Err(CollectorError::Compliance(format!(
                                    "Unsupported pull item mode '{other}'"
                                ))),
                            );
                        }
                    };
                    decoded.push((envelope, is_e2ee));
                }
                let applied = storage_for_apply
                    .apply_remote_envelopes_batch_v1(&decoded, now_ms)
                    .map_err(CollectorError::from);
                (moved_cache, applied)
            })
            .await
            .map_err(|e| CollectorError::Compliance(format!("Sync pull apply worker failed: {e}")))?;
            key_cache.0 = returned_cache;
            for applied in applied_res? {
                summary.applied_hourly_buckets += applied.hourly_buckets_applied;
                summary.deleted_hourly_buckets += applied.hourly_buckets_deleted;
                summary.applied_subscriptions += applied.subscription_snapshots_applied;
            }
        }

        let storage_for_wm = storage.clone();
        let next_since_ms = parsed.next_since_ms;
        let has_more = parsed.has_more;
        let (effective_since, rewound) = tokio::task::spawn_blocking(move || {
            storage_for_wm.record_sync_pull_page_outcome(next_since_ms, has_more, now_ms)
        })
        .await
        .map_err(|e| CollectorError::Compliance(format!("Sync watermark worker failed: {e}")))??;
        if rewound {
            break;
        }
        since = effective_since;

        if !has_more {
            break;
        }
    }

    Ok(summary)
}

/// Manages manual cloud sync, debounced and rate-limited local push, and real-time SSE reconnects.
#[derive(Clone)]
pub struct SyncClientHandle {
    storage: Storage,
    credentials: Arc<dyn CredentialManager>,
    transport: Arc<dyn SyncHttpTransport>,
    sse_connected: Arc<AtomicBool>,
    force_push_pending: Arc<AtomicBool>,
    /// Lets the next automatic upload ignore `AUTO_PUSH_MIN_INTERVAL`.
    skip_push_interval: Arc<AtomicBool>,
    last_push_cycle_at: Arc<StdMutex<Option<Instant>>>,
    last_pushed: Arc<LastPushedSnapshots>,
    /// Why the last upload failed. Pulls in between succeed and would hide it.
    push_error: Arc<StdMutex<Option<String>>>,
    sync_lock: Arc<Mutex<()>>,
    debounce_notify: Arc<Notify>,
    /// Local changes for the live channel, which does not wait for the next upload.
    live_notify: Arc<Notify>,
    /// Whether this app is on screen. Other devices send live numbers only while it is.
    viewing_tx: Arc<watch::Sender<bool>>,
    reconfig_tx: watch::Sender<u64>,
    shutdown_tx: watch::Sender<bool>,
}

impl SyncClientHandle {
    pub fn new(storage: Storage, credentials: Arc<dyn CredentialManager>) -> CollectorResult<Self> {
        let transport: Arc<dyn SyncHttpTransport> = Arc::new(ReqwestSyncTransport::new()?);
        Ok(Self::with_transport(storage, credentials, transport))
    }

    pub fn with_transport(
        storage: Storage,
        credentials: Arc<dyn CredentialManager>,
        transport: Arc<dyn SyncHttpTransport>,
    ) -> Self {
        let (reconfig_tx, _) = watch::channel(0u64);
        let (shutdown_tx, _) = watch::channel(false);

        Self {
            storage,
            credentials,
            transport,
            sse_connected: Arc::new(AtomicBool::new(false)),
            force_push_pending: Arc::new(AtomicBool::new(false)),
            skip_push_interval: Arc::new(AtomicBool::new(false)),
            last_push_cycle_at: Arc::new(StdMutex::new(None)),
            last_pushed: Arc::new(LastPushedSnapshots::default()),
            push_error: Arc::new(StdMutex::new(None)),
            sync_lock: Arc::new(Mutex::new(())),
            debounce_notify: Arc::new(Notify::new()),
            live_notify: Arc::new(Notify::new()),
            viewing_tx: Arc::new(watch::channel(false).0),
            reconfig_tx,
            shutdown_tx,
        }
    }

    pub fn is_sse_connected(&self) -> bool {
        self.sse_connected.load(Ordering::Relaxed)
    }

    pub fn status_view(&self) -> CollectorResult<SyncStatusView> {
        read_sync_status_view(
            &self.storage,
            self.credentials.as_ref(),
            self.is_sse_connected(),
        )
        .map_err(CollectorError::from)
    }

    pub async fn trigger_now(&self) -> CollectorResult<SyncRunReport> {
        self.run_cycle(PushMode::Force).await
    }

    async fn run_cycle(&self, push_mode: PushMode) -> CollectorResult<SyncRunReport> {
        let _guard = self.sync_lock.lock().await;
        let result = run_sync_cycle(
            &self.storage,
            self.credentials.as_ref(),
            self.transport.as_ref(),
            push_mode,
            &self.last_pushed,
        )
        .await;
        let mut push_error = self.push_error.lock().expect("push error lock");
        if push_mode != PushMode::Skip {
            // Failed cycles count too: a Worker that refuses uploads must not be asked more often.
            *self.last_push_cycle_at.lock().expect("push time lock") = Some(Instant::now());
            *push_error = result.as_ref().err().map(ToString::to_string);
        } else if let (Ok(_), Some(message)) = (&result, push_error.as_deref()) {
            let _ = self
                .storage
                .record_sync_error(Some(message), Utc::now().timestamp_millis());
        }
        result
    }

    /// When the next automatic upload may start, if that is still ahead.
    fn next_auto_push_at(&self) -> Option<Instant> {
        if self.skip_push_interval.load(Ordering::SeqCst) {
            return None;
        }
        let last = (*self.last_push_cycle_at.lock().expect("push time lock"))?;
        Some(last + AUTO_PUSH_MIN_INTERVAL).filter(|at| *at > Instant::now())
    }

    /// Wait for the running sync cycle and block new ones while the configuration changes.
    /// Otherwise a cycle that started against the previous Worker could write its watermarks
    /// over the new configuration. Open connections end here as well; they come back once the
    /// returned guard is gone.
    pub async fn lock_configuration(&self) -> OwnedMutexGuard<()> {
        let guard = Arc::clone(&self.sync_lock).lock_owned().await;
        self.reconfig_tx.send_modify(|epoch| *epoch += 1);
        guard
    }

    /// Apply a pairing link. Nothing changes when the Worker rejects its access token; an
    /// unreachable Worker is accepted so pairing also works offline.
    pub async fn connect_pairing(&self, pairing: SyncPairingPayload) -> CollectorResult<()> {
        let probe_url = format!(
            "{}/v1/sync/pull?since={MAX_SAFE_SEQ}&limit=1",
            pairing.worker_url
        );
        if let Ok((401 | 403, _)) = self
            .transport
            .get_with_bearer(&probe_url, &pairing.bearer_token)
            .await
        {
            return Err(CollectorError::Compliance(
                "配对链接中的访问令牌已失效，请在原设备重新复制".to_string(),
            ));
        }
        let guard = self.lock_configuration().await;
        let storage = self.storage.clone();
        let credentials = Arc::clone(&self.credentials);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            apply_sync_pairing(&storage, credentials.as_ref(), &pairing)
        })
        .await
        .map_err(|e| CollectorError::Compliance(format!("应用配对链接失败: {e}")))??;
        self.reconfigure();
        Ok(())
    }

    pub fn notify_local_change(&self) {
        self.live_notify.notify_one();
        self.debounce_notify.notify_one();
    }

    /// Tell the client whether any window showing usage is on screen.
    pub fn set_viewing(&self, viewing: bool) {
        self.viewing_tx.send_if_modified(|current| {
            let changed = *current != viewing;
            *current = viewing;
            changed
        });
    }

    /// Request a forced sync push on the next debounce cycle (e.g. device rename with no new token deltas).
    pub fn notify_force_push(&self) {
        self.force_push_pending.store(true, Ordering::SeqCst);
        self.skip_push_interval.store(true, Ordering::SeqCst);
        self.notify_local_change();
    }

    pub fn reconfigure(&self) {
        self.reconfig_tx.send_modify(|epoch| *epoch += 1);
        self.skip_push_interval.store(true, Ordering::SeqCst);
        self.debounce_notify.notify_one();
    }

    pub fn shutdown(&self) {
        self.sse_connected.store(false, Ordering::Relaxed);
        let _ = self.shutdown_tx.send(true);
    }

    pub fn start_background<F>(&self, on_remote_applied: F)
    where
        F: Fn(&SyncRunReport) + Send + Sync + 'static,
    {
        let callback = Arc::new(on_remote_applied);
        // Upload whatever changed while the app was closed.
        self.notify_local_change();
        self.spawn_debounced_pusher(Arc::clone(&callback));
        self.spawn_remote_listener(callback);
    }

    fn spawn_debounced_pusher<F>(&self, on_remote_applied: Arc<F>)
    where
        F: Fn(&SyncRunReport) + Send + Sync + 'static,
    {
        let client = self.clone();
        let debounce_notify = Arc::clone(&self.debounce_notify);
        let force_push_pending = Arc::clone(&self.force_push_pending);
        let mut shutdown_rx = self.shutdown_tx.subscribe();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = debounce_notify.notified() => {}
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            return;
                        }
                    }
                }

                // Coalesce local burst writes inside a 3s debounce window
                let latest = Instant::now() + PUSH_DEBOUNCE_MAX;
                loop {
                    let quiet = Instant::now() + Duration::from_secs(PUSH_DEBOUNCE_SECS);
                    tokio::select! {
                        biased;
                        _ = tokio::time::sleep_until(quiet.min(latest)) => {
                            break;
                        }
                        _ = debounce_notify.notified() => {
                            continue;
                        }
                        _ = shutdown_rx.changed() => {
                            if *shutdown_rx.borrow() {
                                return;
                            }
                        }
                    }
                }

                // Changes made while waiting all go out together with the next upload.
                while let Some(ready_at) = client.next_auto_push_at() {
                    tokio::select! {
                        _ = tokio::time::sleep_until(ready_at) => {}
                        _ = debounce_notify.notified() => {}
                        _ = shutdown_rx.changed() => {
                            if *shutdown_rx.borrow() {
                                return;
                            }
                        }
                    }
                }
                client.skip_push_interval.store(false, Ordering::SeqCst);

                if matches!(client.storage.get_sync_config_state(), Ok(cfg) if cfg.enabled) {
                    let force_push = force_push_pending.swap(false, Ordering::SeqCst);
                    let push_mode = if force_push {
                        PushMode::Force
                    } else {
                        PushMode::IfChanged
                    };
                    if let Ok(report) = client.run_cycle(push_mode).await {
                        if report.applied_hourly_buckets > 0
                            || report.deleted_hourly_buckets > 0
                            || report.applied_subscriptions > 0
                        {
                            on_remote_applied(&report);
                        }
                    } else {
                        if force_push {
                            force_push_pending.store(true, Ordering::SeqCst);
                        }
                        // Try again once the minimum interval is over.
                        client.notify_local_change();
                    }
                }
            }
        });
    }

    fn spawn_remote_listener<F>(&self, on_remote_applied: Arc<F>)
    where
        F: Fn(&SyncRunReport) + Send + Sync + 'static,
    {
        let client = self.clone();
        let storage = self.storage.clone();
        let credentials = Arc::clone(&self.credentials);
        let transport = Arc::clone(&self.transport);
        let sse_connected = Arc::clone(&self.sse_connected);
        let mut reconfig_rx = self.reconfig_tx.subscribe();
        let mut shutdown_rx = self.shutdown_tx.subscribe();

        tokio::spawn(async move {
            let mut backoff_idx: usize = 0;
            let mut live_failures: usize = 0;

            loop {
                if *shutdown_rx.borrow() {
                    sse_connected.store(false, Ordering::Relaxed);
                    return;
                }

                // Address, token and epoch have to belong together: with the lock held nobody
                // changes them, and every later change shows up on `reconfig_rx`.
                let config_guard = client.sync_lock.lock().await;
                let config_epoch = *reconfig_rx.borrow_and_update();
                let config_ready = (|| -> CollectorResult<Option<(String, String, String)>> {
                    let cfg = storage.get_sync_config_state()?;
                    if !cfg.enabled {
                        return Ok(None);
                    }
                    let worker_url = normalize_worker_url(cfg.worker_url.as_deref())?;
                    let token = credentials
                        .get_api_key(SYNC_BEARER_TOKEN_KEY)?
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let Some(bearer) = token else {
                        return Ok(None);
                    };
                    let dev = storage.local_device()?;
                    Ok(Some((worker_url, bearer, dev.device_id)))
                })();
                drop(config_guard);

                let Ok(Some((worker_url, bearer, local_device_id))) = config_ready else {
                    sse_connected.store(false, Ordering::Relaxed);
                    tokio::select! {
                        _ = reconfig_rx.changed() => {}
                        _ = shutdown_rx.changed() => {
                            if *shutdown_rx.borrow() {
                                return;
                            }
                        }
                    }
                    continue;
                };

                // The live channel replaces the event stream; older Workers only have the latter.
                let live_end = client
                    .run_live_channel(
                        &worker_url,
                        &bearer,
                        &local_device_id,
                        config_epoch,
                        &mut reconfig_rx,
                        on_remote_applied.as_ref(),
                    )
                    .await;
                let retry_live = match live_end {
                    LiveEnd::Reconfigured => {
                        backoff_idx = 0;
                        live_failures = 0;
                        continue;
                    }
                    LiveEnd::Shutdown => return,
                    LiveEnd::Closed { lasted } => {
                        live_failures = 0;
                        if lasted >= SSE_STABLE_AFTER {
                            backoff_idx = 0;
                        }
                        true
                    }
                    LiveEnd::Failed => {
                        live_failures += 1;
                        live_failures < LIVE_ATTEMPTS
                    }
                    LiveEnd::Unsupported => false,
                };
                // Catch up upon connecting / reconfiguring. Uploads are the pusher's job alone, so a
                // flapping connection can neither multiply nor delay them.
                let reachable = if retry_live {
                    false
                } else if let Ok(report) = client.run_cycle(PushMode::Skip).await {
                    if report.applied_hourly_buckets > 0
                        || report.deleted_hourly_buckets > 0
                        || report.applied_subscriptions > 0
                    {
                        on_remote_applied(&report);
                    }
                    true
                } else {
                    false
                };
                if !reachable {
                    let wait = SSE_BACKOFF_SECS[backoff_idx];
                    backoff_idx = (backoff_idx + 1).min(SSE_BACKOFF_SECS.len() - 1);
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                        _ = reconfig_rx.changed() => backoff_idx = 0,
                        _ = shutdown_rx.changed() => {}
                    }
                    continue;
                }

                let sse_url = format!("{worker_url}/v1/sync/events");
                let connect_res = tokio::select! {
                    res = transport.open_sse_stream(&sse_url, &bearer) => Some(res),
                    _ = reconfig_rx.changed() => None,
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            sse_connected.store(false, Ordering::Relaxed);
                            return;
                        }
                        None
                    }
                };

                let Some(stream_result) = connect_res else {
                    sse_connected.store(false, Ordering::Relaxed);
                    backoff_idx = 0;
                    continue;
                };

                // Ended on purpose, so there is no reason to wait before reconnecting.
                let mut reconnect_now = false;
                match stream_result {
                    Ok((status, mut stream)) if (200..300).contains(&status) => {
                        sse_connected.store(true, Ordering::Relaxed);
                        let connected_at = Instant::now();

                        let mut line_buf = String::new();
                        let mut current_event = String::new();
                        let mut current_data = String::new();

                        'stream: loop {
                            let next_chunk = tokio::select! {
                                chunk = tokio::time::timeout(
                                    Duration::from_secs(SSE_IDLE_TIMEOUT_SECS),
                                    stream.next_chunk()
                                ) => Some(chunk),
                                _ = reconfig_rx.changed() => {
                                    reconnect_now = true;
                                    None
                                }
                                _ = tokio::time::sleep_until(connected_at + SSE_MAX_AGE) => {
                                    reconnect_now = true;
                                    None
                                }
                                _ = shutdown_rx.changed() => {
                                    if *shutdown_rx.borrow() {
                                        sse_connected.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                    None
                                }
                            };

                            let Some(Ok(Ok(Some(bytes)))) = next_chunk else {
                                break;
                            };

                            line_buf.push_str(&String::from_utf8_lossy(&bytes));
                            let mut consumed = 0usize;
                            while let Some(rel_pos) = line_buf[consumed..].find('\n') {
                                let raw_line = line_buf[consumed..consumed + rel_pos]
                                    .trim_end_matches('\r')
                                    .to_string();
                                consumed += rel_pos + 1;

                                if raw_line.is_empty() {
                                    if should_pull_for_sse_event(
                                        &current_event,
                                        &current_data,
                                        &local_device_id,
                                    ) {
                                        let Ok(report) =
                                            client.run_cycle(PushMode::Skip).await
                                        else {
                                            // Reconnecting pulls again, with growing delays.
                                            break 'stream;
                                        };
                                        if report.applied_hourly_buckets > 0
                                            || report.deleted_hourly_buckets > 0
                                            || report.applied_subscriptions > 0
                                        {
                                            on_remote_applied(&report);
                                        }
                                    }
                                    current_event.clear();
                                    current_data.clear();
                                } else if raw_line.starts_with(':') {
                                    continue;
                                } else if let Some(ev) = raw_line.strip_prefix("event:") {
                                    current_event = ev.trim().to_string();
                                } else if let Some(data) = raw_line.strip_prefix("data:") {
                                    if !current_data.is_empty() {
                                        current_data.push('\n');
                                    }
                                    current_data.push_str(data.trim());
                                }
                            }
                            if consumed > 0 {
                                line_buf.drain(..consumed);
                            }
                        }
                        if connected_at.elapsed() >= SSE_STABLE_AFTER {
                            backoff_idx = 0;
                        }
                    }
                    Ok((status, _)) => {
                        let _ = storage.record_sync_error(
                            Some(&format!("SSE stream rejected (HTTP {status})")),
                            Utc::now().timestamp_millis(),
                        );
                    }
                    Err(err) => {
                        let _ = storage.record_sync_error(
                            Some(&format!("SSE connection failed: {err}")),
                            Utc::now().timestamp_millis(),
                        );
                    }
                }

                sse_connected.store(false, Ordering::Relaxed);
                if reconnect_now {
                    backoff_idx = 0;
                    continue;
                }

                let wait_secs = SSE_BACKOFF_SECS[backoff_idx.min(SSE_BACKOFF_SECS.len() - 1)];
                backoff_idx = (backoff_idx + 1).min(SSE_BACKOFF_SECS.len() - 1);

                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                    _ = reconfig_rx.changed() => {
                        backoff_idx = 0;
                    }
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            return;
                        }
                    }
                }
            }
        });
    }
}

fn should_pull_for_sse_event(event_name: &str, data: &str, local_device_id: &str) -> bool {
    if data.is_empty() || (!event_name.is_empty() && event_name != "sync_update") {
        return false;
    }
    match serde_json::from_str::<SseUpdateEvent>(data) {
        Ok(ev) => ev.device_id != local_device_id,
        Err(_) => true,
    }
}

/// Read-only helper returning current sync status without constructing a background handle.
pub fn read_sync_status_view(
    storage: &Storage,
    credentials: &dyn CredentialManager,
    sse_connected: bool,
) -> CoreResult<SyncStatusView> {
    let cfg = storage.get_sync_config_state()?;
    let (has_bearer_token, has_e2ee_passphrase) =
        has_sync_credentials(credentials).unwrap_or((false, false));
    let has_cf_api_token = credentials
        .has_api_key(SYNC_CF_API_TOKEN_KEY)
        .unwrap_or(false);
    Ok(SyncStatusView {
        enabled: cfg.enabled,
        worker_url: cfg.worker_url,
        e2ee_enabled: cfg.e2ee_enabled,
        e2ee_kdf_salt_hex: cfg.e2ee_kdf_salt_hex,
        has_bearer_token,
        has_e2ee_passphrase,
        has_cf_api_token,
        sse_connected,
        last_push_watermark_ms: cfg.last_push_watermark_ms,
        last_pull_watermark_ms: cfg.last_pull_watermark_ms,
        last_sync_at_ms: cfg.last_sync_at_ms,
        last_sync_error: cfg.last_sync_error,
        updated_at_ms: cfg.updated_at_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_encoded_pairing_uri_with_optional_e2ee_passphrase() {
        let uri = build_sync_pairing_uri(
            "https://sync.example.workers.dev/",
            "tok+abc/123=",
            true,
            Some("pass word&1"),
        )
        .expect("pairing uri");
        assert!(uri.starts_with("tokenvane://pair?"));
        let parsed = reqwest::Url::parse(&uri).expect("valid uri");
        let pairs: std::collections::HashMap<String, String> =
            parsed.query_pairs().into_owned().collect();
        assert_eq!(pairs.get("v").map(String::as_str), Some("1"));
        assert_eq!(
            pairs.get("url").map(String::as_str),
            Some("https://sync.example.workers.dev")
        );
        assert_eq!(pairs.get("token").map(String::as_str), Some("tok+abc/123="));
        assert_eq!(pairs.get("e2ee").map(String::as_str), Some("1"));
        assert_eq!(pairs.get("key").map(String::as_str), Some("pass word&1"));

        let no_key_uri = build_sync_pairing_uri(
            "https://sync.example.workers.dev",
            "tok",
            false,
            Some("ignored-when-plaintext"),
        )
        .expect("plaintext uri");
        let parsed_plain = reqwest::Url::parse(&no_key_uri).expect("valid plain uri");
        let plain_pairs: std::collections::HashMap<String, String> =
            parsed_plain.query_pairs().into_owned().collect();
        assert_eq!(plain_pairs.get("e2ee").map(String::as_str), Some("0"));
        assert!(!plain_pairs.contains_key("key"));
    }

    #[test]
    fn parses_pairing_links_from_desktop_ios_and_json() {
        let uri = build_sync_pairing_uri(
            "https://sync.example.workers.dev/",
            "tok+abc/123=",
            true,
            Some("pass word&1"),
        )
        .expect("pairing uri");
        assert!(!uri.contains('+'));
        let parsed = parse_sync_pairing_link(&format!("  {uri}\n")).expect("round trip");
        assert_eq!(parsed.worker_url, "https://sync.example.workers.dev");
        assert_eq!(parsed.worker_host(), "sync.example.workers.dev");
        assert_eq!(parsed.bearer_token, "tok+abc/123=");
        assert!(parsed.e2ee_enabled);
        assert_eq!(parsed.e2ee_passphrase.as_deref(), Some("pass word&1"));

        // iOS leaves `+` and `/` unescaped inside query values.
        let ios = parse_sync_pairing_link(
            "tokenvane://pair?v=1&url=https://s.example.dev&token=a+b/c%3D&e2ee=0&key=unused",
        )
        .expect("ios link");
        assert_eq!(ios.bearer_token, "a+b/c=");
        assert!(!ios.e2ee_enabled);
        assert!(ios.e2ee_passphrase.is_none());

        let json = parse_sync_pairing_link(
            r#"{"v":1,"url":"http://127.0.0.1:8787","token":"t","e2ee":true,"key":"k"}"#,
        )
        .expect("json payload");
        assert_eq!(json.worker_host(), "127.0.0.1:8787");
        assert_eq!(json.e2ee_passphrase.as_deref(), Some("k"));

        for bad in [
            "",
            "hello",
            "https://sync.example.workers.dev",
            "tokenvane://open?v=1&url=https://s.dev&token=t",
            "tokenvane://pair",
            "tokenvane://pair?v=2&url=https://s.dev&token=t",
            "tokenvane://pair?v=1&url=http://s.dev&token=t",
            "tokenvane://pair?v=1&url=ftp://s.dev&token=t",
            "tokenvane://pair?v=1&url=https://s.dev&token=",
        ] {
            assert!(parse_sync_pairing_link(bad).is_err(), "accepted {bad:?}");
        }
    }
}
