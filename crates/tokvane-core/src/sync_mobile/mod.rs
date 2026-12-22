use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{compiler_fence, Ordering};

use rusqlite::{params, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};

pub mod worker_bundle;
pub use worker_bundle::{build_cloudflare_worker_upload_bundle, CloudflareWorkerUploadBundle};

use crate::account_quota::{
    apply_shared_account_balances, load_merged_synced_payg, load_synced_account_groups,
    merged_rows, refresh_inferred_account_links, MergedPaygSnapshot, MergedSubscriptionSnapshot,
};
use crate::analytics::{
    date_key_from_ms, local_day_bounds_ms, local_offset, query_provider_shares,
    query_recent_rollup_live_speeds,
};
use crate::domain::{
    provider_ids, AppPreferences, CurrencyCode, EncryptedSyncEnvelopeV1, RemotePaygSnapshot,
    RemoteSubscriptionSnapshot, RemoteSyncApplyResult, SyncConfigState, SyncEnvelopeV1,
};
use crate::error::{CoreError, CoreResult};
use crate::pricing::remote_sync::{format_exchange_rate, parse_remote_exchange_rate_json};
use crate::storage::repository::{
    load_preferences, load_remote_payg_snapshots, load_remote_subscription_snapshots,
    query_local_device, query_own_payg_accounts_conn, rebuild_remote_daily_rollups_tx, HOUR_MS,
};
use crate::storage::Storage;
use crate::sync_crypto::{
    decrypt_sync_envelope_v1_with_key, derive_e2ee_key, e2ee_cache_key,
};

/// Wire representation of one record returned by Cloudflare Worker `GET /v1/sync/pull`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncPullItemV1 {
    pub mode: String,
    pub seq_ms: i64,
    pub device_id: String,
    #[serde(default)]
    pub envelope: Option<SyncEnvelopeV1>,
    #[serde(default)]
    pub encrypted_envelope: Option<EncryptedSyncEnvelopeV1>,
}

/// Wire response returned by Cloudflare Worker `GET /v1/sync/pull`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncPullResponseV1 {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub server_seq_ms: i64,
    #[serde(default)]
    pub next_since_ms: i64,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub items: Vec<SyncPullItemV1>,
}

/// Summary outcome returned after a single-transaction mobile batch pull merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncPullIngestReport {
    pub items_received: usize,
    pub envelopes_applied: usize,
    pub hourly_buckets_applied: usize,
    #[serde(default)]
    pub hourly_buckets_deleted: usize,
    pub subscription_snapshots_applied: usize,
    #[serde(default)]
    pub payg_snapshots_applied: usize,
    pub next_since_ms: i64,
    pub server_seq_ms: i64,
    pub has_more: bool,
    pub applied_device_ids: Vec<String>,
}

/// Activity summary for one synced desktop/laptop peer device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncedDevicePulse {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub last_activity_ms: Option<i64>,
    pub today_tokens: i64,
    pub today_cost_micro_usd: i64,
    pub total_tokens: i64,
    pub total_cost_micro_usd: i64,
}

/// Initial state payload loaded by the mobile UI shell on launch and after sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MobileBootstrapState {
    pub schema_version: u32,
    pub viewer_device_id: String,
    pub preferences: AppPreferences,
    pub sync_config: SyncConfigState,
    pub synced_devices: Vec<SyncedDevicePulse>,
    pub remote_subscriptions: Vec<RemoteSubscriptionSnapshot>,
    /// `remote_subscriptions` with devices on the same account merged, this one included.
    #[serde(default)]
    pub merged_subscriptions: Vec<MergedSubscriptionSnapshot>,
    #[serde(default)]
    pub remote_payg_accounts: Vec<RemotePaygSnapshot>,
    /// `remote_payg_accounts` with devices on the same account merged, this one included.
    #[serde(default)]
    pub merged_payg_accounts: Vec<MergedPaygSnapshot>,
}

/// Partial preferences patch supported from the iOS settings screen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MobilePreferencesPatch {
    pub currency: Option<CurrencyCode>,
    pub usd_to_cny_rate: Option<String>,
    pub theme: Option<String>,
    pub exchange_rate_auto: Option<bool>,
    #[serde(default)]
    pub auto_sync_pricing: Option<bool>,
    #[serde(default)]
    pub device_display_name: Option<String>,
    #[serde(default)]
    pub bg_mode: Option<String>,
    #[serde(default)]
    pub bg_preset_id: Option<String>,
    #[serde(default)]
    pub bg_opacity: Option<f64>,
}

/// Compact provider breakdown item inside `MobileWidgetSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetProviderShare {
    pub provider_id: String,
    pub display_name: String,
    pub tokens: i64,
    pub cost_micro_usd: i64,
    pub share_percent: f64,
}

/// Compact subscription rolling-window item inside `MobileWidgetSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetQuotaWindowItem {
    pub device_id: String,
    pub device_display_name: String,
    pub plan_id: String,
    pub provider_id: String,
    pub plan_name: String,
    pub window_id: String,
    pub window_label: String,
    pub used_percent: f64,
    pub resets_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

/// Compact pay-as-you-go account balance item inside `MobileWidgetSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetPaygItem {
    pub device_id: String,
    pub device_display_name: String,
    pub account_id: String,
    pub provider_id: String,
    pub account_name: String,
    pub enabled: bool,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub total_balance_micro: Option<i64>,
    #[serde(default)]
    pub remaining_manual_balance_micro_usd: Option<i64>,
    #[serde(default)]
    pub today_cost_micro_usd: i64,
    #[serde(default)]
    pub month_cost_micro_usd: i64,
}

/// Sub-8KB atomic dashboard snapshot shared between the iOS app and `TokenVaneWidgets`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MobileWidgetSnapshot {
    pub schema_version: u32,
    pub generated_at_ms: i64,
    pub day_key: String,
    pub currency: CurrencyCode,
    pub usd_to_cny_rate: String,
    pub today_tokens: i64,
    pub today_cost_micro_usd: i64,
    pub today_requests: i64,
    pub month_tokens: i64,
    pub month_cost_micro_usd: i64,
    pub active_device_count: i64,
    pub latest_output_tps: Option<f64>,
    pub last_sync_at_ms: Option<i64>,
    pub top_providers: Vec<WidgetProviderShare>,
    pub primary_quotas: Vec<WidgetQuotaWindowItem>,
    #[serde(default)]
    pub payg_accounts: Vec<WidgetPaygItem>,
}

#[derive(Debug, Default)]
struct RollupTotals {
    tokens: i64,
    cost_micro_usd: i64,
    requests: i64,
}

fn query_today_and_month_hourly_totals(
    conn: &Connection,
    today_start_ms: i64,
    month_start_ms: i64,
    end_ms: i64,
) -> CoreResult<(RollupTotals, RollupTotals)> {
    let aligned_today = today_start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let aligned_month = month_start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let min_start = aligned_today.min(aligned_month);
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?2 THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens + reasoning_tokens ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?2 THEN estimated_cost_micro_usd ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?2 THEN request_count ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?3 THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens + reasoning_tokens ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?3 THEN estimated_cost_micro_usd ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?3 THEN request_count ELSE 0 END), 0)
        FROM usage_hourly_rollups
        WHERE bucket_start_ms >= ?1 AND bucket_start_ms <= ?4
        "#,
    )?;
    stmt.query_row(
        params![min_start, aligned_today, aligned_month, end_ms],
        |r| {
            Ok((
                RollupTotals {
                    tokens: r.get(0)?,
                    cost_micro_usd: r.get(1)?,
                    requests: r.get(2)?,
                },
                RollupTotals {
                    tokens: r.get(3)?,
                    cost_micro_usd: r.get(4)?,
                    requests: r.get(5)?,
                },
            ))
        },
    )
    .map_err(CoreError::from)
}

fn load_sync_config_conn(conn: &Connection) -> CoreResult<SyncConfigState> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT enabled, worker_url, e2ee_enabled, e2ee_kdf_salt_hex,
               last_push_watermark_ms, last_pull_watermark_ms, pull_history_since_ms,
               last_sync_at_ms, last_sync_error,
               full_rollup_push_state, full_rollup_push_epoch, updated_at_ms
        FROM sync_state
        WHERE id = 1
        "#,
    )?;
    stmt.query_row([], |row| {
        Ok(SyncConfigState {
            enabled: row.get::<_, i64>(0)? != 0,
            worker_url: row.get(1)?,
            e2ee_enabled: row.get::<_, i64>(2)? != 0,
            e2ee_kdf_salt_hex: row.get(3)?,
            last_push_watermark_ms: row.get(4)?,
            last_pull_watermark_ms: row.get(5)?,
            pull_history_since_ms: row.get(6)?,
            last_sync_at_ms: row.get(7)?,
            last_sync_error: row.get(8)?,
            full_rollup_push_state: row.get(9)?,
            full_rollup_push_epoch: row.get(10)?,
            updated_at_ms: row.get(11)?,
        })
    })
    .map_err(CoreError::from)
}

impl Storage {
    /// Decrypt one sync pull/live item using `Storage`'s persistent E2EE key cache without holding
    /// the cache mutex during the 210,000-iteration PBKDF2 derivation.
    fn decode_sync_item_cached(
        &self,
        item: &SyncPullItemV1,
        e2ee_passphrase: Option<&str>,
    ) -> CoreResult<SyncEnvelopeV1> {
        let env = match item.mode.trim() {
            "plaintext" => item.envelope.clone().ok_or_else(|| {
                CoreError::Validation(format!(
                    "Plaintext sync pull item for device '{}' missing envelope",
                    item.device_id
                ))
            })?,
            "e2ee" => {
                let encrypted = item.encrypted_envelope.as_ref().ok_or_else(|| {
                    CoreError::Validation(format!(
                        "E2EE sync pull item for device '{}' missing encrypted_envelope",
                        item.device_id
                    ))
                })?;
                if encrypted.schema_version != 1 {
                    return Err(CoreError::Validation(format!(
                        "Unsupported encrypted envelope schema_version {}",
                        encrypted.schema_version
                    )));
                }
                let pass = e2ee_passphrase
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(
                            "E2EE sync envelope received but no passphrase is configured"
                                .to_string(),
                        )
                    })?;

                let cache_key = e2ee_cache_key(pass, &encrypted.kdf_salt_hex);
                let (cached_key, cache_gen) = {
                    let live = self.live_numbers()?;
                    (live.keys.get(&cache_key).copied(), live.key_cache_gen)
                };
                if let Some(mut key) = cached_key {
                    let res = decrypt_sync_envelope_v1_with_key(encrypted, &key);
                    key.fill(0);
                    compiler_fence(Ordering::SeqCst);
                    res?
                } else {
                    let mut derived_key = derive_e2ee_key(pass, &encrypted.kdf_salt_hex)?;
                    let res = decrypt_sync_envelope_v1_with_key(encrypted, &derived_key);
                    if res.is_ok() {
                        if let Ok(mut live) = self.live_numbers() {
                            if live.key_cache_gen == cache_gen {
                                if live.keys.len()
                                    >= crate::storage::repository::MAX_E2EE_KEY_CACHE_ENTRIES
                                    && !live.keys.contains_key(&cache_key)
                                {
                                    crate::sync_crypto::clear_key_cache(&mut live.keys);
                                }
                                live.keys.insert(cache_key, derived_key);
                            }
                        }
                    }
                    derived_key.fill(0);
                    compiler_fence(Ordering::SeqCst);
                    res?
                }
            }
            other => {
                return Err(CoreError::Validation(format!(
                    "Unsupported sync pull item mode '{other}'"
                )));
            }
        };
        if !item.device_id.trim().is_empty() && env.device_id.trim() != item.device_id.trim() {
            return Err(CoreError::Validation(format!(
                "Sync pull device_id '{}' does not match envelope device_id '{}'",
                item.device_id, env.device_id
            )));
        }
        Ok(env)
    }

    /// Open (or initialize) a mobile SQLite database at `path` and set the viewer device label.
    pub fn open_mobile_file(path: &Path, local_device_name: &str) -> CoreResult<Self> {
        // Mobile keeps a compact 4 MiB cache, 1 read connection, and disables mmap_size to stay
        // safe inside iOS App Group containers.
        let storage = Self::open_file_with_options(path, 1, 4_000, 0)?;
        let cleaned_name = local_device_name.trim();
        if !cleaned_name.is_empty() {
            let local_dev = storage.local_device()?;
            if local_dev.device_name != cleaned_name {
                storage.with_conn(|conn| {
                    conn.execute(
                        "UPDATE devices SET device_name = ?1 WHERE device_id = ?2",
                        params![cleaned_name, local_dev.device_id],
                    )?;
                    Ok(())
                })?;
                storage.invalidate_local_device_cache();
            }
        }
        Ok(storage)
    }

    /// Load mobile bootstrap configuration, device pulse metadata, and synced subscriptions.
    pub fn get_mobile_bootstrap(
        &self,
        now_ms: i64,
        tz_offset_minutes: i32,
    ) -> CoreResult<MobileBootstrapState> {
        let (today_start_ms, _) = local_day_bounds_ms(now_ms, tz_offset_minutes);
        let today_aligned_start = today_start_ms.div_euclid(HOUR_MS) * HOUR_MS;

        self.with_read_conn(|conn| {
            let preferences = load_preferences(conn)?;
            let sync_config = load_sync_config_conn(conn)?;
            let remote_subscriptions = load_remote_subscription_snapshots(conn)?;
            let merged_subscriptions = merged_rows(load_synced_account_groups(conn, now_ms)?);
            let mut remote_payg_accounts = load_remote_payg_snapshots(conn)?;
            let merged_payg_accounts = load_merged_synced_payg(conn, now_ms, tz_offset_minutes)?;
            for raw in &mut remote_payg_accounts {
                if raw.cycle_reset_ms.is_none() && raw.account_key.is_none() {
                    let row_id = format!("{}::{}", raw.device_id, raw.account_id);
                    if let Some(group_cycle) = merged_payg_accounts
                        .iter()
                        .find(|g| {
                            g.snapshot.provider_id.eq_ignore_ascii_case(&raw.provider_id)
                                && g.snapshot.account_key.is_none()
                                && g.member_ids.iter().any(|m| m == &row_id)
                        })
                        .and_then(|g| g.snapshot.cycle_reset_ms)
                    {
                        raw.cycle_reset_ms = Some(group_cycle);
                    }
                }
            }

            let local_dev = query_local_device(conn)?;
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT
                    d.device_id,
                    d.device_name,
                    d.platform,
                    CASE
                        WHEN u.last_u IS NULL AND s.last_s IS NULL AND p.last_p IS NULL THEN NULL
                        ELSE MAX(
                            COALESCE(u.last_u, -9223372036854775808),
                            COALESCE(s.last_s, -9223372036854775808),
                            COALESCE(p.last_p, -9223372036854775808)
                        )
                    END AS last_activity_ms,
                    COALESCE(u.today_tokens, 0) AS today_tokens,
                    COALESCE(u.today_cost_micro_usd, 0) AS today_cost_micro_usd,
                    COALESCE(u.total_tokens, 0) AS total_tokens,
                    COALESCE(u.total_cost_micro_usd, 0) AS total_cost_micro_usd
                FROM devices d
                LEFT JOIN (
                    SELECT
                        device_id,
                        MAX(updated_at_ms) AS last_u,
                        SUM(CASE WHEN bucket_start_ms >= ?2 AND bucket_start_ms <= ?3
                            THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens + reasoning_tokens
                            ELSE 0 END) AS today_tokens,
                        SUM(CASE WHEN bucket_start_ms >= ?2 AND bucket_start_ms <= ?3
                            THEN estimated_cost_micro_usd ELSE 0 END) AS today_cost_micro_usd,
                        SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens + reasoning_tokens) AS total_tokens,
                        SUM(estimated_cost_micro_usd) AS total_cost_micro_usd
                    FROM usage_hourly_rollups
                    GROUP BY device_id
                ) u ON u.device_id = d.device_id
                LEFT JOIN (
                    SELECT device_id, MAX(updated_at_ms) AS last_s
                    FROM remote_subscription_snapshots
                    GROUP BY device_id
                ) s ON s.device_id = d.device_id
                LEFT JOIN (
                    SELECT device_id, MAX(updated_at_ms) AS last_p
                    FROM remote_payg_snapshots
                    GROUP BY device_id
                ) p ON p.device_id = d.device_id
                WHERE d.device_id != ?1
                ORDER BY COALESCE(last_activity_ms, d.created_at_ms) DESC, d.device_name ASC
                "#,
            )?;
            let mut synced_devices = Vec::new();
            let rows = stmt.query_map(
                params![local_dev.device_id, today_aligned_start, now_ms],
                |row| {
                    Ok(SyncedDevicePulse {
                        device_id: row.get(0)?,
                        device_name: row.get(1)?,
                        platform: row.get(2)?,
                        last_activity_ms: row.get(3)?,
                        today_tokens: row.get(4)?,
                        today_cost_micro_usd: row.get(5)?,
                        total_tokens: row.get(6)?,
                        total_cost_micro_usd: row.get(7)?,
                    })
                },
            )?;
            for row in rows {
                synced_devices.push(row?);
            }

            Ok(MobileBootstrapState {
                schema_version: 1,
                viewer_device_id: local_dev.device_id,
                preferences,
                sync_config,
                synced_devices,
                remote_subscriptions,
                merged_subscriptions,
                remote_payg_accounts,
                merged_payg_accounts,
            })
        })
    }

    /// Decrypt and merge one item received over the live channel. Leaves the pull position and the
    /// sync status alone. `None` if the item was outdated.
    pub fn ingest_live_item(
        &self,
        item: &SyncPullItemV1,
        e2ee_passphrase: Option<&str>,
        now_ms: i64,
    ) -> CoreResult<Option<RemoteSyncApplyResult>> {
        let envelope = self.decode_sync_item_cached(item, e2ee_passphrase)?;
        self.apply_live_envelope_v1(envelope, now_ms)
    }

    /// Decrypt and merge a `GET /v1/sync/pull` JSON payload inside a single immediate transaction.
    pub fn ingest_sync_pull_payload(
        &self,
        raw_json: &str,
        e2ee_passphrase: Option<&str>,
        now_ms: i64,
    ) -> CoreResult<SyncPullIngestReport> {
        let pull: SyncPullResponseV1 = serde_json::from_str(raw_json)?;
        if !pull.ok {
            return Err(CoreError::Validation(
                pull.error
                    .unwrap_or_else(|| "Sync pull response reported ok=false".to_string()),
            ));
        }

        let mut envelopes = Vec::with_capacity(pull.items.len());
        for item in &pull.items {
            envelopes.push(self.decode_sync_item_cached(item, e2ee_passphrase)?);
        }
        let items_received = pull.items.len();

        let mut live = self.live_numbers()?;
        let report = self.with_conn_mut(|conn| {
            let local_dev = query_local_device(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut affected_days: BTreeSet<(String, i64)> = BTreeSet::new();
            let mut envelopes_applied = 0usize;
            let mut hourly_buckets_applied = 0usize;
            let mut hourly_buckets_deleted = 0usize;
            let mut subscription_snapshots_applied = 0usize;
            let mut payg_snapshots_applied = 0usize;
            let mut applied_devices: BTreeMap<String, ()> = BTreeMap::new();

            for (item, envelope) in pull.items.iter().zip(&envelopes) {
                let is_e2ee = item.mode.trim() == "e2ee";
                let outcome = live.merge_stored_tx_opts(
                    &tx,
                    &local_dev.device_id,
                    envelope,
                    now_ms,
                    &mut affected_days,
                    is_e2ee,
                    false,
                )?;
                if outcome.device_id != local_dev.device_id {
                    envelopes_applied += 1;
                    hourly_buckets_applied += outcome.hourly_buckets_applied;
                    hourly_buckets_deleted += outcome.hourly_buckets_deleted;
                    subscription_snapshots_applied += outcome.subscription_snapshots_applied;
                    payg_snapshots_applied += outcome.payg_snapshots_applied;
                    applied_devices.insert(outcome.device_id, ());
                }
            }

            if envelopes_applied > 0 {
                refresh_inferred_account_links(&tx, now_ms)?;
            }
            rebuild_remote_daily_rollups_tx(&tx, &affected_days)?;
            let (effective_next_since, rewound) =
                crate::storage::repository::advance_pull_watermark_with_rehydration_guard_tx(
                    &tx,
                    pull.next_since_ms,
                    pull.has_more,
                    now_ms,
                )?;
            tx.commit()?;

            Ok(SyncPullIngestReport {
                items_received,
                envelopes_applied,
                hourly_buckets_applied,
                hourly_buckets_deleted,
                subscription_snapshots_applied,
                payg_snapshots_applied,
                next_since_ms: effective_next_since,
                server_seq_ms: pull.server_seq_ms,
                has_more: if rewound { false } else { pull.has_more },
                applied_device_ids: applied_devices.into_keys().collect(),
            })
        })?;
        for envelope in &envelopes {
            live.note_stored(envelope);
        }
        Ok(report)
    }

    /// Build a compact `< 8 KB` dashboard snapshot for `WidgetKit` and Live Activities.
    pub fn build_mobile_widget_snapshot(
        &self,
        now_ms: i64,
        tz_offset_minutes: i32,
    ) -> CoreResult<MobileWidgetSnapshot> {
        let (today_start_ms, month_start_ms) = local_day_bounds_ms(now_ms, tz_offset_minutes);
        let day_key = date_key_from_ms(now_ms, local_offset(tz_offset_minutes));

        self.with_read_conn(|conn| {
            let prefs = load_preferences(conn)?;
            let sync_cfg = load_sync_config_conn(conn)?;
            let local_dev = query_local_device(conn)?;

            let mut synced_payg: Vec<_> =
                load_merged_synced_payg(conn, now_ms, tz_offset_minutes)?
                    .into_iter()
                    .map(|m| m.snapshot)
                    .filter(|p| p.enabled)
                    .collect();
            synced_payg.sort_by(|a, b| {
                b.updated_at_ms
                    .cmp(&a.updated_at_ms)
                    .then_with(|| a.provider_id.cmp(&b.provider_id))
                    .then_with(|| a.account_name.cmp(&b.account_name))
            });
            let mut payg_accounts: Vec<WidgetPaygItem> = synced_payg
                .into_iter()
                .take(3)
                .map(|row| WidgetPaygItem {
                    device_id: row.device_id,
                    device_display_name: row.device_display_name,
                    account_id: row.account_id,
                    provider_id: row.provider_id,
                    account_name: row.account_name,
                    enabled: row.enabled,
                    currency: row.currency,
                    total_balance_micro: row.total_balance_micro,
                    remaining_manual_balance_micro_usd: row.remaining_manual_balance_micro_usd,
                    today_cost_micro_usd: row.today_cost_micro_usd,
                    month_cost_micro_usd: row.month_cost_micro_usd,
                })
                .collect();

            if payg_accounts.len() < 3 {
                let mut own =
                    query_own_payg_accounts_conn(conn, now_ms, tz_offset_minutes, false, false)?;
                apply_shared_account_balances(conn, &mut own, now_ms, tz_offset_minutes)?;
                let remaining_slots = 3 - payg_accounts.len();
                for (status, _, _) in own
                    .into_iter()
                    .filter(|(s, _, _)| s.account.enabled && s.shared_device_ids.is_empty())
                    .take(remaining_slots)
                {
                    payg_accounts.push(WidgetPaygItem {
                        device_id: "local".to_string(),
                        device_display_name: prefs.device_display_name.clone(),
                        account_id: status.account.account_id,
                        provider_id: status.account.provider_id,
                        account_name: status.account.account_name,
                        enabled: status.account.enabled,
                        currency: status.official_balance.as_ref().map(|b| b.currency.clone()),
                        total_balance_micro: status
                            .official_balance
                            .as_ref()
                            .and_then(|b| b.total_balance_micro),
                        remaining_manual_balance_micro_usd: status
                            .remaining_manual_balance_micro_usd,
                        today_cost_micro_usd: status.today_cost_micro_usd,
                        month_cost_micro_usd: status.month_cost_micro_usd,
                    });
                }
            }

            let (today_totals, month_totals) =
                query_today_and_month_hourly_totals(conn, today_start_ms, month_start_ms, now_ms)?;
            let live_speeds = query_recent_rollup_live_speeds(conn, now_ms, None, None)?;
            let latest_output_tps = if live_speeds.is_empty() {
                None
            } else {
                Some(
                    live_speeds.iter().map(|s| s.output_tps).sum::<f64>()
                        / live_speeds.len() as f64,
                )
            };

            let active_device_count: i64 = conn
                .prepare_cached("SELECT COUNT(*) FROM devices WHERE device_id != ?1")?
                .query_row(params![local_dev.device_id], |r| r.get(0))?;

            let shares = query_provider_shares(conn, today_start_ms, now_ms, None, None)?;
            let top_providers = shares
                .into_iter()
                .take(4)
                .map(|item| WidgetProviderShare {
                    provider_id: item.key,
                    display_name: item.label,
                    tokens: item.tokens,
                    cost_micro_usd: item.cost_micro_usd,
                    share_percent: item.token_share_percent,
                })
                .collect();

            let mut merged_quotas = merged_rows(load_synced_account_groups(conn, now_ms)?);
            merged_quotas.sort_by(|a, b| {
                compare_overview_quota_priority(&a.snapshot, &b.snapshot, now_ms)
            });
            let primary_quotas = merged_quotas
                .into_iter()
                .take(6)
                .map(|row| row.snapshot)
                .map(|row| WidgetQuotaWindowItem {
                    device_id: row.device_id,
                    device_display_name: row.device_display_name,
                    plan_id: row.plan_id,
                    provider_id: row.provider_id,
                    plan_name: row.plan_name,
                    window_id: row.window_id,
                    window_label: row.window_label,
                    used_percent: row.used_percent,
                    resets_at_ms: row.resets_at_ms,
                    updated_at_ms: row.updated_at_ms,
                })
                .collect();

            Ok(MobileWidgetSnapshot {
                schema_version: 1,
                generated_at_ms: now_ms,
                day_key,
                currency: prefs.currency,
                usd_to_cny_rate: prefs.usd_to_cny_rate,
                today_tokens: today_totals.tokens,
                today_cost_micro_usd: today_totals.cost_micro_usd,
                today_requests: today_totals.requests,
                month_tokens: month_totals.tokens,
                month_cost_micro_usd: month_totals.cost_micro_usd,
                active_device_count,
                latest_output_tps,
                last_sync_at_ms: sync_cfg.last_sync_at_ms,
                top_providers,
                primary_quotas,
                payg_accounts,
            })
        })
    }

    /// Patch mobile-specific display and currency preferences.
    pub fn update_mobile_preferences(
        &self,
        patch: &MobilePreferencesPatch,
        now_ms: i64,
    ) -> CoreResult<AppPreferences> {
        let mut prefs = self.get_preferences()?;
        if let Some(currency) = patch.currency {
            prefs.currency = currency;
        }
        if let Some(rate) = patch.usd_to_cny_rate.as_deref() {
            let trimmed = rate.trim();
            crate::pricing::parse_exchange_rate(trimmed)?;
            prefs.usd_to_cny_rate = trimmed.to_string();
        }
        if let Some(theme) = patch.theme.as_deref() {
            let trimmed = theme.trim();
            if !matches!(trimmed, "dark" | "light" | "system") {
                return Err(CoreError::Validation(format!(
                    "Unsupported theme '{theme}': expected dark, light, or system"
                )));
            }
            prefs.theme = trimmed.to_string();
        }
        if let Some(auto_rate) = patch.exchange_rate_auto {
            prefs.exchange_rate_auto = auto_rate;
        }
        if let Some(auto_pricing) = patch.auto_sync_pricing {
            prefs.auto_sync_pricing = auto_pricing;
        }
        let updated_display_name = patch
            .device_display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if let Some(ref name) = updated_display_name {
            prefs.device_display_name = name.clone();
        }
        if let Some(mode) = patch.bg_mode.as_deref() {
            prefs.bg_mode = mode.trim().to_string();
        }
        if let Some(preset) = patch.bg_preset_id.as_deref() {
            let trimmed = preset.trim();
            if !trimmed.is_empty() {
                prefs.bg_preset_id = trimmed.to_string();
            }
        }
        if let Some(opacity) = patch.bg_opacity {
            prefs.bg_opacity = opacity;
        }
        self.update_preferences(&prefs)?;
        let _ = self.with_conn(|conn| {
            if let Some(ref name) = updated_display_name {
                let local_dev = query_local_device(conn)?;
                conn.execute(
                    "UPDATE devices SET device_name = ?1 WHERE device_id = ?2",
                    params![name, local_dev.device_id],
                )?;
            }
            conn.execute(
                "UPDATE app_preferences SET updated_at_ms = ?1 WHERE id = 1",
                params![now_ms],
            )?;
            Ok(())
        });
        if updated_display_name.is_some() {
            self.invalidate_local_device_cache();
        }
        self.get_preferences()
    }

    /// Parse a Frankfurter / Open ER JSON payload and update `usd_to_cny_rate` + timestamp.
    pub fn apply_remote_exchange_rate_payload(
        &self,
        _source: &str,
        raw_json: &str,
        now_ms: i64,
    ) -> CoreResult<f64> {
        let rate_decimal = parse_remote_exchange_rate_json(raw_json)?;
        let formatted = format_exchange_rate(rate_decimal);
        let numeric: f64 = formatted.parse().map_err(|e| {
            CoreError::Validation(format!("Failed to convert formatted exchange rate '{formatted}': {e}"))
        })?;
        self.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE app_preferences
                SET usd_to_cny_rate = ?1,
                    last_rate_sync_at_ms = ?2,
                    updated_at_ms = ?2
                WHERE id = 1
                "#,
                params![formatted, now_ms],
            )?;
            Ok(())
        })?;
        Ok(numeric)
    }

    /// Atomically clear remote synced devices, rollups, subscription snapshots, and reset pull watermark.
    pub fn reset_remote_sync_cache(&self, now_ms: i64) -> CoreResult<SyncConfigState> {
        self.with_conn_mut(|conn| {
            let local_dev = query_local_device(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "DELETE FROM usage_daily_rollups WHERE device_id != ?1",
                params![local_dev.device_id],
            )?;
            tx.execute(
                "DELETE FROM usage_hourly_rollups WHERE device_id != ?1",
                params![local_dev.device_id],
            )?;
            tx.execute("DELETE FROM remote_raw_hourly_rollups", [])?;
            tx.execute("DELETE FROM remote_raw_hourly_tombstones", [])?;
            tx.execute("DELETE FROM remote_devices_pending_rehydration", [])?;
            tx.execute("DELETE FROM remote_activity", [])?;
            tx.execute("DELETE FROM remote_subscription_snapshots", [])?;
            tx.execute("DELETE FROM inferred_account_links", [])?;
            tx.execute("DELETE FROM remote_payg_snapshots", [])?;
            tx.execute(
                "DELETE FROM devices WHERE device_id != ?1",
                params![local_dev.device_id],
            )?;
            tx.execute(
                r#"
                UPDATE sync_state
                SET last_pull_watermark_ms = 0,
                    pull_history_since_ms = NULL,
                    last_sync_error = NULL,
                    updated_at_ms = ?1
                WHERE id = 1
                "#,
                params![now_ms],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        self.forget_live_numbers()?;
        self.get_sync_config_state()
    }

    /// Flush passive WAL checkpoint before iOS app background suspension to prevent `0xdead10cc`.
    pub fn checkpoint_for_suspend(&self) -> CoreResult<()> {
        self.with_conn_mut(|conn| {
            conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
                .map_err(CoreError::from)
        })
    }

    /// Resolve a display label for known providers without duplicating tables across platforms.
    pub fn provider_display_name(provider_id: &str) -> &str {
        provider_ids::display_name(provider_id)
    }
}

/// Rank quota windows by recent actual movement rather than lowest remaining quota alone,
/// so an exhausted idle subscription does not stay pinned ahead of actively moving models.
fn compare_overview_quota_priority(
    a: &RemoteSubscriptionSnapshot,
    b: &RemoteSubscriptionSnapshot,
    now_ms: i64,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    const RECENT_EXHAUSTION_MS: i64 = 2 * HOUR_MS;

    let tier = |s: &RemoteSubscriptionSnapshot| -> u8 {
        if crate::account_quota::is_expired(s, now_ms) {
            return 5;
        }
        let exhausted = s.used_percent >= 99.95;
        if let Some(changed) = s.changed_at_ms.filter(|&ts| ts > 0) {
            let stale_exhausted = exhausted && now_ms.saturating_sub(changed) > RECENT_EXHAUSTION_MS;
            if stale_exhausted {
                2
            } else {
                0
            }
        } else if s.used_percent > 0.0 && !exhausted {
            1
        } else if !exhausted {
            3
        } else {
            4
        }
    };

    let freshness = |s: &RemoteSubscriptionSnapshot| -> i64 {
        s.observed_at_ms.unwrap_or(s.updated_at_ms)
    };

    let ta = tier(a);
    let tb = tier(b);
    ta.cmp(&tb)
        .then_with(|| b.changed_at_ms.unwrap_or(0).cmp(&a.changed_at_ms.unwrap_or(0)))
        .then_with(|| {
            if ta == 1 {
                // Cold start (no recorded change yet): among in-use non-exhausted windows,
                // show the tighter one first, then the fresher reading.
                b.used_percent
                    .partial_cmp(&a.used_percent)
                    .unwrap_or(Ordering::Equal)
                    .then_with(|| freshness(b).cmp(&freshness(a)))
            } else {
                freshness(b).cmp(&freshness(a)).then_with(|| {
                    let a_ex = a.used_percent >= 99.95;
                    let b_ex = b.used_percent >= 99.95;
                    a_ex.cmp(&b_ex).then_with(|| {
                        b.used_percent
                            .partial_cmp(&a.used_percent)
                            .unwrap_or(Ordering::Equal)
                    })
                })
            }
        })
        .then_with(|| a.plan_name.cmp(&b.plan_name))
        .then_with(|| a.window_id.cmp(&b.window_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{SyncHourlyDelta, SyncSubscriptionSnapshot};
    use crate::sync_crypto::encrypt_sync_envelope_v1;
    use chrono::TimeZone;

    fn sample_envelope(device_id: &str, display_name: &str, base_ms: i64) -> SyncEnvelopeV1 {
        SyncEnvelopeV1 {
            schema_version: 1,
            device_id: device_id.to_string(),
            device_display_name: display_name.to_string(),
            generated_at_ms: base_ms + 5_000,
            since_watermark_ms: 0,
            hourly_deltas: vec![SyncHourlyDelta {
                provider_id: "claude_code".to_string(),
                model_id: "claude-sonnet-4-5".to_string(),
                bucket_start_ms: base_ms,
                request_count: 5,
                observable_step_count: 0,
                input_tokens: 40_000,
                output_tokens: 10_000,
                cache_read_tokens: 20_000,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 350_000,
                cache_saved_micro_usd: 54_000,
                total_duration_ms: 15_000,
                tps_sample_count: 5,
                tps_sum: 325.0,
                max_output_tps: 78.0,
                updated_at_ms: base_ms + 4_000,
            }],
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: vec![SyncSubscriptionSnapshot {
                plan_id: "claude_max_5x".to_string(),
                provider_id: "claude_code".to_string(),
                plan_name: "Claude Max 5x".to_string(),
                window_id: "5h".to_string(),
                window_label: "5h 滚动窗口".to_string(),
                used_percent: 64.5,
                resets_at_ms: Some(base_ms + 3 * HOUR_MS),
                source: "local_estimation".to_string(),
                monthly_fee_micro_usd: 100_000_000,
                account_key: None,
                observed_at_ms: None,
                changed_at_ms: None,
            }],
            payg_snapshots: vec![crate::domain::SyncPaygSnapshot {
                account_id: "auto_deepseek_harness".to_string(),
                provider_id: "deepseek_harness".to_string(),
                account_name: "DeepSeek 官方账户余额".to_string(),
                enabled: true,
                currency: Some("CNY".to_string()),
                total_balance_micro: Some(88_000_000),
                granted_balance_micro: Some(10_000_000),
                topped_up_balance_micro: Some(78_000_000),
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 50_000,
                month_cost_micro_usd: 250_000,
                fetched_at_ms: Some(base_ms + 4_500),
                updated_at_ms: base_ms + 4_500,
                account_key: None,
                device_scoped_spend: false,
                cycle_reset_ms: None,
            }],
        }
    }

    #[test]
    fn ingest_plaintext_and_e2ee_pull_idempotent_and_widget_snapshot_compact() {
        let storage = Storage::open_in_memory().expect("open memory");
        let base_ms = chrono::Utc
            .with_ymd_and_hms(2026, 11, 16, 4, 0, 0)
            .single()
            .expect("ts")
            .timestamp_millis();

        let env_plain = sample_envelope("win-workstation", "Windows-Workstation", base_ms);
        let env_enc_1 = sample_envelope("macbook-pro", "MacBook-Pro", base_ms);
        let env_enc_2 = SyncEnvelopeV1 {
            generated_at_ms: base_ms + HOUR_MS + 5_000,
            hourly_deltas: vec![SyncHourlyDelta {
                bucket_start_ms: base_ms + HOUR_MS,
                updated_at_ms: base_ms + HOUR_MS + 4_000,
                ..env_enc_1.hourly_deltas[0].clone()
            }],
            ..env_enc_1.clone()
        };

        let salt = "abcdef0123456789abcdef0123456789";
        let passphrase = "team-sync-passphrase";
        let enc_1 =
            encrypt_sync_envelope_v1(&env_enc_1, passphrase, Some(salt), 200).expect("encrypt 1");
        let enc_2 =
            encrypt_sync_envelope_v1(&env_enc_2, passphrase, Some(salt), 300).expect("encrypt 2");

        let pull_resp = SyncPullResponseV1 {
            ok: true,
            error: None,
            server_seq_ms: 300,
            next_since_ms: 301,
            has_more: false,
            items: vec![
                SyncPullItemV1 {
                    mode: "plaintext".to_string(),
                    seq_ms: 100,
                    device_id: "win-workstation".to_string(),
                    envelope: Some(env_plain),
                    encrypted_envelope: None,
                },
                SyncPullItemV1 {
                    mode: "e2ee".to_string(),
                    seq_ms: 200,
                    device_id: "macbook-pro".to_string(),
                    envelope: None,
                    encrypted_envelope: Some(enc_1),
                },
                SyncPullItemV1 {
                    mode: "e2ee".to_string(),
                    seq_ms: 300,
                    device_id: "macbook-pro".to_string(),
                    envelope: None,
                    encrypted_envelope: Some(enc_2),
                },
            ],
        };
        let raw_json = serde_json::to_string(&pull_resp).expect("serialize pull");

        // Wrong passphrase must fail before advancing pull watermark.
        assert!(storage
            .ingest_sync_pull_payload(&raw_json, Some("wrong-pass"), base_ms + HOUR_MS)
            .is_err());
        assert_eq!(
            storage
                .get_sync_config_state()
                .expect("cfg")
                .last_pull_watermark_ms,
            0
        );

        let report = storage
            .ingest_sync_pull_payload(&raw_json, Some(passphrase), base_ms + HOUR_MS + 10_000)
            .expect("ingest pull");
        assert_eq!(report.items_received, 3);
        assert_eq!(report.envelopes_applied, 3);
        assert_eq!(report.hourly_buckets_applied, 3);
        assert_eq!(report.applied_device_ids.len(), 2);
        assert_eq!(
            storage
                .get_sync_config_state()
                .expect("cfg")
                .last_pull_watermark_ms,
            301
        );

        // Re-ingesting the same pull response must be idempotent without inflating totals.
        let _ = storage
            .ingest_sync_pull_payload(&raw_json, Some(passphrase), base_ms + HOUR_MS + 20_000)
            .expect("re-ingest");

        let bootstrap = storage
            .get_mobile_bootstrap(base_ms + HOUR_MS + 20_000, 480)
            .expect("bootstrap");
        assert_eq!(bootstrap.synced_devices.len(), 2);
        assert_eq!(bootstrap.remote_subscriptions.len(), 2);
        assert_eq!(bootstrap.remote_payg_accounts.len(), 2);
        // Dated by when the sender counted the spending, not by when it arrived here.
        assert!(bootstrap
            .remote_payg_accounts
            .iter()
            .all(|account| account.updated_at_ms <= base_ms + HOUR_MS + 5_000));

        let snapshot = storage
            .build_mobile_widget_snapshot(base_ms + HOUR_MS + 20_000, 480)
            .expect("snapshot");
        assert_eq!(snapshot.day_key, "2026-11-16");
        assert_eq!(snapshot.today_tokens, 210_000);
        assert_eq!(snapshot.today_cost_micro_usd, 1_050_000);
        assert_eq!(snapshot.active_device_count, 2);
        assert_eq!(snapshot.top_providers.len(), 1);
        assert_eq!(snapshot.primary_quotas.len(), 2);
        assert_eq!(snapshot.payg_accounts.len(), 2);
        assert_eq!(snapshot.payg_accounts[0].currency.as_deref(), Some("CNY"));
        assert_eq!(snapshot.payg_accounts[0].total_balance_micro, Some(88_000_000));
        assert!(snapshot.latest_output_tps.is_some());

        let snapshot_bytes = serde_json::to_vec(&snapshot).expect("snapshot json");
        assert!(
            snapshot_bytes.len() < 8192,
            "Widget snapshot exceeded 8KB ceiling: {} bytes",
            snapshot_bytes.len()
        );

        // Apply exchange rate JSON & update mobile preferences.
        let rate = storage
            .apply_remote_exchange_rate_payload(
                "frankfurter",
                r#"{"amount":1.0,"base":"USD","rates":{"CNY":7.2456}}"#,
                base_ms + 30_000,
            )
            .expect("apply rate");
        assert!((rate - 7.2456).abs() < 1e-6);

        let patched_prefs = storage
            .update_mobile_preferences(
                &MobilePreferencesPatch {
                    currency: Some(CurrencyCode::Cny),
                    theme: Some("light".to_string()),
                    ..Default::default()
                },
                base_ms + 40_000,
            )
            .expect("patch prefs");
        assert_eq!(patched_prefs.currency, CurrencyCode::Cny);
        assert_eq!(patched_prefs.theme, "light");

        // WAL passive checkpoint and cache reset.
        storage
            .checkpoint_for_suspend()
            .expect("checkpoint_for_suspend");

        let reset_cfg = storage
            .reset_remote_sync_cache(base_ms + 50_000)
            .expect("reset cache");
        assert_eq!(reset_cfg.last_pull_watermark_ms, 0);

        let after_reset = storage
            .get_mobile_bootstrap(base_ms + 50_000, 480)
            .expect("bootstrap after reset");
        assert!(after_reset.synced_devices.is_empty());
        assert!(after_reset.remote_subscriptions.is_empty());
        assert!(after_reset.remote_payg_accounts.is_empty());
    }

    #[test]
    fn builds_cloudflare_worker_upload_bundle_with_validation() {
        assert!(build_cloudflare_worker_upload_bundle(
            Some("-bad-name"),
            None,
            false,
            None,
            true
        )
        .is_err());

        let bundle = build_cloudflare_worker_upload_bundle(
            None,
            None,
            true,
            None,
            true,
        )
        .expect("bundle");
        assert_eq!(bundle.worker_name, "tokenvane-sync-worker");
        assert_eq!(bundle.bearer_token.len(), 48);
        assert!(bundle.e2ee_enabled);
        assert_eq!(bundle.e2ee_passphrase.as_ref().map(String::len), Some(32));
        assert!(bundle.content_type.starts_with("multipart/form-data; boundary="));
        assert!(!bundle.multipart_body_base64.is_empty());
    }

    #[test]
    fn remote_ingest_canonicalizes_and_merges_models_and_normalizes_epoch_zero_reset() {
        let storage = Storage::open_in_memory().expect("open memory");
        let base_ms = chrono::Utc
            .with_ymd_and_hms(2026, 12, 4, 8, 0, 0)
            .single()
            .expect("ts")
            .timestamp_millis();

        let pull_resp = SyncPullResponseV1 {
            ok: true,
            error: None,
            server_seq_ms: 42,
            next_since_ms: 43,
            has_more: false,
            items: vec![SyncPullItemV1 {
                mode: "plaintext".to_string(),
                seq_ms: 42,
                device_id: "legacy-desktop".to_string(),
                envelope: Some(SyncEnvelopeV1 {
                    schema_version: 1,
                    device_id: "legacy-desktop".to_string(),
                    device_display_name: "Legacy-Desktop".to_string(),
                    generated_at_ms: base_ms + 2_000,
                    since_watermark_ms: 0,
                    hourly_deltas: vec![
                        SyncHourlyDelta {
                            provider_id: "antigravity".to_string(),
                            model_id: "Gemini 4 Neon (XHigh)".to_string(),
                            bucket_start_ms: base_ms,
                            request_count: 2,
                            observable_step_count: 0,
                            input_tokens: 1_000,
                            output_tokens: 200,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            reasoning_tokens: 0,
                            estimated_cost_micro_usd: 10_000,
                            cache_saved_micro_usd: 0,
                            total_duration_ms: 4_000,
                            tps_sample_count: 2,
                            tps_sum: 100.0,
                            max_output_tps: 55.0,
                            updated_at_ms: base_ms + 1_000,
                        },
                        SyncHourlyDelta {
                            provider_id: "antigravity".to_string(),
                            model_id: "gemini-4-neon-xhigh".to_string(),
                            bucket_start_ms: base_ms,
                            request_count: 3,
                            observable_step_count: 0,
                            input_tokens: 2_000,
                            output_tokens: 400,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            reasoning_tokens: 0,
                            estimated_cost_micro_usd: 20_000,
                            cache_saved_micro_usd: 0,
                            total_duration_ms: 6_000,
                            tps_sample_count: 3,
                            tps_sum: 180.0,
                            max_output_tps: 70.0,
                            updated_at_ms: base_ms + 1_500,
                        },
                        SyncHourlyDelta {
                            provider_id: "kimi_code".to_string(),
                            model_id: "kimi-code/k3.1-pro".to_string(),
                            bucket_start_ms: base_ms,
                            request_count: 1,
                            observable_step_count: 0,
                            input_tokens: 500,
                            output_tokens: 100,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            reasoning_tokens: 0,
                            estimated_cost_micro_usd: 5_000,
                            cache_saved_micro_usd: 0,
                            total_duration_ms: 1_000,
                            tps_sample_count: 1,
                            tps_sum: 40.0,
                            max_output_tps: 40.0,
                            updated_at_ms: base_ms + 1_200,
                        },
                    ],
                    subscription_snapshots: vec![SyncSubscriptionSnapshot {
                        plan_id: "auto_antigravity".to_string(),
                        provider_id: "antigravity".to_string(),
                        plan_name: "Google AI Ultra".to_string(),
                        window_id: "3p-5h".to_string(),
                        window_label: "3P · 5h".to_string(),
                        used_percent: 0.0,
                        resets_at_ms: Some(0),
                        source: "official_cli".to_string(),
                        monthly_fee_micro_usd: 0,
                        account_key: None,
                        observed_at_ms: None,
                        changed_at_ms: None,
                    }],
                    payg_snapshots: vec![],
                    deleted_hourly_buckets: Vec::new(),
                    replace_all_rollups: false,
                }),
                encrypted_envelope: None,
            }],
        };

        let raw_json = serde_json::to_string(&pull_resp).expect("serialize pull");
        let report = storage
            .ingest_sync_pull_payload(&raw_json, None, base_ms + 3_000)
            .expect("ingest");
        assert_eq!(report.hourly_buckets_applied, 2);

        storage
            .with_conn(|conn| {
                let ag_row: (i64, i64, i64, f64) = conn.query_row(
                    "SELECT request_count, input_tokens, estimated_cost_micro_usd, max_output_tps FROM usage_hourly_rollups WHERE device_id = 'legacy-desktop' AND provider_id = 'antigravity' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1",
                    params![base_ms],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                assert_eq!(ag_row.0, 5);
                assert_eq!(ag_row.1, 3_000);
                // Repriced against canonical `gemini-4-neon` ($3/1M input, $15/1M output):
                // (1_000 + 2_000) * $3 + (200 + 400) * $15 = 18_000 micro-USD.
                assert_eq!(ag_row.2, 18_000);
                assert!((ag_row.3 - 70.0).abs() < 1e-6);

                let ag_daily_requests: i64 = conn.query_row(
                    "SELECT request_count FROM usage_daily_rollups WHERE device_id = 'legacy-desktop' AND provider_id = 'antigravity' AND model_id = 'gemini-4-neon'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(ag_daily_requests, 5);

                let kimi_model: String = conn.query_row(
                    "SELECT model_id FROM usage_hourly_rollups WHERE device_id = 'legacy-desktop' AND provider_id = 'kimi_code'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(kimi_model, "k3.1-pro");
                Ok(())
            })
            .expect("verify rollups");

        let subs = storage
            .list_remote_subscription_snapshots()
            .expect("list subs");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].resets_at_ms, None);

        let snap = storage
            .build_mobile_widget_snapshot(base_ms + 3_000, 480)
            .expect("widget snapshot");
        assert_eq!(snap.primary_quotas.len(), 1);
        assert_eq!(snap.primary_quotas[0].resets_at_ms, None);
    }

    #[test]
    fn remote_ingest_replace_all_rollups_purges_stale_models_and_days_cleanly() {
        let storage = Storage::open_in_memory().expect("open memory");
        let day1 = chrono::Utc
            .with_ymd_and_hms(2026, 12, 10, 8, 0, 0)
            .single()
            .expect("day1")
            .timestamp_millis();
        let day2 = chrono::Utc
            .with_ymd_and_hms(2026, 12, 15, 8, 0, 0)
            .single()
            .expect("day2")
            .timestamp_millis();

        // First pull plants pre-v0.5.9 model names across day1 & day2.
        let legacy_pull = SyncPullResponseV1 {
            ok: true,
            error: None,
            server_seq_ms: 100,
            next_since_ms: 100,
            has_more: false,
            items: vec![SyncPullItemV1 {
                mode: "plaintext".to_string(),
                seq_ms: 100,
                device_id: "desktop-a".to_string(),
                envelope: Some(SyncEnvelopeV1 {
                    schema_version: 1,
                    device_id: "desktop-a".to_string(),
                    device_display_name: "Desktop-A".to_string(),
                    generated_at_ms: day2 + 1_000,
                    since_watermark_ms: 0,
                    hourly_deltas: vec![
                        SyncHourlyDelta {
                            provider_id: "antigravity".to_string(),
                            model_id: "gemini-flash-worker".to_string(),
                            bucket_start_ms: day1,
                            request_count: 5,
                            observable_step_count: 5,
                            input_tokens: 1_000,
                            output_tokens: 200,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            reasoning_tokens: 0,
                            estimated_cost_micro_usd: 1_100,
                            cache_saved_micro_usd: 0,
                            total_duration_ms: 1_000,
                            tps_sample_count: 1,
                            tps_sum: 50.0,
                            max_output_tps: 50.0,
                            updated_at_ms: day1 + 500,
                        },
                        SyncHourlyDelta {
                            provider_id: "antigravity".to_string(),
                            model_id: "orchestrator-neon".to_string(),
                            bucket_start_ms: day2,
                            request_count: 3,
                            observable_step_count: 3,
                            input_tokens: 2_000,
                            output_tokens: 400,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            reasoning_tokens: 0,
                            estimated_cost_micro_usd: 8_800,
                            cache_saved_micro_usd: 0,
                            total_duration_ms: 1_500,
                            tps_sample_count: 1,
                            tps_sum: 60.0,
                            max_output_tps: 60.0,
                            updated_at_ms: day2 + 500,
                        },
                    ],
                    deleted_hourly_buckets: Vec::new(),
                    replace_all_rollups: false,
                    subscription_snapshots: Vec::new(),
                    payg_snapshots: Vec::new(),
                }),
                encrypted_envelope: None,
            }],
        };
        let legacy_json = serde_json::to_string(&legacy_pull).expect("serialize legacy");
        storage
            .ingest_sync_pull_payload(&legacy_json, None, day2 + 2_000)
            .expect("ingest legacy");

        // Second pull carries authoritative replace_all_rollups=true snapshot containing only day2's canonical model.
        let replace_pull = SyncPullResponseV1 {
            ok: true,
            error: None,
            server_seq_ms: 200,
            next_since_ms: 200,
            has_more: false,
            items: vec![SyncPullItemV1 {
                mode: "plaintext".to_string(),
                seq_ms: 200,
                device_id: "desktop-a".to_string(),
                envelope: Some(SyncEnvelopeV1 {
                    schema_version: 1,
                    device_id: "desktop-a".to_string(),
                    device_display_name: "Desktop-A".to_string(),
                    generated_at_ms: day2 + 5_000,
                    since_watermark_ms: 0,
                    hourly_deltas: vec![SyncHourlyDelta {
                        provider_id: "antigravity".to_string(),
                        model_id: "gemini-4-neon".to_string(),
                        bucket_start_ms: day2,
                        request_count: 3,
                        observable_step_count: 3,
                        input_tokens: 2_000,
                        output_tokens: 400,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        reasoning_tokens: 0,
                        estimated_cost_micro_usd: 12_000,
                        cache_saved_micro_usd: 0,
                        total_duration_ms: 1_500,
                        tps_sample_count: 1,
                        tps_sum: 60.0,
                        max_output_tps: 60.0,
                        updated_at_ms: day2 + 4_000,
                    }],
                    deleted_hourly_buckets: Vec::new(),
                    replace_all_rollups: true,
                    subscription_snapshots: Vec::new(),
                    payg_snapshots: Vec::new(),
                }),
                encrypted_envelope: None,
            }],
        };
        let replace_json = serde_json::to_string(&replace_pull).expect("serialize replace");
        let report = storage
            .ingest_sync_pull_payload(&replace_json, None, day2 + 6_000)
            .expect("ingest replace");
        assert_eq!(report.hourly_buckets_deleted, 2);
        assert_eq!(report.hourly_buckets_applied, 1);

        storage
            .with_conn(|conn| {
                let h_rows: Vec<(String, i64)> = conn
                    .prepare("SELECT model_id, estimated_cost_micro_usd FROM usage_hourly_rollups WHERE device_id = 'desktop-a'")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(h_rows, vec![("gemini-4-neon".to_string(), 12_000)]);

                let d_rows: Vec<(String, i64)> = conn
                    .prepare("SELECT model_id, estimated_cost_micro_usd FROM usage_daily_rollups WHERE device_id = 'desktop-a'")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(d_rows, vec![("gemini-4-neon".to_string(), 12_000)]);
                Ok(())
            })
            .expect("verify purged rollups");
    }

    #[test]
    fn overview_quota_priority_expires_resetless_windows_after_their_duration() {
        let now_ms = 1_770_000_000_000i64;
        let stale_resetless = RemoteSubscriptionSnapshot {
            device_id: "d1".to_string(),
            device_display_name: "Mac".to_string(),
            plan_id: "stale".to_string(),
            window_id: "5h".to_string(),
            provider_id: "codex".to_string(),
            plan_name: "Stale".to_string(),
            window_label: "5h".to_string(),
            used_percent: 0.0,
            resets_at_ms: None,
            source: "official_cli".to_string(),
            monthly_fee_micro_usd: 0,
            updated_at_ms: now_ms - 60_000,
            account_key: None,
            observed_at_ms: Some(now_ms - 3 * 24 * HOUR_MS),
            changed_at_ms: Some(now_ms - 3 * 24 * HOUR_MS),
        };
        let active_cold = RemoteSubscriptionSnapshot {
            device_id: "d1".to_string(),
            device_display_name: "Mac".to_string(),
            plan_id: "active".to_string(),
            window_id: "5h".to_string(),
            provider_id: "claude_code".to_string(),
            plan_name: "Active".to_string(),
            window_label: "5h".to_string(),
            used_percent: 42.0,
            resets_at_ms: Some(now_ms + 3 * HOUR_MS),
            source: "official_cli".to_string(),
            monthly_fee_micro_usd: 0,
            updated_at_ms: now_ms - 30_000,
            account_key: None,
            observed_at_ms: Some(now_ms - 30_000),
            changed_at_ms: None,
        };
        assert_eq!(
            compare_overview_quota_priority(&active_cold, &stale_resetless, now_ms),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn reset_remote_sync_cache_clears_raw_ledger_so_identical_replay_rebuilds_usage() {
        let storage = Storage::open_in_memory().expect("open");
        let base_ms = chrono::Utc
            .with_ymd_and_hms(2026, 12, 18, 8, 0, 0)
            .single()
            .expect("ts")
            .timestamp_millis();

        let pull_resp = SyncPullResponseV1 {
            ok: true,
            error: None,
            server_seq_ms: base_ms + 5_000,
            next_since_ms: base_ms + 5_000,
            has_more: false,
            items: vec![SyncPullItemV1 {
                mode: "plaintext".to_string(),
                seq_ms: base_ms + 5_000,
                device_id: "win-pc".to_string(),
                envelope: Some(sample_envelope("win-pc", "Windows-PC", base_ms)),
                encrypted_envelope: None,
            }],
        };
        let raw_json = serde_json::to_string(&pull_resp).expect("serialize");

        let r1 = storage
            .ingest_sync_pull_payload(&raw_json, None, base_ms + 6_000)
            .expect("first ingest");
        assert_eq!(r1.hourly_buckets_applied, 1);

        storage
            .reset_remote_sync_cache(base_ms + 7_000)
            .expect("reset cache");
        storage
            .with_conn(|conn| {
                let raw_left: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM remote_raw_hourly_rollups",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(raw_left, 0, "reset must purge remote_raw_hourly_rollups");
                Ok(())
            })
            .expect("verify raw ledger empty");

        let r2 = storage
            .ingest_sync_pull_payload(&raw_json, None, base_ms + 8_000)
            .expect("replay after reset");
        assert_eq!(r2.hourly_buckets_applied, 1);
        storage
            .with_conn(|conn| {
                let h_req: i64 = conn.query_row(
                    "SELECT COALESCE(SUM(request_count), 0) FROM usage_hourly_rollups WHERE device_id = 'win-pc'",
                    [],
                    |r| r.get(0),
                )?;
                let d_req: i64 = conn.query_row(
                    "SELECT COALESCE(SUM(request_count), 0) FROM usage_daily_rollups WHERE device_id = 'win-pc'",
                    [],
                    |r| r.get(0),
                )?;
                assert!(h_req > 0 && h_req == d_req, "usage must rebuild after reset");
                Ok(())
            })
            .expect("verify rebuilt rollups");
    }
}
