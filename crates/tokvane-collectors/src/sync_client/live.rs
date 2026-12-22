//! Live channel: while somebody looks at another device, this one sends its fresh numbers there
//! within about two seconds. The Worker only passes them on. The regular upload stays responsible
//! for the durable copy, so nothing here moves a sync watermark.

use std::time::Duration;

use base64::Engine;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::{protocol::Role, Message};
use tokio_tungstenite::WebSocketStream;
use tokvane_core::sync_crypto::{
    derive_e2ee_key, encrypt_sync_envelope_v1_with_key, generate_kdf_salt_hex,
};
use tokvane_core::sync_mobile::SyncPullItemV1;

use super::{
    Ordering, PushMode, PushedSnapshots, SseUpdateEvent, SyncBoxFuture, SyncClientHandle,
    SyncPushRequestV1, SyncRunReport, SYNC_E2EE_PASSPHRASE_KEY,
};
use crate::error::{CollectorError, CollectorResult};

const SEND_MIN_INTERVAL: Duration = Duration::from_secs(2);
const PING_INTERVAL: Duration = Duration::from_secs(30);
/// Covers two unanswered pings.
const IDLE_TIMEOUT: Duration = Duration::from_secs(70);
const NETWORK_TIMEOUT: Duration = Duration::from_secs(20);
/// A failed pull is repeated after these delays, the last one over and over.
const PULL_RETRY_SECS: [u64; 4] = [5, 30, 60, 300];
/// Larger backlogs are left to the regular upload; the Worker refuses oversized messages.
const MAX_LIVE_BUCKETS: usize = 300;

/// An open live channel. Dropping it closes the connection.
pub struct LiveConnection {
    pub outgoing: mpsc::UnboundedSender<String>,
    pub incoming: mpsc::UnboundedReceiver<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerMessage {
    Viewers { count: usize },
    Usage { item: Box<SyncPullItemV1> },
    SyncUpdate(SseUpdateEvent),
}

pub(super) enum LiveEnd {
    /// This Worker has no live channel, or something on the way strips the upgrade.
    Unsupported,
    Failed,
    Closed { lasted: Duration },
    Reconfigured,
    Shutdown,
}

pub(super) async fn connect(
    client: &reqwest::Client,
    url: &str,
    bearer_token: &str,
) -> CollectorResult<(u16, Option<LiveConnection>)> {
    let nonce = hex::decode(generate_kdf_salt_hex()?).unwrap_or_default();
    let request = client
        .get(url)
        .bearer_auth(bearer_token)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header(
            "Sec-WebSocket-Key",
            base64::engine::general_purpose::STANDARD.encode(nonce),
        );
    let handshake = async {
        let response = request.send().await?;
        let status = response.status().as_u16();
        if status != 101 {
            return Ok((status, None));
        }
        Ok::<_, reqwest::Error>((status, Some(response.upgrade().await?)))
    };
    let (status, upgraded) = tokio::time::timeout(NETWORK_TIMEOUT, handshake)
        .await
        .map_err(|_| CollectorError::Compliance("Live channel timed out".to_string()))??;
    let Some(upgraded) = upgraded else {
        return Ok((status, None));
    };

    let mut socket = WebSocketStream::from_raw_socket(upgraded, Role::Client, None).await;
    let (outgoing, mut to_send) = mpsc::unbounded_channel::<String>();
    let (received, incoming) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                text = to_send.recv() => {
                    let Some(text) = text else {
                        let _ = tokio::time::timeout(NETWORK_TIMEOUT, socket.close(None)).await;
                        return;
                    };
                    let sent = tokio::time::timeout(
                        NETWORK_TIMEOUT,
                        socket.send(Message::text(text)),
                    );
                    if !matches!(sent.await, Ok(Ok(()))) {
                        return;
                    }
                }
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => {
                        if received.send(text.to_string()).is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => {}
                }
            }
        }
    });
    Ok((status, Some(LiveConnection { outgoing, incoming })))
}

fn watch_message(viewing: bool) -> String {
    serde_json::json!({ "type": "watch", "on": viewing }).to_string()
}

impl SyncClientHandle {
    pub(super) async fn run_live_channel<F>(
        &self,
        worker_url: &str,
        bearer: &str,
        local_device_id: &str,
        config_epoch: u64,
        reconfig_rx: &mut watch::Receiver<u64>,
        on_remote_applied: &F,
    ) -> LiveEnd
    where
        F: Fn(&SyncRunReport) + Send + Sync,
    {
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        let mut viewing_rx = self.viewing_tx.subscribe();
        let Ok(mut url) = reqwest::Url::parse(&format!("{worker_url}/v1/sync/live")) else {
            return LiveEnd::Failed;
        };
        url.query_pairs_mut().append_pair("device_id", local_device_id);

        let opened = tokio::select! {
            opened = self.transport.open_live(url.as_str(), bearer) => opened,
            _ = reconfig_rx.changed() => return LiveEnd::Reconfigured,
            _ = shutdown_rx.changed() => return LiveEnd::Shutdown,
        };
        let LiveConnection { outgoing, mut incoming } = match opened {
            Ok((_, Some(connection))) => connection,
            Ok((404 | 405 | 426 | 501, None)) => return LiveEnd::Unsupported,
            Ok((_, None)) | Err(_) => return LiveEnd::Failed,
        };
        self.sse_connected.store(true, Ordering::Relaxed);

        let connected_at = Instant::now();
        let mut send_key: Option<([u8; 32], String)> = None;
        let mut ping = tokio::time::interval_at(connected_at + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut last_heard = connected_at;
        let mut viewers = 0usize;
        let mut unsent_changes = false;
        let mut next_send_at = connected_at;
        let mut last_sent = None;
        // Pulls run beside the loop, so a slow one does not hold up live numbers.
        let mut pull: Option<SyncBoxFuture<'_, CollectorResult<SyncRunReport>>> =
            Some(Box::pin(self.run_cycle(PushMode::Skip)));
        let mut pull_again = false;
        let mut pull_failures = 0usize;
        let mut retry_pull_at = None;
        let mut cached_passphrase: Option<Option<String>> = None;
        let _ = outgoing.send(watch_message(*viewing_rx.borrow_and_update()));

        let end = loop {
            tokio::select! {
                message = incoming.recv() => {
                    let Some(message) = message else {
                        break LiveEnd::Closed { lasted: connected_at.elapsed() };
                    };
                    last_heard = Instant::now();
                    match serde_json::from_str::<ServerMessage>(&message) {
                        Ok(ServerMessage::Viewers { count }) => {
                            if count > viewers {
                                // A new viewer has not seen what is still waiting for its upload.
                                unsent_changes = true;
                                last_sent = None;
                            }
                            viewers = count;
                        }
                        Ok(ServerMessage::Usage { item }) => {
                            if *self.reconfig_tx.borrow() != config_epoch {
                                break LiveEnd::Reconfigured;
                            }
                            let handle = self.clone();
                            let pass_cache = cached_passphrase.clone();
                            let blocking_res = tokio::task::spawn_blocking(move || {
                                // Held on blocking thread so configuration cannot change mid-apply
                                // without stalling Tokio async workers during PBKDF2/SQLite.
                                let epoch = handle.reconfig_tx.borrow();
                                if *epoch != config_epoch {
                                    return (pass_cache, None);
                                }
                                let mut next_pass = pass_cache;
                                let applied = handle.apply_live_item_cached(&item, &mut next_pass);
                                (next_pass, Some(applied))
                            })
                            .await;
                            let Ok((next_pass, maybe_applied)) = blocking_res else {
                                break LiveEnd::Closed { lasted: connected_at.elapsed() };
                            };
                            cached_passphrase = next_pass;
                            let Some(applied) = maybe_applied else {
                                break LiveEnd::Reconfigured;
                            };
                            match applied {
                                Ok(Some(report)) => on_remote_applied(&report),
                                Ok(None) => {}
                                Err(err) => tracing::warn!("Live usage was not applied: {err}"),
                            }
                        }
                        Ok(ServerMessage::SyncUpdate(event)) => {
                            if event.device_id != local_device_id {
                                if pull.is_some() {
                                    pull_again = true;
                                } else {
                                    pull = Some(Box::pin(self.run_cycle(PushMode::Skip)));
                                }
                            }
                        }
                        Err(_) => {} // "pong", or a message newer than this version.
                    }
                }
                result = async { pull.as_mut().expect("checked below").await }, if pull.is_some() => {
                    pull = std::mem::take(&mut pull_again)
                        .then(|| Box::pin(self.run_cycle(PushMode::Skip)) as _);
                    let Ok(report) = result else {
                        // What it would have brought is not announced again.
                        let delay = PULL_RETRY_SECS[pull_failures.min(PULL_RETRY_SECS.len() - 1)];
                        pull_failures += 1;
                        retry_pull_at = Some(Instant::now() + Duration::from_secs(delay));
                        continue;
                    };
                    pull_failures = 0;
                    retry_pull_at = None;
                    if report.applied_hourly_buckets > 0
                        || report.deleted_hourly_buckets > 0
                        || report.applied_subscriptions > 0
                    {
                        on_remote_applied(&report);
                    }
                }
                _ = async { tokio::time::sleep_until(retry_pull_at.expect("checked below")).await },
                    if pull.is_none() && retry_pull_at.is_some() =>
                {
                    retry_pull_at = None;
                    pull = Some(Box::pin(self.run_cycle(PushMode::Skip)));
                }
                _ = self.live_notify.notified() => unsent_changes = true,
                _ = tokio::time::sleep_until(next_send_at), if unsent_changes && viewers > 0 => {
                    unsent_changes = false;
                    next_send_at = Instant::now() + SEND_MIN_INTERVAL;
                    if *self.reconfig_tx.borrow() != config_epoch {
                        break LiveEnd::Reconfigured;
                    }
                    let handle = self.clone();
                    let mut moved_key = send_key.take();
                    let mut moved_last = last_sent.take();
                    let blocking_res = tokio::task::spawn_blocking(move || {
                        let epoch = handle.reconfig_tx.borrow();
                        if *epoch != config_epoch {
                            return (moved_key, moved_last, None);
                        }
                        let msg = handle.live_usage_message(&mut moved_key, &mut moved_last);
                        (moved_key, moved_last, Some(msg))
                    })
                    .await;
                    let Ok((ret_key, ret_last, maybe_msg)) = blocking_res else {
                        break LiveEnd::Closed { lasted: connected_at.elapsed() };
                    };
                    send_key = ret_key;
                    last_sent = ret_last;
                    let Some(message) = maybe_msg else {
                        break LiveEnd::Reconfigured;
                    };
                    match message {
                        Ok(Some(message)) => {
                            let _ = outgoing.send(message);
                        }
                        Ok(None) => {}
                        Err(err) => tracing::warn!("Live usage was not sent: {err}"),
                    }
                }
                Ok(()) = viewing_rx.changed() => {
                    let viewing = *viewing_rx.borrow_and_update();
                    let _ = outgoing.send(watch_message(viewing));
                    if viewing && retry_pull_at.is_some() {
                        retry_pull_at = Some(Instant::now());
                    }
                }
                _ = ping.tick() => {
                    if last_heard.elapsed() > IDLE_TIMEOUT {
                        break LiveEnd::Closed { lasted: connected_at.elapsed() };
                    }
                    let _ = outgoing.send("ping".to_string());
                }
                _ = reconfig_rx.changed() => break LiveEnd::Reconfigured,
                _ = shutdown_rx.changed() => break LiveEnd::Shutdown,
            }
        };
        if let Some((key, _)) = &mut send_key {
            key.fill(0);
        }
        self.sse_connected.store(false, Ordering::Relaxed);
        end
    }

    /// Everything the Worker does not hold yet, so each message is complete on its own. `None` if
    /// it says nothing new, or if a full upload is due, which has to go first.
    fn live_usage_message(
        &self,
        send_key: &mut Option<([u8; 32], String)>,
        last_sent: &mut Option<String>,
    ) -> CollectorResult<Option<String>> {
        let cfg = self.storage.get_sync_config_state()?;
        if !cfg.enabled || cfg.last_push_watermark_ms == 0 || cfg.full_rollup_push_state == 1 {
            return Ok(None);
        }
        let now_ms = Utc::now().timestamp_millis();
        let envelope = self
            .storage
            .build_sync_envelope_v1(cfg.last_push_watermark_ms, now_ms)?;
        if envelope.hourly_deltas.len() + envelope.deleted_hourly_buckets.len() > MAX_LIVE_BUCKETS {
            return Ok(None);
        }
        let snapshots = PushedSnapshots::of(&envelope)?.values;
        let content = serde_json::to_string(&(
            &envelope.hourly_deltas,
            &envelope.deleted_hourly_buckets,
            &snapshots,
        ))?;
        if last_sent.as_ref() == Some(&content) {
            return Ok(None);
        }

        let payload = if cfg.e2ee_enabled {
            if send_key.is_none() {
                // The first regular upload chooses the salt.
                let (Some(passphrase), Some(salt)) =
                    (self.sync_passphrase()?, cfg.e2ee_kdf_salt_hex)
                else {
                    return Ok(None);
                };
                *send_key = Some((derive_e2ee_key(&passphrase, &salt)?, salt));
            }
            let (key, salt) = send_key.as_ref().expect("set above");
            SyncPushRequestV1 {
                mode: "e2ee".to_string(),
                envelope: None,
                encrypted_envelope: Some(encrypt_sync_envelope_v1_with_key(
                    &envelope, key, salt, now_ms,
                )?),
                replace_device_rollups: false,
                refresh_snapshots: false,
            }
        } else {
            SyncPushRequestV1 {
                mode: "plaintext".to_string(),
                envelope: Some(envelope),
                encrypted_envelope: None,
                replace_device_rollups: false,
                refresh_snapshots: false,
            }
        };
        *last_sent = Some(content);
        let mut pushed = self.last_pushed.lock().expect("last pushed lock");
        let stored = pushed.known.as_ref().is_some_and(|known| known.values == snapshots);
        if !stored && !pushed.viewers_ahead {
            pushed.viewers_ahead = true;
            self.debounce_notify.notify_one();
        }
        drop(pushed);
        Ok(Some(
            serde_json::json!({ "type": "usage", "payload": payload }).to_string(),
        ))
    }

    /// `None` if newer numbers of that device are known already.
    fn apply_live_item_cached(
        &self,
        item: &SyncPullItemV1,
        cached_passphrase: &mut Option<Option<String>>,
    ) -> CollectorResult<Option<SyncRunReport>> {
        let passphrase = match item.mode.as_str() {
            "e2ee" => {
                if cached_passphrase.is_none() {
                    *cached_passphrase = Some(self.sync_passphrase()?);
                }
                cached_passphrase.as_ref().and_then(|p| p.clone())
            }
            _ => None,
        };
        let now_ms = Utc::now().timestamp_millis();
        let applied = self
            .storage
            .ingest_live_item(item, passphrase.as_deref(), now_ms)?;
        Ok(applied.map(|applied| SyncRunReport {
            applied_hourly_buckets: applied.hourly_buckets_applied,
            deleted_hourly_buckets: applied.hourly_buckets_deleted,
            applied_subscriptions: applied.subscription_snapshots_applied,
            synced_at_ms: now_ms,
            ..SyncRunReport::default()
        }))
    }

    fn sync_passphrase(&self) -> CollectorResult<Option<String>> {
        Ok(self
            .credentials
            .get_api_key(SYNC_E2EE_PASSPHRASE_KEY)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::sync_client::{ReqwestSyncTransport, SyncHttpTransport};

    /// Reads one HTTP request head and answers with `response`.
    async fn answer(listener: &TcpListener, response: &str) -> (tokio::net::TcpStream, String) {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.expect("request head"));
        }
        stream.write_all(response.as_bytes()).await.expect("answer");
        (stream, String::from_utf8(head).expect("utf-8").to_lowercase())
    }

    #[tokio::test]
    async fn upgrades_to_a_websocket_and_reports_refusals() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/v1/sync/live", listener.local_addr().expect("addr"));
        let server = tokio::spawn(async move {
            answer(&listener, "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
            let (stream, head) = answer(
                &listener,
                "HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n",
            )
            .await;
            assert!(head.contains("authorization: bearer tok"));
            assert!(head.contains("upgrade: websocket"));
            let mut socket = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
            let hello = socket.next().await.expect("message").expect("valid");
            assert_eq!(hello, Message::text("hello"));
            socket.send(Message::text("welcome")).await.expect("send");
            // Dropping the client's handle closes the connection properly.
            assert!(matches!(socket.next().await, Some(Ok(Message::Close(_)))));
        });

        let transport = ReqwestSyncTransport::new().expect("transport");
        let (status, refused) = transport.open_live(&url, "tok").await.expect("refusal");
        assert!(status == 404 && refused.is_none());
        let (_, connection) = transport.open_live(&url, "tok").await.expect("open");
        let mut connection = connection.expect("upgraded");
        connection.outgoing.send("hello".to_string()).expect("send");
        assert_eq!(connection.incoming.recv().await.as_deref(), Some("welcome"));
        drop(connection);
        server.await.expect("server");
    }
}
