//! Cloud sync configuration, envelope building and remote merge.

use super::*;

/// Maximum hourly deltas/tombstones per push chunk so envelopes stay well under
/// the Worker's 1 MiB body limit even across months of history.
pub const MAX_SYNC_BUCKETS_PER_ENVELOPE: usize = 1_200;

/// "Today" and "this month" of the API accounts sent to other devices start at midnight in Beijing.
const BEIJING_OFFSET_MINUTES: i32 = 8 * 60;

/// Split a `SyncEnvelopeV1` into bounded chunks (`max_buckets_per_batch`).
/// When `replace_all_rollups` is requested, batch 0 carries `replace_all_rollups = true`
/// and subsequent continuation batches carry `replace_all_rollups = false`; every batch
/// retains subscription and PAYG snapshots because the Worker replaces those per push.
pub fn split_sync_envelope_batches(
    mut envelope: SyncEnvelopeV1,
    replace_all_rollups: bool,
    max_buckets_per_batch: usize,
) -> Vec<SyncEnvelopeV1> {
    let max_buckets = max_buckets_per_batch.max(1);

    if replace_all_rollups {
        if envelope.hourly_deltas.is_empty() {
            return vec![SyncEnvelopeV1 {
                schema_version: envelope.schema_version,
                device_id: envelope.device_id,
                device_display_name: envelope.device_display_name,
                generated_at_ms: envelope.generated_at_ms,
                since_watermark_ms: envelope.since_watermark_ms,
                hourly_deltas: Vec::new(),
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: true,
                subscription_snapshots: envelope.subscription_snapshots,
                payg_snapshots: envelope.payg_snapshots,
            }];
        }

        let total = envelope.hourly_deltas.len();
        let batch_count = total.div_ceil(max_buckets);
        let mut batches = Vec::with_capacity(batch_count);
        let mut drain_iter = envelope.hourly_deltas.into_iter();
        for idx in 0..batch_count {
            let chunk: Vec<SyncHourlyDelta> = drain_iter.by_ref().take(max_buckets).collect();
            let is_last = idx + 1 == batch_count;
            let subscription_snapshots = if is_last {
                std::mem::take(&mut envelope.subscription_snapshots)
            } else {
                envelope.subscription_snapshots.clone()
            };
            let payg_snapshots = if is_last {
                std::mem::take(&mut envelope.payg_snapshots)
            } else {
                envelope.payg_snapshots.clone()
            };
            batches.push(SyncEnvelopeV1 {
                schema_version: envelope.schema_version,
                device_id: envelope.device_id.clone(),
                device_display_name: envelope.device_display_name.clone(),
                generated_at_ms: envelope.generated_at_ms,
                since_watermark_ms: envelope.since_watermark_ms,
                hourly_deltas: chunk,
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: idx == 0,
                subscription_snapshots,
                payg_snapshots,
            });
        }
        return batches;
    }

    if envelope.hourly_deltas.is_empty() && envelope.deleted_hourly_buckets.is_empty() {
        return vec![SyncEnvelopeV1 {
            schema_version: envelope.schema_version,
            device_id: envelope.device_id,
            device_display_name: envelope.device_display_name,
            generated_at_ms: envelope.generated_at_ms,
            since_watermark_ms: envelope.since_watermark_ms,
            hourly_deltas: Vec::new(),
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: envelope.subscription_snapshots,
            payg_snapshots: envelope.payg_snapshots,
        }];
    }

    let total_items = envelope.hourly_deltas.len() + envelope.deleted_hourly_buckets.len();
    let batch_count = total_items.div_ceil(max_buckets);
    let mut batches = Vec::with_capacity(batch_count);
    let mut d_iter = envelope.hourly_deltas.into_iter();
    let mut t_iter = envelope.deleted_hourly_buckets.into_iter();

    for idx in 0..batch_count {
        let batch_deltas: Vec<SyncHourlyDelta> = d_iter.by_ref().take(max_buckets).collect();
        let remaining = max_buckets - batch_deltas.len();
        let batch_deleted: Vec<SyncDeletedHourlyBucket> = t_iter.by_ref().take(remaining).collect();
        let is_last = idx + 1 == batch_count;
        let subscription_snapshots = if is_last {
            std::mem::take(&mut envelope.subscription_snapshots)
        } else {
            envelope.subscription_snapshots.clone()
        };
        let payg_snapshots = if is_last {
            std::mem::take(&mut envelope.payg_snapshots)
        } else {
            envelope.payg_snapshots.clone()
        };

        batches.push(SyncEnvelopeV1 {
            schema_version: envelope.schema_version,
            device_id: envelope.device_id.clone(),
            device_display_name: envelope.device_display_name.clone(),
            generated_at_ms: envelope.generated_at_ms,
            since_watermark_ms: envelope.since_watermark_ms,
            hourly_deltas: batch_deltas,
            deleted_hourly_buckets: batch_deleted,
            replace_all_rollups: false,
            subscription_snapshots,
            payg_snapshots,
        });
    }

    batches
}

impl Storage {
    pub fn get_sync_config_state(&self) -> CoreResult<SyncConfigState> {
        self.with_read_conn(|conn| {
            conn.query_row(
                r#"
                SELECT enabled, worker_url, e2ee_enabled, e2ee_kdf_salt_hex,
                       last_push_watermark_ms, last_pull_watermark_ms, pull_history_since_ms,
                       last_sync_at_ms, last_sync_error,
                       full_rollup_push_state, full_rollup_push_epoch, updated_at_ms
                FROM sync_state
                WHERE id = 1
                "#,
                [],
                |row| {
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
                },
            )
            .map_err(CoreError::from)
        })
    }

    /// Save the cloud sync configuration. Watermarks belong to one Worker, so connecting to a
    /// different Worker URL restarts pulling from the beginning and re-uploads all local rollups.
    /// So does turning encryption on or off: the Worker then drops what it stored the other way.
    pub fn update_sync_config_state(
        &self,
        enabled: bool,
        worker_url: Option<&str>,
        e2ee_enabled: bool,
        e2ee_kdf_salt_hex: Option<&str>,
    ) -> CoreResult<SyncConfigState> {
        let now_ms = Utc::now().timestamp_millis();
        let cleaned_url = worker_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string());
        if enabled && cleaned_url.is_none() {
            return Err(CoreError::Validation(
                "Worker URL cannot be empty when cloud sync is enabled".to_string(),
            ));
        }
        let cleaned_salt = e2ee_kdf_salt_hex
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(url) = cleaned_url.as_deref() {
                let switched = tx.execute(
                    r#"
                    UPDATE sync_state
                    SET last_push_watermark_ms = 0,
                        last_pull_watermark_ms = 0,
                        pull_history_since_ms = NULL,
                        full_rollup_push_state = 1,
                        full_rollup_push_epoch = full_rollup_push_epoch + 1
                    WHERE id = 1 AND worker_url IS NOT ?1
                    "#,
                    params![url],
                )?;
                let mode_changed = tx.execute(
                    r#"
                    UPDATE sync_state
                    SET full_rollup_push_state = 1,
                        full_rollup_push_epoch = full_rollup_push_epoch + 1
                    WHERE id = 1 AND e2ee_enabled != ?1
                    "#,
                    params![i64::from(e2ee_enabled)],
                )?;
                if switched > 0 || mode_changed > 0 {
                    tx.execute("DELETE FROM local_rollup_tombstones", [])?;
                }
            }
            tx.execute(
                r#"
                UPDATE sync_state
                SET enabled = ?1,
                    worker_url = ?2,
                    e2ee_enabled = ?3,
                    e2ee_kdf_salt_hex = COALESCE(?4, e2ee_kdf_salt_hex),
                    last_sync_error = NULL,
                    updated_at_ms = ?5
                WHERE id = 1
                "#,
                params![
                    i64::from(enabled),
                    cleaned_url,
                    i64::from(e2ee_enabled),
                    cleaned_salt,
                    now_ms,
                ],
            )?;
            tx.commit()?;
            Ok(())
        })?;
        self.forget_live_numbers()?;
        self.get_sync_config_state()
    }

    /// Mark the local device for an authoritative full-rollup replacement push
    /// on the next sync cycle and clear superseded incremental tombstones.
    pub fn request_full_rollup_push(&self, now_ms: i64) -> CoreResult<()> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM local_rollup_tombstones", [])?;
            tx.execute(
                r#"
                UPDATE sync_state
                SET full_rollup_push_state = 1,
                    full_rollup_push_epoch = full_rollup_push_epoch + 1,
                    updated_at_ms = ?1
                WHERE id = 1
                "#,
                params![now_ms],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn record_sync_push_success(
        &self,
        push_watermark_ms: i64,
        synced_at_ms: i64,
    ) -> CoreResult<()> {
        self.record_sync_push_outcome(push_watermark_ms, synced_at_ms, false, 0, false)
    }

    /// Persist push watermark, prune acknowledged incremental tombstones, and transition
    /// `full_rollup_push_state` only if `full_rollup_push_epoch` has not advanced mid-flight.
    pub fn record_sync_push_outcome(
        &self,
        push_watermark_ms: i64,
        synced_at_ms: i64,
        was_full_replace: bool,
        push_epoch: i64,
        worker_acked_replace: bool,
    ) -> CoreResult<()> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                r#"
                UPDATE sync_state
                SET last_push_watermark_ms = MAX(last_push_watermark_ms, ?1),
                    last_sync_at_ms = ?2,
                    last_sync_error = NULL,
                    updated_at_ms = ?2
                WHERE id = 1
                "#,
                params![push_watermark_ms, synced_at_ms],
            )?;
            tx.execute(
                "DELETE FROM local_rollup_tombstones WHERE deleted_at_ms <= ?1",
                params![push_watermark_ms],
            )?;
            if was_full_replace {
                let next_state = if worker_acked_replace { 0i64 } else { 2i64 };
                tx.execute(
                    r#"
                    UPDATE sync_state
                    SET full_rollup_push_state = ?1
                    WHERE id = 1 AND full_rollup_push_epoch = ?2
                    "#,
                    params![next_state, push_epoch],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn record_sync_pull_success(
        &self,
        pull_watermark_ms: i64,
        synced_at_ms: i64,
    ) -> CoreResult<()> {
        self.record_sync_pull_page_outcome(pull_watermark_ms, false, synced_at_ms)
            .map(|_| ())
    }

    pub fn record_sync_pull_page_outcome(
        &self,
        pull_watermark_ms: i64,
        has_more: bool,
        synced_at_ms: i64,
    ) -> CoreResult<(i64, bool)> {
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let outcome = advance_pull_watermark_with_rehydration_guard_tx(
                &tx,
                pull_watermark_ms,
                has_more,
                synced_at_ms,
            )?;
            tx.commit()?;
            Ok(outcome)
        })
    }

    pub fn record_sync_error(&self, err_msg: Option<&str>, at_ms: i64) -> CoreResult<()> {
        self.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE sync_state
                SET last_sync_error = ?1,
                    updated_at_ms = ?2
                WHERE id = 1
                "#,
                params![err_msg, at_ms],
            )?;
            Ok(())
        })
    }

    /// Idempotently merge a pulled remote `SyncEnvelopeV1` without altering local device buckets.
    pub fn apply_remote_sync_envelope_v1(
        &self,
        envelope: &SyncEnvelopeV1,
        received_at_ms: i64,
    ) -> CoreResult<RemoteSyncApplyResult> {
        self.apply_remote_sync_pull_item_v1("plaintext", envelope, received_at_ms)
    }

    /// Idempotently merge a pulled remote `SyncEnvelopeV1` with explicit pull item `mode`
    /// (`"plaintext"` or `"e2ee"`).
    pub fn apply_remote_sync_pull_item_v1(
        &self,
        mode: &str,
        envelope: &SyncEnvelopeV1,
        received_at_ms: i64,
    ) -> CoreResult<RemoteSyncApplyResult> {
        if envelope.schema_version != 1 {
            return Err(CoreError::Validation(format!(
                "Unsupported SyncEnvelope schema_version {}",
                envelope.schema_version
            )));
        }
        let remote_device_id = envelope.device_id.trim();
        if remote_device_id.is_empty() {
            return Err(CoreError::Validation(
                "Remote SyncEnvelope device_id cannot be empty".to_string(),
            ));
        }

        let is_e2ee = mode.trim() == "e2ee";
        let mut live = self.live_numbers()?;
        let outcome = self.with_conn_mut(|conn| {
            let local_dev = query_local_device(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut affected_days: BTreeSet<(String, i64)> = BTreeSet::new();
            let outcome = live.merge_stored_tx(
                &tx,
                &local_dev.device_id,
                envelope,
                received_at_ms,
                &mut affected_days,
                is_e2ee,
            )?;
            rebuild_remote_daily_rollups_tx(&tx, &affected_days)?;
            tx.commit()?;
            Ok(outcome)
        })?;
        live.note_stored(envelope);
        Ok(outcome)
    }

    /// Merge numbers another device sent over the live channel. They may overtake or trail the
    /// stored copy, so whatever that device generated last wins. `None` if it was outdated.
    pub fn apply_live_envelope_v1(
        &self,
        envelope: SyncEnvelopeV1,
        received_at_ms: i64,
    ) -> CoreResult<Option<RemoteSyncApplyResult>> {
        if envelope.replace_all_rollups {
            return Err(CoreError::Validation(
                "Live numbers cannot replace a device's history".to_string(),
            ));
        }
        let mut live = self.live_numbers()?;
        if !live.is_newest(&envelope) {
            return Ok(None);
        }
        let outcome = self.with_conn_mut(|conn| {
            let local_dev = query_local_device(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut affected_days: BTreeSet<(String, i64)> = BTreeSet::new();
            let outcome = merge_remote_envelope_tx(
                &tx,
                &local_dev.device_id,
                &envelope,
                received_at_ms,
                &mut affected_days,
            )?;
            rebuild_remote_daily_rollups_tx(&tx, &affected_days)?;
            tx.commit()?;
            Ok(outcome)
        })?;
        let device_id = envelope.device_id.trim().to_string();
        live.devices.entry(device_id).or_default().live =
            Some((envelope, Instant::now(), received_at_ms));
        Ok(Some(outcome))
    }

    pub(crate) fn live_numbers(&self) -> CoreResult<MutexGuard<'_, LiveNumbers>> {
        self.live
            .lock()
            .map_err(|_| CoreError::Validation("Live numbers mutex poisoned".to_string()))
    }

    /// They belong to one Worker and one passphrase.
    pub(crate) fn forget_live_numbers(&self) -> CoreResult<()> {
        let mut live = self.live_numbers()?;
        live.devices.clear();
        live.key_cache_gen = live.key_cache_gen.wrapping_add(1);
        clear_key_cache(&mut live.keys);
        Ok(())
    }

    pub fn list_remote_subscription_snapshots(
        &self,
    ) -> CoreResult<Vec<RemoteSubscriptionSnapshot>> {
        self.with_read_conn(load_remote_subscription_snapshots)
    }

    /// Quotas of the accounts other devices use, one row per window and account, busiest first. If this
    /// device uses such an account as well, its reading takes part.
    pub fn list_merged_remote_subscriptions(
        &self,
        now_ms: i64,
    ) -> CoreResult<Vec<MergedSubscriptionSnapshot>> {
        self.with_read_conn(|conn| Ok(merged_rows(load_synced_account_groups(conn, now_ms)?)))
    }

    /// Like [`Self::list_merged_remote_subscriptions`], without accounts this device also uses:
    /// those are already covered by its own plans.
    pub fn list_other_account_subscriptions(
        &self,
        now_ms: i64,
    ) -> CoreResult<Vec<MergedSubscriptionSnapshot>> {
        self.with_read_conn(|conn| {
            let local_id = query_local_device(conn)?.device_id;
            let mut groups = load_all_account_groups(conn, now_ms)?;
            groups.retain(|g| !g.includes_device(&local_id));
            Ok(merged_rows(groups))
        })
    }

    pub fn list_remote_payg_snapshots(&self) -> CoreResult<Vec<RemotePaygSnapshot>> {
        self.with_read_conn(load_remote_payg_snapshots)
    }

    /// Synced API balance and credits accounts used by other devices, one row per account.
    /// If this device uses such an account as well, its own reading takes part.
    pub fn list_merged_remote_payg_snapshots(
        &self,
        now_ms: i64,
        tz_offset_minutes: i32,
    ) -> CoreResult<Vec<MergedPaygSnapshot>> {
        self.with_read_conn(|conn| load_merged_synced_payg(conn, now_ms, tz_offset_minutes))
    }

    /// Lightweight delta/tombstone listing for post-push concurrent-change detection without
    /// rebuilding PAYG accounts or subscription snapshots.
    pub fn list_local_sync_deltas_since(
        &self,
        since_watermark_ms: i64,
    ) -> CoreResult<(Vec<SyncHourlyDelta>, Vec<SyncDeletedHourlyBucket>)> {
        self.with_read_conn(|conn| {
            let device = query_local_device(conn)?;
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT provider_id, model_id, bucket_start_ms, request_count,
                       observable_step_count, input_tokens, output_tokens,
                       cache_read_tokens, cache_write_tokens, reasoning_tokens,
                       estimated_cost_micro_usd, cache_saved_micro_usd,
                       total_duration_ms, tps_sample_count, tps_sum, max_output_tps,
                       updated_at_ms
                FROM usage_hourly_rollups
                WHERE device_id = ?1 AND updated_at_ms > ?2
                ORDER BY bucket_start_ms ASC
                "#,
            )?;
            let hourly_deltas = stmt
                .query_map(params![device.device_id, since_watermark_ms], |row| {
                    Ok(SyncHourlyDelta {
                        provider_id: row.get(0)?,
                        model_id: row.get(1)?,
                        bucket_start_ms: row.get(2)?,
                        request_count: row.get(3)?,
                        observable_step_count: row.get(4)?,
                        input_tokens: row.get(5)?,
                        output_tokens: row.get(6)?,
                        cache_read_tokens: row.get(7)?,
                        cache_write_tokens: row.get(8)?,
                        reasoning_tokens: row.get(9)?,
                        estimated_cost_micro_usd: row.get(10)?,
                        cache_saved_micro_usd: row.get(11)?,
                        total_duration_ms: row.get(12)?,
                        tps_sample_count: row.get(13)?,
                        tps_sum: row.get(14)?,
                        max_output_tps: row.get(15)?,
                        updated_at_ms: row.get(16)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;

            let mut tomb_stmt = conn.prepare_cached(
                r#"
                SELECT provider_id, model_id, bucket_start_ms, deleted_at_ms
                FROM local_rollup_tombstones
                WHERE device_id = ?1 AND deleted_at_ms > ?2
                ORDER BY bucket_start_ms ASC
                "#,
            )?;
            let deleted_hourly_buckets = tomb_stmt
                .query_map(params![device.device_id, since_watermark_ms], |row| {
                    Ok(SyncDeletedHourlyBucket {
                        provider_id: row.get(0)?,
                        model_id: row.get(1)?,
                        bucket_start_ms: row.get(2)?,
                        deleted_at_ms: row.get(3)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;

            Ok((hourly_deltas, deleted_hourly_buckets))
        })
    }

    /// Apply a batch of remote pulled envelopes in a single immediate SQLite transaction,
    /// rebuilding affected daily rollups and refreshing inferred account links once.
    pub fn apply_remote_envelopes_batch_v1(
        &self,
        items: &[(SyncEnvelopeV1, bool)],
        received_at_ms: i64,
    ) -> CoreResult<Vec<RemoteSyncApplyResult>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut live = self.live_numbers()?;
        let outcomes = self.with_conn_mut(|conn| {
            let local_dev = query_local_device(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut affected_days: BTreeSet<(String, i64)> = BTreeSet::new();
            let mut outcomes = Vec::with_capacity(items.len());
            let mut any_remote = false;
            for (envelope, is_e2ee) in items {
                let outcome = live.merge_stored_tx_opts(
                    &tx,
                    &local_dev.device_id,
                    envelope,
                    received_at_ms,
                    &mut affected_days,
                    *is_e2ee,
                    false,
                )?;
                if outcome.device_id != local_dev.device_id {
                    any_remote = true;
                }
                outcomes.push(outcome);
            }
            if any_remote {
                refresh_inferred_account_links(&tx, received_at_ms)?;
                crate::account_quota::mark_vanished_codex_windows(&tx, received_at_ms)?;
            }
            rebuild_remote_daily_rollups_tx(&tx, &affected_days)?;
            tx.commit()?;
            Ok(outcomes)
        })?;
        for (envelope, _) in items {
            live.note_stored(envelope);
        }
        Ok(outcomes)
    }

    /// Build a Phase 2 ready `SyncEnvelopeV1` containing only desensitized hourly deltas,
    /// subscription window percentages/fees, and PAYG balance snapshots updated since `since_watermark_ms`.
    pub fn build_sync_envelope_v1(
        &self,
        since_watermark_ms: i64,
        now_ms: i64,
    ) -> CoreResult<SyncEnvelopeV1> {
        // Read PAYG snapshots, subscription windows, and rollups inside one WAL read snapshot
        // so concurrent ingestion can never pair one account's balance with another's window
        // AND without blocking ingestion writes on the single writer mutex.
        self.with_read_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let payg_statuses =
                query_own_payg_accounts_conn(&tx, now_ms, BEIJING_OFFSET_MINUTES, true, false)?;
            let payg_snapshots: Vec<SyncPaygSnapshot> = payg_statuses
                .into_iter()
                .map(|(st, account_key, cycle_reset_ms)| SyncPaygSnapshot {
                    account_id: st.account.account_id,
                    provider_id: st.account.provider_id,
                    account_name: st.account.account_name,
                    enabled: st.account.enabled,
                    currency: st.official_balance.as_ref().map(|b| b.currency.clone()),
                    total_balance_micro: st
                        .official_balance
                        .as_ref()
                        .and_then(|b| b.total_balance_micro),
                    granted_balance_micro: st
                        .official_balance
                        .as_ref()
                        .and_then(|b| b.granted_balance_micro),
                    topped_up_balance_micro: st
                        .official_balance
                        .as_ref()
                        .and_then(|b| b.topped_up_balance_micro),
                    remaining_manual_balance_micro_usd: st.remaining_manual_balance_micro_usd,
                    monthly_budget_micro_usd: st.account.monthly_budget_micro_usd,
                    today_cost_micro_usd: st.today_cost_micro_usd,
                    month_cost_micro_usd: st.month_cost_micro_usd,
                    fetched_at_ms: st.official_balance.as_ref().map(|b| b.fetched_at_ms),
                    updated_at_ms: st.account.updated_at_ms,
                    account_key,
                    device_scoped_spend: true,
                    cycle_reset_ms,
                })
                .collect();

            let device = query_local_device(&tx)?;
            let prefs = load_preferences(&tx)?;

            let mut stmt = tx.prepare_cached(
                r#"
                SELECT provider_id, model_id, bucket_start_ms, request_count,
                       observable_step_count, input_tokens, output_tokens,
                       cache_read_tokens, cache_write_tokens, reasoning_tokens,
                       estimated_cost_micro_usd, cache_saved_micro_usd,
                       total_duration_ms, tps_sample_count, tps_sum, max_output_tps,
                       updated_at_ms
                FROM usage_hourly_rollups
                WHERE device_id = ?1 AND updated_at_ms > ?2
                ORDER BY bucket_start_ms ASC
                "#,
            )?;

            let rows = stmt.query_map(params![device.device_id, since_watermark_ms], |row| {
                Ok(SyncHourlyDelta {
                    provider_id: row.get(0)?,
                    model_id: row.get(1)?,
                    bucket_start_ms: row.get(2)?,
                    request_count: row.get(3)?,
                    observable_step_count: row.get(4)?,
                    input_tokens: row.get(5)?,
                    output_tokens: row.get(6)?,
                    cache_read_tokens: row.get(7)?,
                    cache_write_tokens: row.get(8)?,
                    reasoning_tokens: row.get(9)?,
                    estimated_cost_micro_usd: row.get(10)?,
                    cache_saved_micro_usd: row.get(11)?,
                    total_duration_ms: row.get(12)?,
                    tps_sample_count: row.get(13)?,
                    tps_sum: row.get(14)?,
                    max_output_tps: row.get(15)?,
                    updated_at_ms: row.get(16)?,
                })
            })?;

            let mut hourly_deltas = Vec::new();
            for row in rows {
                hourly_deltas.push(row?);
            }
            drop(stmt);

            let mut tomb_stmt = tx.prepare_cached(
                r#"
                SELECT provider_id, model_id, bucket_start_ms, deleted_at_ms
                FROM local_rollup_tombstones
                WHERE device_id = ?1 AND deleted_at_ms > ?2
                ORDER BY bucket_start_ms ASC
                "#,
            )?;
            let tomb_rows = tomb_stmt.query_map(params![device.device_id, since_watermark_ms], |row| {
                Ok(SyncDeletedHourlyBucket {
                    provider_id: row.get(0)?,
                    model_id: row.get(1)?,
                    bucket_start_ms: row.get(2)?,
                    deleted_at_ms: row.get(3)?,
                })
            })?;
            let mut deleted_hourly_buckets = Vec::new();
            for row in tomb_rows {
                deleted_hourly_buckets.push(row?);
            }
            drop(tomb_stmt);

            let plans = load_subscription_plans(&tx)?;
            let observed = load_observed_rate_limits(&tx)?;
            let observed_change_times = load_observed_rate_limit_change_times(&tx)?;

            let mut configured_providers: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut subscription_snapshots = Vec::new();
            for plan in plans.iter().filter(|p| p.enabled && p.is_user_configured) {
                configured_providers.insert(plan.provider_id.to_ascii_lowercase());
                // SyncSubscriptionSnapshot only transmits authoritative observed windows (not
                // local_estimation or burn_rate_per_hour), so scanning 31d of usage_events is unnecessary.
                let eval = evaluate_subscription_plan(plan, &[], &observed, now_ms);
                for win in eval.windows {
                    let changed_at_ms = win
                        .observed_window_name
                        .as_deref()
                        .and_then(|window_name| {
                            observed_change_times
                                .get(&(
                                    plan.provider_id.to_ascii_lowercase(),
                                    window_name.to_ascii_lowercase(),
                                ))
                                .copied()
                        });
                    subscription_snapshots.push(SyncSubscriptionSnapshot {
                        plan_id: plan.plan_id.clone(),
                        provider_id: plan.provider_id.clone(),
                        plan_name: plan.plan_name.clone(),
                        window_id: win.window_id,
                        window_label: win.label,
                        used_percent: win.used_percent,
                        resets_at_ms: win.resets_at_ms,
                        source: win.source,
                        monthly_fee_micro_usd: plan.monthly_fee_micro_usd,
                        account_key: win.account_key,
                        observed_at_ms: win.observed_at_ms,
                        changed_at_ms,
                    });
                }
            }

            // Also include unbound official observed quota windows not covered by a configured plan.
            let mut sorted_observed: Vec<&ObservedRateLimitWindow> = observed
                .iter()
                .filter(|obs| {
                    obs.source.as_deref() != Some("local_log_hint")
                        && obs.window_name != "tier_hint"
                        && !configured_providers.contains(&obs.provider_id.to_ascii_lowercase())
                })
                .collect();
            sorted_observed.sort_by_key(|a| std::cmp::Reverse(a.observed_at_ms));

            let mut emitted_unbound: std::collections::HashSet<(String, String)> =
                std::collections::HashSet::new();
            for obs in sorted_observed {
                let rule = infer_window_rule_from_observed(
                    &obs.provider_id,
                    obs,
                    &[],
                    None,
                    None,
                );
                let win = crate::subscription::evaluate_window(
                    &obs.provider_id,
                    &rule,
                    &[],
                    &observed,
                    now_ms,
                );
                if win.source == "local_estimation" {
                    continue;
                }
                let dedup_key = (
                    obs.provider_id.to_ascii_lowercase(),
                    win.window_id.to_ascii_lowercase(),
                );
                if !emitted_unbound.insert(dedup_key) {
                    continue;
                }
                let plan_name = obs
                    .plan_hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        format!("{} 官方限额", provider_ids::display_name(&obs.provider_id))
                    });
                subscription_snapshots.push(SyncSubscriptionSnapshot {
                    plan_id: format!("observed:{}", obs.provider_id),
                    provider_id: obs.provider_id.clone(),
                    plan_name,
                    window_id: win.window_id,
                    window_label: win.label,
                    used_percent: win.used_percent,
                    resets_at_ms: win.resets_at_ms,
                    source: win.source,
                    monthly_fee_micro_usd: 0,
                    account_key: win.account_key,
                    observed_at_ms: win.observed_at_ms,
                    changed_at_ms: observed_change_times
                        .get(&(
                            obs.provider_id.to_ascii_lowercase(),
                            obs.window_name.to_ascii_lowercase(),
                        ))
                        .copied(),
                });
            }

            let env = SyncEnvelopeV1 {
                schema_version: 1,
                device_id: device.device_id,
                device_display_name: prefs.device_display_name,
                generated_at_ms: now_ms,
                since_watermark_ms,
                hourly_deltas,
                deleted_hourly_buckets,
                replace_all_rollups: false,
                subscription_snapshots,
                payg_snapshots,
            };
            tx.commit()?;
            Ok(env)
        })
    }
}

pub(crate) fn load_remote_payg_snapshots(conn: &Connection) -> CoreResult<Vec<RemotePaygSnapshot>> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT p.device_id, p.device_display_name, p.account_id, p.provider_id, p.account_name,
               p.enabled, p.currency, p.total_balance_micro, p.granted_balance_micro,
               p.topped_up_balance_micro, p.remaining_manual_balance_micro_usd,
               p.monthly_budget_micro_usd, p.today_cost_micro_usd, p.month_cost_micro_usd,
               p.fetched_at_ms, p.updated_at_ms, p.account_key, p.device_scoped_spend, p.cycle_reset_ms,
               inv.max_invalidated_reset_ms
        FROM remote_payg_snapshots p
        LEFT JOIN (
            SELECT device_id, LOWER(provider_id) AS provider_lower,
                   MAX(invalidated_reset_ms) AS max_invalidated_reset_ms
            FROM remote_subscription_snapshots
            WHERE invalidated_reset_ms IS NOT NULL
            GROUP BY device_id, LOWER(provider_id)
        ) inv
          ON inv.device_id = p.device_id AND inv.provider_lower = LOWER(p.provider_id)
        ORDER BY p.device_display_name ASC, p.provider_id ASC, p.account_name ASC
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(RemotePaygSnapshot {
            device_id: row.get(0)?,
            device_display_name: row.get(1)?,
            account_id: row.get(2)?,
            provider_id: row.get(3)?,
            account_name: row.get(4)?,
            enabled: row.get::<_, i64>(5)? != 0,
            currency: row.get(6)?,
            total_balance_micro: row.get(7)?,
            granted_balance_micro: row.get(8)?,
            topped_up_balance_micro: row.get(9)?,
            remaining_manual_balance_micro_usd: row.get(10)?,
            monthly_budget_micro_usd: row.get(11)?,
            today_cost_micro_usd: row.get(12)?,
            month_cost_micro_usd: row.get(13)?,
            fetched_at_ms: row.get(14)?,
            updated_at_ms: row.get(15)?,
            account_key: row.get(16)?,
            device_scoped_spend: row.get::<_, i64>(17)? != 0,
            cycle_reset_ms: row.get(18)?,
            invalidated_cycle_reset_ms: row.get(19)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(crate) fn load_remote_subscription_snapshots(
    conn: &Connection,
) -> CoreResult<Vec<RemoteSubscriptionSnapshot>> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT device_id, device_display_name, plan_id, window_id, provider_id,
               plan_name, window_label, used_percent, resets_at_ms, source,
               monthly_fee_micro_usd, updated_at_ms, account_key, observed_at_ms, changed_at_ms
        FROM remote_subscription_snapshots
        ORDER BY device_display_name ASC, provider_id ASC, window_id ASC
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(RemoteSubscriptionSnapshot {
            device_id: row.get(0)?,
            device_display_name: row.get(1)?,
            plan_id: row.get(2)?,
            window_id: row.get(3)?,
            provider_id: row.get(4)?,
            plan_name: row.get(5)?,
            window_label: row.get(6)?,
            used_percent: row.get(7)?,
            resets_at_ms: row.get::<_, Option<i64>>(8)?.filter(|&ts| ts > 0),
            source: row.get(9)?,
            monthly_fee_micro_usd: row.get(10)?,
            updated_at_ms: row.get(11)?,
            account_key: row.get(12)?,
            observed_at_ms: row.get(13)?,
            changed_at_ms: row.get(14)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// How long live numbers count against a stored copy. Each device uploads every minute while it
/// changes, so later on a difference can only stem from a clock that was set back.
const LIVE_PRECEDENCE: Duration = Duration::from_secs(180);

/// Upper bound on cached derived E2EE keys kept in memory across sync sessions.
pub(crate) const MAX_E2EE_KEY_CACHE_ENTRIES: usize = 64;

/// The latest live numbers per device. A pull may bring back an older stored copy, after which they
/// have to be applied again.
#[derive(Default)]
pub(crate) struct LiveNumbers {
    devices: HashMap<String, LiveDevice>,
    /// Derived decryption keys. Deriving one for every message would keep a phone busy.
    pub(crate) keys: HashMap<String, [u8; 32]>,
    /// Generation bumped on cache reset so an in-flight derivation cannot repopulate stale keys.
    pub(crate) key_cache_gen: u64,
}

impl Drop for LiveNumbers {
    fn drop(&mut self) {
        clear_key_cache(&mut self.keys);
    }
}

#[derive(Default)]
struct LiveDevice {
    live: Option<(SyncEnvelopeV1, Instant, i64)>,
    stored_at_ms: Option<(i64, Instant)>,
}

impl LiveNumbers {
    fn is_newest(&self, envelope: &SyncEnvelopeV1) -> bool {
        let Some(device) = self.devices.get(envelope.device_id.trim()) else {
            return true;
        };
        let live = device
            .live
            .as_ref()
            .map(|(env, at, _)| (env.generated_at_ms, *at));
        [live, device.stored_at_ms]
            .into_iter()
            .flatten()
            .all(|(generated_at_ms, at)| {
                generated_at_ms <= envelope.generated_at_ms || at.elapsed() > LIVE_PRECEDENCE
            })
    }

    /// Merge a pulled envelope, keeping live quota/PAYG snapshots untouched when newer live numbers
    /// are active so slow historical pulls never wipe or reclamp earlier live observations.
    pub(crate) fn merge_stored_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        local_device_id: &str,
        envelope: &SyncEnvelopeV1,
        received_at_ms: i64,
        affected_days: &mut BTreeSet<(String, i64)>,
        is_e2ee: bool,
    ) -> CoreResult<RemoteSyncApplyResult> {
        self.merge_stored_tx_opts(
            tx,
            local_device_id,
            envelope,
            received_at_ms,
            affected_days,
            is_e2ee,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn merge_stored_tx_opts(
        &self,
        tx: &rusqlite::Transaction<'_>,
        local_device_id: &str,
        envelope: &SyncEnvelopeV1,
        received_at_ms: i64,
        affected_days: &mut BTreeSet<(String, i64)>,
        is_e2ee: bool,
        refresh_links: bool,
    ) -> CoreResult<RemoteSyncApplyResult> {
        let newer_live = self
            .devices
            .get(envelope.device_id.trim())
            .and_then(|device| device.live.as_ref())
            .filter(|(live, at, _)| {
                live.generated_at_ms > envelope.generated_at_ms && at.elapsed() <= LIVE_PRECEDENCE
            });
        let mut outcome = merge_remote_envelope_with_options_tx(
            tx,
            local_device_id,
            envelope,
            received_at_ms,
            affected_days,
            newer_live.is_none(),
            true,
            is_e2ee,
            refresh_links && newer_live.is_none(),
        )?;
        if let Some((live_env, _, live_received_ms)) = newer_live {
            // Re-apply live rollup deltas (for example after a slow `replace_all_rollups` pull)
            // while leaving the already-clamped live quota/PAYG snapshots untouched (`false`).
            let newer = merge_remote_envelope_with_options_tx(
                tx,
                local_device_id,
                live_env,
                *live_received_ms,
                affected_days,
                false,
                false,
                is_e2ee,
                refresh_links,
            )?;
            outcome.hourly_buckets_applied += newer.hourly_buckets_applied;
            outcome.hourly_buckets_deleted += newer.hourly_buckets_deleted;
        }
        Ok(outcome)
    }

    pub(crate) fn note_stored(&mut self, envelope: &SyncEnvelopeV1) {
        self.devices
            .entry(envelope.device_id.trim().to_string())
            .or_default()
            .stored_at_ms = Some((envelope.generated_at_ms, Instant::now()));
    }
}

pub(crate) fn advance_pull_watermark_with_rehydration_guard_tx(
    tx: &rusqlite::Transaction<'_>,
    next_since_ms: i64,
    has_more: bool,
    now_ms: i64,
) -> CoreResult<(i64, bool)> {
    let has_deferred: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM remote_devices_pending_rehydration WHERE deferred_pull != 0)",
        [],
        |r| r.get(0),
    )?;
    if has_deferred {
        tx.execute(
            "UPDATE remote_devices_pending_rehydration SET deferred_pull = 0",
            [],
        )?;
        tx.execute(
            r#"
            UPDATE sync_state
            SET last_pull_watermark_ms = 0,
                pull_history_since_ms = 0,
                last_sync_at_ms = ?1,
                last_sync_error = NULL,
                updated_at_ms = ?1
            WHERE id = 1
            "#,
            params![now_ms],
        )?;
        Ok((0, true))
    } else {
        let (prev_watermark, prev_history_since): (i64, Option<i64>) = tx.query_row(
            "SELECT last_pull_watermark_ms, pull_history_since_ms FROM sync_state WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let effective = prev_watermark.max(next_since_ms);
        let next_history_since = if has_more {
            Some(
                prev_history_since
                    .unwrap_or(prev_watermark)
                    .min(prev_watermark)
                    .max(0),
            )
        } else {
            None
        };
        tx.execute(
            r#"
            UPDATE sync_state
            SET last_pull_watermark_ms = ?1,
                pull_history_since_ms = ?2,
                last_sync_at_ms = ?3,
                last_sync_error = NULL,
                updated_at_ms = ?3
            WHERE id = 1
            "#,
            params![effective, next_history_since, now_ms],
        )?;
        Ok((effective, false))
    }
}

pub(crate) fn merge_remote_envelope_tx(
    tx: &rusqlite::Transaction<'_>,
    local_device_id: &str,
    envelope: &SyncEnvelopeV1,
    received_at_ms: i64,
    affected_days: &mut BTreeSet<(String, i64)>,
) -> CoreResult<RemoteSyncApplyResult> {
    merge_remote_envelope_with_options_tx(
        tx,
        local_device_id,
        envelope,
        received_at_ms,
        affected_days,
        true,
        false,
        false,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn merge_remote_envelope_with_options_tx(
    tx: &rusqlite::Transaction<'_>,
    local_device_id: &str,
    envelope: &SyncEnvelopeV1,
    received_at_ms: i64,
    affected_days: &mut BTreeSet<(String, i64)>,
    apply_snapshots: bool,
    is_stored_pull: bool,
    is_e2ee: bool,
    refresh_links: bool,
) -> CoreResult<RemoteSyncApplyResult> {
    if envelope.schema_version != 1 {
        return Err(CoreError::Validation(format!(
            "Unsupported SyncEnvelope schema_version {}",
            envelope.schema_version
        )));
    }
    let remote_device_id = envelope.device_id.trim();
    if remote_device_id.is_empty() {
        return Err(CoreError::Validation(
            "Remote SyncEnvelope device_id cannot be empty".to_string(),
        ));
    }
    if remote_device_id == local_device_id {
        return Ok(RemoteSyncApplyResult {
            device_id: remote_device_id.to_string(),
            hourly_buckets_applied: 0,
            hourly_buckets_deleted: 0,
            subscription_snapshots_applied: 0,
            payg_snapshots_applied: 0,
        });
    }

    let display_name = if envelope.device_display_name.trim().is_empty() {
        remote_device_id.to_string()
    } else {
        envelope.device_display_name.trim().to_string()
    };

    tx.execute(
        r#"
        INSERT INTO devices (device_id, device_name, platform, created_at_ms)
        VALUES (?1, ?2, 'remote', ?3)
        ON CONFLICT(device_id) DO UPDATE SET
            device_name = excluded.device_name
        "#,
        params![remote_device_id, display_name, received_at_ms],
    )?;

    let mut hourly_applied = 0usize;
    let mut hourly_deleted = 0usize;
    let pending_rehydration: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM remote_devices_pending_rehydration WHERE device_id = ?1)",
        params![remote_device_id],
        |r| r.get(0),
    )?;
    // Require concrete proof of a complete baseline (`replace_all_rollups` or a stored plaintext
    // `since = 0` envelope) before purging pre-existing v25 rollups. Encrypted multi-chunk uploads
    // carry `since_watermark_ms = 0` on continuation chunks with `replace_all_rollups = false`, so
    // E2EE requires the explicit replacement marker; while truncated E2EE / live streams freeze
    // only ambiguous pre-v26 folded buckets and accept all new unambiguous buckets normally.
    let is_full_rollup_baseline = envelope.replace_all_rollups
        || (is_stored_pull && !is_e2ee && pending_rehydration && envelope.since_watermark_ms == 0);
    let defer_partial_plaintext =
        pending_rehydration && !is_full_rollup_baseline && is_stored_pull && !is_e2ee;
    let filter_frozen_v25_buckets =
        pending_rehydration && !is_full_rollup_baseline && !defer_partial_plaintext;
    if defer_partial_plaintext {
        tx.execute(
            "UPDATE remote_devices_pending_rehydration SET deferred_pull = 1 WHERE device_id = ?1",
            params![remote_device_id],
        )?;
    }
    if is_full_rollup_baseline {
        tx.execute(
            "DELETE FROM remote_raw_hourly_rollups WHERE device_id = ?1",
            params![remote_device_id],
        )?;
        if envelope.replace_all_rollups {
            tx.execute(
                "DELETE FROM remote_raw_hourly_tombstones WHERE device_id = ?1 AND deleted_at_ms <= ?2",
                params![remote_device_id, envelope.generated_at_ms],
            )?;
        }
        let removed = tx.execute(
            "DELETE FROM usage_hourly_rollups WHERE device_id = ?1",
            params![remote_device_id],
        )?;
        tx.execute(
            "DELETE FROM usage_daily_rollups WHERE device_id = ?1",
            params![remote_device_id],
        )?;
        if pending_rehydration {
            tx.execute(
                "DELETE FROM remote_activity WHERE device_id = ?1",
                params![remote_device_id],
            )?;
            tx.execute(
                "DELETE FROM remote_devices_pending_rehydration WHERE device_id = ?1",
                params![remote_device_id],
            )?;
        }
        hourly_deleted += removed;
    }
    if !defer_partial_plaintext && !envelope.hourly_deltas.is_empty() {
        let mut applied_canonical_buckets: BTreeSet<(String, String, i64)> = BTreeSet::new();
        let needs_reprice = envelope
            .hourly_deltas
            .iter()
            .any(|d| canonical_model_id(&d.model_id) != d.model_id.trim());
        let pricing_catalog = if needs_reprice {
            crate::storage::migrations::effective_migration_pricing_catalog(tx)?
        } else {
            Vec::new()
        };

        // Fold only exact duplicate raw `(provider_id, raw_model_id, bucket_start_ms)` entries
        // within the same envelope. Distinct raw spellings (such as `gemini-neon` and
        // `gemini-4-neon` from an un-upgraded peer) stay separate in `remote_raw_hourly_rollups`
        // so incremental single-variant updates never overwrite sibling canonical contributions.
        let mut raw_deltas: BTreeMap<(String, String, i64), SyncHourlyDelta> = BTreeMap::new();
        for delta in &envelope.hourly_deltas {
            let raw_model = delta.model_id.trim().to_string();
            let key = (
                delta.provider_id.clone(),
                raw_model.clone(),
                delta.bucket_start_ms,
            );
            raw_deltas
                .entry(key)
                .and_modify(|acc| {
                    acc.request_count += delta.request_count;
                    acc.observable_step_count += delta.observable_step_count;
                    acc.input_tokens += delta.input_tokens;
                    acc.output_tokens += delta.output_tokens;
                    acc.cache_read_tokens += delta.cache_read_tokens;
                    acc.cache_write_tokens += delta.cache_write_tokens;
                    acc.reasoning_tokens += delta.reasoning_tokens;
                    acc.estimated_cost_micro_usd += delta.estimated_cost_micro_usd;
                    acc.cache_saved_micro_usd += delta.cache_saved_micro_usd;
                    acc.total_duration_ms += delta.total_duration_ms;
                    acc.tps_sample_count += delta.tps_sample_count;
                    acc.tps_sum += delta.tps_sum;
                    acc.max_output_tps = acc.max_output_tps.max(delta.max_output_tps);
                    acc.updated_at_ms = acc.updated_at_ms.max(delta.updated_at_ms);
                })
                .or_insert_with(|| {
                    let mut cloned = delta.clone();
                    cloned.model_id = raw_model;
                    cloned
                });
        }

        let mut seed_existing_stmt = tx.prepare_cached(
            r#"
            INSERT OR IGNORE INTO remote_raw_hourly_rollups (
                device_id, provider_id, raw_model_id, canonical_model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            )
            SELECT device_id, provider_id, model_id, ?3, bucket_start_ms,
                   request_count, observable_step_count, input_tokens, output_tokens,
                   cache_read_tokens, cache_write_tokens, reasoning_tokens,
                   estimated_cost_micro_usd, cache_saved_micro_usd,
                   total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            FROM usage_hourly_rollups
            WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4
              AND NOT EXISTS (
                  SELECT 1 FROM remote_raw_hourly_rollups r
                  WHERE r.device_id = ?1 AND r.provider_id = ?2
                    AND r.canonical_model_id = ?3 AND r.bucket_start_ms = ?4
              )
            "#,
        )?;

        let mut raw_upsert_stmt = tx.prepare_cached(
            r#"
            INSERT INTO remote_raw_hourly_rollups (
                device_id, provider_id, raw_model_id, canonical_model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12,
                ?13, ?14,
                ?15, ?16, ?17, ?18, ?19
            )
            ON CONFLICT(device_id, provider_id, raw_model_id, bucket_start_ms) DO UPDATE SET
                canonical_model_id = excluded.canonical_model_id,
                request_count = excluded.request_count,
                observable_step_count = excluded.observable_step_count,
                input_tokens = excluded.input_tokens,
                output_tokens = excluded.output_tokens,
                cache_read_tokens = excluded.cache_read_tokens,
                cache_write_tokens = excluded.cache_write_tokens,
                reasoning_tokens = excluded.reasoning_tokens,
                estimated_cost_micro_usd = excluded.estimated_cost_micro_usd,
                cache_saved_micro_usd = excluded.cache_saved_micro_usd,
                total_duration_ms = excluded.total_duration_ms,
                tps_sample_count = excluded.tps_sample_count,
                tps_sum = excluded.tps_sum,
                max_output_tps = excluded.max_output_tps,
                updated_at_ms = excluded.updated_at_ms
            WHERE excluded.updated_at_ms > remote_raw_hourly_rollups.updated_at_ms
               OR (excluded.updated_at_ms = remote_raw_hourly_rollups.updated_at_ms
                   AND (excluded.request_count != remote_raw_hourly_rollups.request_count
                        OR excluded.input_tokens != remote_raw_hourly_rollups.input_tokens
                        OR excluded.output_tokens != remote_raw_hourly_rollups.output_tokens
                        OR excluded.estimated_cost_micro_usd != remote_raw_hourly_rollups.estimated_cost_micro_usd))
            "#,
        )?;

        let mut canonical_sync_stmt = tx.prepare_cached(
            r#"
            INSERT INTO usage_hourly_rollups (
                device_id, provider_id, model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            )
            SELECT
                device_id, provider_id, canonical_model_id, bucket_start_ms,
                SUM(request_count), SUM(observable_step_count),
                SUM(input_tokens), SUM(output_tokens),
                SUM(cache_read_tokens), SUM(cache_write_tokens), SUM(reasoning_tokens),
                SUM(estimated_cost_micro_usd), SUM(cache_saved_micro_usd),
                SUM(total_duration_ms), SUM(tps_sample_count), SUM(tps_sum),
                MAX(max_output_tps), MAX(updated_at_ms)
            FROM remote_raw_hourly_rollups
            WHERE device_id = ?1 AND provider_id = ?2 AND canonical_model_id = ?3 AND bucket_start_ms = ?4
            GROUP BY device_id, provider_id, canonical_model_id, bucket_start_ms
            ON CONFLICT(device_id, provider_id, model_id, bucket_start_ms) DO UPDATE SET
                request_count = excluded.request_count,
                observable_step_count = excluded.observable_step_count,
                input_tokens = excluded.input_tokens,
                output_tokens = excluded.output_tokens,
                cache_read_tokens = excluded.cache_read_tokens,
                cache_write_tokens = excluded.cache_write_tokens,
                reasoning_tokens = excluded.reasoning_tokens,
                estimated_cost_micro_usd = excluded.estimated_cost_micro_usd,
                cache_saved_micro_usd = excluded.cache_saved_micro_usd,
                total_duration_ms = excluded.total_duration_ms,
                tps_sample_count = excluded.tps_sample_count,
                tps_sum = excluded.tps_sum,
                max_output_tps = excluded.max_output_tps,
                updated_at_ms = excluded.updated_at_ms
            "#,
        )?;

        // Buckets are also rewritten when only their cost changes or requests move to another model,
        // so activity is dated by the update that last added usage. It cannot be later than the hour
        // the bucket covers.
        let mut activity_stmt = tx.prepare_cached(
            r#"
            INSERT INTO remote_activity (
                device_id, provider_id, model_id, bucket_start_ms,
                usage_total, updated_at_ms, last_active_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, MIN(?6, ?4 + 3600000))
            ON CONFLICT(device_id, provider_id, model_id) DO UPDATE SET
                bucket_start_ms = excluded.bucket_start_ms,
                usage_total = excluded.usage_total,
                updated_at_ms = excluded.updated_at_ms,
                last_active_at_ms = CASE
                    WHEN excluded.bucket_start_ms > remote_activity.bucket_start_ms
                      OR excluded.usage_total > remote_activity.usage_total
                    THEN excluded.last_active_at_ms
                    ELSE remote_activity.last_active_at_ms
                END
            WHERE excluded.bucket_start_ms > remote_activity.bucket_start_ms
               OR (excluded.bucket_start_ms = remote_activity.bucket_start_ms
                   AND excluded.updated_at_ms >= remote_activity.updated_at_ms)
            "#,
        )?;

        let mut is_frozen_v25_bucket_stmt = tx.prepare_cached(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM usage_hourly_rollups h
                WHERE h.device_id = ?1
                  AND h.provider_id = ?2
                  AND h.model_id = ?3
                  AND h.bucket_start_ms = ?4
            ) AND NOT EXISTS(
                SELECT 1 FROM remote_raw_hourly_rollups r
                WHERE r.device_id = ?1
                  AND r.provider_id = ?2
                  AND r.canonical_model_id = ?3
                  AND r.bucket_start_ms = ?4
            )
            "#,
        )?;
        let mut tomb_check_stmt = tx.prepare_cached(
            r#"
            SELECT deleted_at_ms
            FROM remote_raw_hourly_tombstones
            WHERE device_id = ?1 AND provider_id = ?2 AND raw_model_id = ?3 AND bucket_start_ms = ?4
            "#,
        )?;
        let mut tomb_clear_stmt = tx.prepare_cached(
            r#"
            DELETE FROM remote_raw_hourly_tombstones
            WHERE device_id = ?1 AND provider_id = ?2 AND raw_model_id = ?3 AND bucket_start_ms = ?4
              AND deleted_at_ms < ?5
            "#,
        )?;
        let mut readback_stmt = tx.prepare_cached(
            r#"
            SELECT request_count,
                   request_count + input_tokens + output_tokens
                       + cache_read_tokens + cache_write_tokens + reasoning_tokens,
                   updated_at_ms
            FROM usage_hourly_rollups
            WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4
            "#,
        )?;
        let has_remote_tombstones: bool = tx
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM remote_raw_hourly_tombstones WHERE device_id = ?1 LIMIT 1)",
            )?
            .query_row(params![remote_device_id], |r| r.get(0))?;

        for delta in raw_deltas.values() {
            let raw_model = delta.model_id.as_str();
            let canonical_model = canonical_model_id(raw_model);
            if filter_frozen_v25_buckets
                && is_frozen_v25_bucket_stmt.query_row(
                    params![
                        remote_device_id,
                        delta.provider_id,
                        canonical_model,
                        delta.bucket_start_ms,
                    ],
                    |r| r.get::<_, bool>(0),
                )?
            {
                continue;
            }
            if has_remote_tombstones {
                let tomb_deleted_at: Option<i64> = tomb_check_stmt
                    .query_row(
                        params![
                            remote_device_id,
                            delta.provider_id,
                            raw_model,
                            delta.bucket_start_ms
                        ],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(del_ms) = tomb_deleted_at {
                    if delta.updated_at_ms <= del_ms {
                        continue;
                    }
                    tomb_clear_stmt.execute(params![
                        remote_device_id,
                        delta.provider_id,
                        raw_model,
                        delta.bucket_start_ms,
                        delta.updated_at_ms,
                    ])?;
                }
            }
            let (cost_micro_usd, saved_micro_usd) = if raw_model != canonical_model {
                let total_tokens = delta.input_tokens
                    + delta.output_tokens
                    + delta.cache_read_tokens
                    + delta.cache_write_tokens
                    + delta.reasoning_tokens;
                if total_tokens == 0 && delta.observable_step_count >= delta.request_count {
                    (0, 0)
                } else if let Some(rule) =
                    resolve_pricing(&pricing_catalog, &delta.provider_id, &canonical_model)
                {
                    let computed = crate::pricing::compute_event_cost(
                        rule,
                        delta.input_tokens,
                        delta.output_tokens,
                        delta.cache_read_tokens,
                        delta.cache_write_tokens,
                        delta.reasoning_tokens,
                    )?;
                    (
                        computed.estimated_cost_micro_usd,
                        computed.cache_saved_micro_usd,
                    )
                } else {
                    (delta.estimated_cost_micro_usd, delta.cache_saved_micro_usd)
                }
            } else {
                (delta.estimated_cost_micro_usd, delta.cache_saved_micro_usd)
            };

            if !is_full_rollup_baseline {
                seed_existing_stmt.execute(params![
                    remote_device_id,
                    delta.provider_id,
                    canonical_model,
                    delta.bucket_start_ms,
                ])?;
            }

            let changed = raw_upsert_stmt.execute(params![
                remote_device_id,
                delta.provider_id,
                raw_model,
                canonical_model,
                delta.bucket_start_ms,
                delta.request_count,
                delta.observable_step_count,
                delta.input_tokens,
                delta.output_tokens,
                delta.cache_read_tokens,
                delta.cache_write_tokens,
                delta.reasoning_tokens,
                cost_micro_usd,
                saved_micro_usd,
                delta.total_duration_ms,
                delta.tps_sample_count,
                delta.tps_sum,
                delta.max_output_tps,
                delta.updated_at_ms,
            ])?;
            if changed > 0 {
                canonical_sync_stmt.execute(params![
                    remote_device_id,
                    delta.provider_id,
                    canonical_model,
                    delta.bucket_start_ms,
                ])?;
                let (sum_requests, sum_usage_total, max_updated_at): (i64, i64, i64) =
                    readback_stmt.query_row(
                        params![
                            remote_device_id,
                            delta.provider_id,
                            canonical_model,
                            delta.bucket_start_ms
                        ],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?;
                if sum_requests > 0 {
                    activity_stmt.execute(params![
                        remote_device_id,
                        delta.provider_id,
                        canonical_model,
                        delta.bucket_start_ms,
                        sum_usage_total,
                        max_updated_at.max(delta.updated_at_ms),
                    ])?;
                }
                applied_canonical_buckets.insert((
                    delta.provider_id.clone(),
                    canonical_model,
                    delta.bucket_start_ms,
                ));
                affected_days.insert((
                    remote_device_id.to_string(),
                    delta.bucket_start_ms.div_euclid(DAY_MS) * DAY_MS,
                ));
            }
        }
        hourly_applied += applied_canonical_buckets.len();
    }

    if !defer_partial_plaintext
        && !envelope.replace_all_rollups
        && !envelope.deleted_hourly_buckets.is_empty()
    {
        let mut is_frozen_v25_bucket_stmt = tx.prepare_cached(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM usage_hourly_rollups h
                WHERE h.device_id = ?1
                  AND h.provider_id = ?2
                  AND h.model_id = ?3
                  AND h.bucket_start_ms = ?4
            ) AND NOT EXISTS(
                SELECT 1 FROM remote_raw_hourly_rollups r
                WHERE r.device_id = ?1
                  AND r.provider_id = ?2
                  AND r.canonical_model_id = ?3
                  AND r.bucket_start_ms = ?4
            )
            "#,
        )?;
        let mut seed_existing_stmt = tx.prepare_cached(
            r#"
            INSERT OR IGNORE INTO remote_raw_hourly_rollups (
                device_id, provider_id, raw_model_id, canonical_model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            )
            SELECT device_id, provider_id, model_id, ?3, bucket_start_ms,
                   request_count, observable_step_count, input_tokens, output_tokens,
                   cache_read_tokens, cache_write_tokens, reasoning_tokens,
                   estimated_cost_micro_usd, cache_saved_micro_usd,
                   total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            FROM usage_hourly_rollups
            WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4
              AND NOT EXISTS (
                  SELECT 1 FROM remote_raw_hourly_rollups r
                  WHERE r.device_id = ?1 AND r.provider_id = ?2
                    AND r.canonical_model_id = ?3 AND r.bucket_start_ms = ?4
              )
            "#,
        )?;
        let mut del_raw_stmt = tx.prepare_cached(
            r#"
            DELETE FROM remote_raw_hourly_rollups
            WHERE device_id = ?1
              AND provider_id = ?2
              AND raw_model_id = ?3
              AND bucket_start_ms = ?4
              AND updated_at_ms <= ?5
            "#,
        )?;
        let mut resync_canonical_stmt = tx.prepare_cached(
            r#"
            INSERT INTO usage_hourly_rollups (
                device_id, provider_id, model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            )
            SELECT
                device_id, provider_id, canonical_model_id, bucket_start_ms,
                SUM(request_count), SUM(observable_step_count),
                SUM(input_tokens), SUM(output_tokens),
                SUM(cache_read_tokens), SUM(cache_write_tokens), SUM(reasoning_tokens),
                SUM(estimated_cost_micro_usd), SUM(cache_saved_micro_usd),
                SUM(total_duration_ms), SUM(tps_sample_count), SUM(tps_sum),
                MAX(max_output_tps), MAX(updated_at_ms)
            FROM remote_raw_hourly_rollups
            WHERE device_id = ?1 AND provider_id = ?2 AND canonical_model_id = ?3 AND bucket_start_ms = ?4
            GROUP BY device_id, provider_id, canonical_model_id, bucket_start_ms
            ON CONFLICT(device_id, provider_id, model_id, bucket_start_ms) DO UPDATE SET
                request_count = excluded.request_count,
                observable_step_count = excluded.observable_step_count,
                input_tokens = excluded.input_tokens,
                output_tokens = excluded.output_tokens,
                cache_read_tokens = excluded.cache_read_tokens,
                cache_write_tokens = excluded.cache_write_tokens,
                reasoning_tokens = excluded.reasoning_tokens,
                estimated_cost_micro_usd = excluded.estimated_cost_micro_usd,
                cache_saved_micro_usd = excluded.cache_saved_micro_usd,
                total_duration_ms = excluded.total_duration_ms,
                tps_sample_count = excluded.tps_sample_count,
                tps_sum = excluded.tps_sum,
                max_output_tps = excluded.max_output_tps,
                updated_at_ms = excluded.updated_at_ms
            "#,
        )?;
        let mut del_canonical_stmt = tx.prepare_cached(
            r#"
            DELETE FROM usage_hourly_rollups
            WHERE device_id = ?1
              AND provider_id = ?2
              AND model_id = ?3
              AND bucket_start_ms = ?4
            "#,
        )?;
        let mut del_activity_stmt = tx.prepare_cached(
            r#"
            DELETE FROM remote_activity
            WHERE device_id = ?1
              AND provider_id = ?2
              AND model_id = ?3
              AND bucket_start_ms = ?4
            "#,
        )?;
        let mut record_tomb_stmt = tx.prepare_cached(
            r#"
            INSERT INTO remote_raw_hourly_tombstones (
                device_id, provider_id, raw_model_id, bucket_start_ms, deleted_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(device_id, provider_id, raw_model_id, bucket_start_ms) DO UPDATE SET
                deleted_at_ms = MAX(remote_raw_hourly_tombstones.deleted_at_ms, excluded.deleted_at_ms)
            "#,
        )?;
        for del in &envelope.deleted_hourly_buckets {
            let raw_model = del.model_id.trim();
            let canonical_model = canonical_model_id(raw_model);
            record_tomb_stmt.execute(params![
                remote_device_id,
                del.provider_id,
                raw_model,
                del.bucket_start_ms,
                del.deleted_at_ms,
            ])?;
            if filter_frozen_v25_buckets
                && is_frozen_v25_bucket_stmt.query_row(
                    params![
                        remote_device_id,
                        del.provider_id,
                        canonical_model,
                        del.bucket_start_ms,
                    ],
                    |r| r.get::<_, bool>(0),
                )?
            {
                continue;
            }
            seed_existing_stmt.execute(params![
                remote_device_id,
                del.provider_id,
                canonical_model,
                del.bucket_start_ms,
            ])?;
            let removed = del_raw_stmt.execute(params![
                remote_device_id,
                del.provider_id,
                raw_model,
                del.bucket_start_ms,
                del.deleted_at_ms,
            ])?;
            if removed > 0 {
                let remaining_siblings: i64 = tx
                    .prepare_cached(
                        r#"
                        SELECT COUNT(*) FROM remote_raw_hourly_rollups
                        WHERE device_id = ?1 AND provider_id = ?2 AND canonical_model_id = ?3 AND bucket_start_ms = ?4
                        "#,
                    )?
                    .query_row(
                        params![
                            remote_device_id,
                            del.provider_id,
                            canonical_model,
                            del.bucket_start_ms
                        ],
                        |r| r.get(0),
                    )?;
                if remaining_siblings > 0 {
                    resync_canonical_stmt.execute(params![
                        remote_device_id,
                        del.provider_id,
                        canonical_model,
                        del.bucket_start_ms,
                    ])?;
                    tx.prepare_cached(
                        r#"
                        UPDATE remote_activity
                        SET usage_total = (
                            SELECT request_count + input_tokens + output_tokens
                                   + cache_read_tokens + cache_write_tokens + reasoning_tokens
                            FROM usage_hourly_rollups
                            WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4
                        )
                        WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4
                        "#,
                    )?
                    .execute(params![
                        remote_device_id,
                        del.provider_id,
                        canonical_model,
                        del.bucket_start_ms
                    ])?;
                } else {
                    del_canonical_stmt.execute(params![
                        remote_device_id,
                        del.provider_id,
                        canonical_model,
                        del.bucket_start_ms,
                    ])?;
                    del_activity_stmt.execute(params![
                        remote_device_id,
                        del.provider_id,
                        canonical_model,
                        del.bucket_start_ms,
                    ])?;
                }
                hourly_deleted += removed;
                affected_days.insert((
                    remote_device_id.to_string(),
                    del.bucket_start_ms.div_euclid(DAY_MS) * DAY_MS,
                ));
            }
        }
    }

    if !apply_snapshots {
        return Ok(RemoteSyncApplyResult {
            device_id: remote_device_id.to_string(),
            hourly_buckets_applied: hourly_applied,
            hourly_buckets_deleted: hourly_deleted,
            subscription_snapshots_applied: 0,
            payg_snapshots_applied: 0,
        });
    }

    struct PrevSubObservation {
        provider_id: String,
        account_key: Option<String>,
        used_percent_bits: u64,
        resets_at_ms: Option<i64>,
        last_reliable_reset_ms: Option<i64>,
        invalidated_reset_ms: Option<i64>,
        raw_observed_at_ms: Option<i64>,
        clamped_observed_at_ms: Option<i64>,
        changed_at_ms: Option<i64>,
    }
    let prev_subs: HashMap<(String, String), PrevSubObservation> = {
        let mut prev_sub_stmt = tx.prepare_cached(
            r#"
            SELECT plan_id, window_id, provider_id, account_key, used_percent, resets_at_ms,
                   last_reliable_reset_ms, invalidated_reset_ms,
                   COALESCE(raw_observed_at_ms, observed_at_ms), observed_at_ms, changed_at_ms
            FROM remote_subscription_snapshots
            WHERE device_id = ?1
            "#,
        )?;
        let mapped = prev_sub_stmt.query_map(params![remote_device_id], |r| {
            Ok((
                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                PrevSubObservation {
                    provider_id: r.get(2)?,
                    account_key: r.get(3)?,
                    used_percent_bits: r.get::<_, f64>(4)?.to_bits(),
                    resets_at_ms: r.get::<_, Option<i64>>(5)?.filter(|&ts| ts > 0),
                    last_reliable_reset_ms: r.get::<_, Option<i64>>(6)?.filter(|&ts| ts > 0),
                    invalidated_reset_ms: r.get::<_, Option<i64>>(7)?.filter(|&ts| ts > 0),
                    raw_observed_at_ms: r.get(8)?,
                    clamped_observed_at_ms: r.get(9)?,
                    changed_at_ms: r.get(10)?,
                },
            ))
        })?;
        mapped.collect::<rusqlite::Result<_>>()?
    };
    let prev_subs_ci: HashMap<(String, String), &PrevSubObservation> = prev_subs
        .iter()
        .map(|((plan_id, window_id), obs)| {
            (
                (plan_id.to_ascii_lowercase(), window_id.to_ascii_lowercase()),
                obs,
            )
        })
        .collect();

    struct PrevPaygObservation {
        provider_id: String,
        enabled: bool,
        account_key: Option<String>,
        cycle_reset_ms: Option<i64>,
        currency: Option<String>,
        total_balance_micro: Option<i64>,
        granted_balance_micro: Option<i64>,
        topped_up_balance_micro: Option<i64>,
        raw_fetched_at_ms: Option<i64>,
        clamped_fetched_at_ms: Option<i64>,
    }
    let prev_payg: HashMap<String, PrevPaygObservation> = {
        let mut prev_stmt = tx.prepare_cached(
            r#"
            SELECT account_id, provider_id, enabled, account_key, cycle_reset_ms, currency,
                   total_balance_micro, granted_balance_micro, topped_up_balance_micro,
                   COALESCE(raw_fetched_at_ms, fetched_at_ms), fetched_at_ms
            FROM remote_payg_snapshots
            WHERE device_id = ?1
            "#,
        )?;
        let mapped = prev_stmt.query_map(params![remote_device_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                PrevPaygObservation {
                    provider_id: r.get(1)?,
                    enabled: r.get::<_, i64>(2)? != 0,
                    account_key: r.get(3)?,
                    cycle_reset_ms: r.get(4)?,
                    currency: r.get(5)?,
                    total_balance_micro: r.get(6)?,
                    granted_balance_micro: r.get(7)?,
                    topped_up_balance_micro: r.get(8)?,
                    raw_fetched_at_ms: r.get(9)?,
                    clamped_fetched_at_ms: r.get(10)?,
                },
            ))
        })?;
        mapped.collect::<rusqlite::Result<_>>()?
    };

    let prev_payg_cycle_hints: HashMap<String, i64> = {
        let mut official_counts: HashMap<String, usize> = HashMap::new();
        for p in prev_payg.values() {
            let has_official = p.currency.as_deref().is_some_and(|c| {
                let t = c.trim();
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("QUOTA")
                    && (t.eq_ignore_ascii_case("CREDITS_UNLIMITED")
                        || p.total_balance_micro.is_some())
            });
            if p.enabled && has_official {
                *official_counts
                    .entry(p.provider_id.to_ascii_lowercase())
                    .or_default() += 1;
            }
        }
        let mut prev_plans_by_prov: HashMap<String, BTreeSet<String>> = HashMap::new();
        for ((plan_id, _), ps) in &prev_subs {
            prev_plans_by_prov
                .entry(ps.provider_id.to_ascii_lowercase())
                .or_default()
                .insert(plan_id.clone());
        }
        let mut hints = HashMap::new();
        for p in prev_payg.values() {
            let prov_lower = p.provider_id.to_ascii_lowercase();
            let has_official = p.currency.as_deref().is_some_and(|c| {
                let t = c.trim();
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("QUOTA")
                    && (t.eq_ignore_ascii_case("CREDITS_UNLIMITED")
                        || p.total_balance_micro.is_some())
            });
            if p.enabled
                && has_official
                && p.account_key.is_none()
                && crate::account_quota::is_matched_by_cycle(&p.provider_id)
                && official_counts.get(&prov_lower).copied() == Some(1)
                && prev_plans_by_prov.get(&prov_lower).map(BTreeSet::len) == Some(1)
            {
                if let Some(reset_ms) = p.cycle_reset_ms {
                    hints.insert(prov_lower, reset_ms);
                }
            }
        }
        hints
    };

    struct PreparedRemoteSub<'a> {
        snap: &'a crate::domain::SyncSubscriptionSnapshot,
        prev_opt: Option<&'a PrevSubObservation>,
        prov_lower: String,
        normalized_reset: Option<i64>,
        clamped_observed: Option<i64>,
        ref_ms: i64,
        effective_prev_reset: Option<i64>,
        is_zero_usage: bool,
        mid_cycle_drop_without_reset: bool,
        candidate_invalidated_reset: Option<i64>,
    }

    let mut active_to_zero_switched_plans: BTreeSet<(String, String)> = BTreeSet::new();
    let mut invalidated_resets_by_prov: HashMap<String, Vec<i64>> = HashMap::new();
    let mut long_window_has_nonzero_by_prov: HashMap<String, bool> = HashMap::new();
    let mut max_sub_ref_by_prov: HashMap<String, i64> = HashMap::new();
    let mut incoming_sub_keys: BTreeSet<(String, String)> = BTreeSet::new();
    let mut incoming_long_plans: BTreeSet<(String, String)> = BTreeSet::new();
    let mut proven_incoming_long_resets_by_prov: HashMap<String, Vec<i64>> = HashMap::new();
    for s in &envelope.subscription_snapshots {
        if s.account_key.is_none()
            && crate::account_quota::is_long_window(&s.window_id)
            && s.used_percent.is_finite()
            && s.used_percent > 0.0
        {
            if let Some(nr) = s.resets_at_ms.filter(|&ts| ts > 0) {
                proven_incoming_long_resets_by_prov
                    .entry(s.provider_id.to_ascii_lowercase())
                    .or_default()
                    .push(nr);
            }
        }
    }
    let is_proven_incoming_long_for_prov = |prov_lower: &str, cycle_ms: i64| -> bool {
        proven_incoming_long_resets_by_prov
            .get(prov_lower)
            .is_some_and(|resets| resets.iter().any(|&nr| (nr - cycle_ms).abs() <= 5_000))
    };
    let mut prepared_subs: Vec<PreparedRemoteSub<'_>> =
        Vec::with_capacity(envelope.subscription_snapshots.len());

    for snap in &envelope.subscription_snapshots {
        let normalized_reset = snap.resets_at_ms.filter(|&ts| ts > 0);
        let prev_opt = prev_subs.get(&(snap.plan_id.clone(), snap.window_id.clone()));
        let clamped_observed = snap.observed_at_ms.map(|raw_obs| {
            let capped = raw_obs.min(received_at_ms);
            match prev_opt {
                Some(prev)
                    if prev.provider_id.eq_ignore_ascii_case(&snap.provider_id)
                        && (prev.account_key == snap.account_key
                            || prev.account_key.is_none()
                            || snap.account_key.is_none())
                        && prev.used_percent_bits == snap.used_percent.to_bits()
                        && (prev.resets_at_ms == normalized_reset
                            || prev.resets_at_ms.is_none()
                            || normalized_reset.is_none())
                        && prev.raw_observed_at_ms == Some(raw_obs) =>
                {
                    prev.clamped_observed_at_ms.unwrap_or(capped)
                }
                _ => capped,
            }
        });
        let prov_lower = snap.provider_id.to_ascii_lowercase();
        let ref_ms = clamped_observed.unwrap_or(received_at_ms);
        incoming_sub_keys.insert((snap.plan_id.clone(), snap.window_id.to_ascii_lowercase()));
        max_sub_ref_by_prov
            .entry(prov_lower.clone())
            .and_modify(|m| *m = (*m).max(ref_ms))
            .or_insert(ref_ms);
        // Only carry forward reset evidence from a positive, finite prior reading (`> 0%`),
        // never from an unused `0%` moving `now + 7d` placeholder or an already-invalidated cycle.
        let effective_prev_reset = prev_opt.and_then(|prev| {
            let prev_used = f64::from_bits(prev.used_percent_bits);
            if prev.provider_id.eq_ignore_ascii_case(&snap.provider_id)
                && prev.account_key == snap.account_key
                && prev_used.is_finite()
                && prev_used > 0.0
            {
                prev.resets_at_ms
                    .or(prev.last_reliable_reset_ms)
                    .or_else(|| {
                        if !crate::subscription::is_pool_qualified_window_name(&snap.window_id) {
                            prev_payg_cycle_hints.get(&prov_lower).copied()
                        } else {
                            None
                        }
                    })
                    .filter(|&r| {
                        prev.invalidated_reset_ms
                            .is_none_or(|bad| (r - bad).abs() > 5_000)
                    })
            } else {
                None
            }
        });
        let is_zero_usage = !snap.used_percent.is_finite() || snap.used_percent <= 0.0;
        let is_long = crate::account_quota::is_long_window(&snap.window_id);
        if is_long {
            incoming_long_plans.insert((prov_lower.clone(), snap.plan_id.clone()));
            *long_window_has_nonzero_by_prov
                .entry(prov_lower.clone())
                .or_insert(false) |= !is_zero_usage;
        }
        let mut mid_cycle_zero_switch = false;
        let mut mid_cycle_drop_without_reset = false;
        let mut mid_cycle_long_switch = false;
        if snap.account_key.is_none()
            && crate::account_quota::is_matched_by_cycle(&snap.provider_id)
            && is_long
        {
            if let Some(prev) = prev_opt {
                let prev_used = f64::from_bits(prev.used_percent_bits);
                if prev.provider_id.eq_ignore_ascii_case(&snap.provider_id)
                    && prev.account_key.is_none()
                    && prev_used.is_finite()
                    && prev_used > 0.0
                {
                    mid_cycle_zero_switch = is_zero_usage
                        && effective_prev_reset.is_some_and(|pr| {
                            pr > ref_ms.saturating_add(5_000)
                                && normalized_reset.is_none_or(|nr| (pr - nr).abs() > 5_000)
                        });
                    mid_cycle_drop_without_reset = !is_zero_usage
                        && normalized_reset.is_none()
                        && snap.used_percent + 0.5 < prev_used
                        && effective_prev_reset.is_some_and(|pr| pr > ref_ms.saturating_add(5_000));
                    mid_cycle_long_switch = !is_zero_usage
                        && normalized_reset.is_some_and(|nr| {
                            effective_prev_reset.is_some_and(|pr| {
                                pr > ref_ms.saturating_add(5_000)
                                    && (pr - nr).abs() > 5_000
                                    && nr < pr.saturating_add(7 * DAY_MS - 60_000)
                            })
                        });
                    if mid_cycle_zero_switch || mid_cycle_drop_without_reset || mid_cycle_long_switch
                    {
                        active_to_zero_switched_plans
                            .insert((prov_lower.clone(), snap.plan_id.clone()));
                    }
                }
            }
        }
        let candidate_invalidated_reset =
            if mid_cycle_zero_switch || mid_cycle_drop_without_reset || mid_cycle_long_switch {
                effective_prev_reset
            } else {
                prev_opt.and_then(|p| p.invalidated_reset_ms)
            }
            .filter(|&bad| !is_proven_incoming_long_for_prov(&prov_lower, bad));
        if let Some(bad_r) = candidate_invalidated_reset {
            let entry = invalidated_resets_by_prov
                .entry(prov_lower.clone())
                .or_default();
            if !entry.iter().any(|&e| (e - bad_r).abs() <= 5_000) {
                entry.push(bad_r);
            }
        }
        prepared_subs.push(PreparedRemoteSub {
            snap,
            prev_opt,
            prov_lower,
            normalized_reset,
            clamped_observed,
            ref_ms,
            effective_prev_reset,
            is_zero_usage,
            mid_cycle_drop_without_reset,
            candidate_invalidated_reset,
        });
    }

    // Also revoke a still-running inferred link if a previously active long window vanished from
    // the plan before its natural expiry (e.g. `0%` + `resets_in_seconds: 0` filtered out while
    // `5h` survived) without positive cycle proof on PAYG. Distinguish a pre-expiry switch from a
    // post-expiry re-export of unchanged `5h` / balance data after `7d` naturally dropped out.
    let envelope_now_ms = if envelope.generated_at_ms > 0 {
        envelope.generated_at_ms.min(received_at_ms)
    } else {
        received_at_ms
    };
    for ((prev_plan_id, prev_win_id), prev) in &prev_subs {
        let prov_lower = prev.provider_id.to_ascii_lowercase();
        if prev.account_key.is_none()
            && crate::account_quota::is_matched_by_cycle(&prev.provider_id)
            && crate::account_quota::is_long_window(prev_win_id)
            && !incoming_sub_keys.contains(&(prev_plan_id.clone(), prev_win_id.to_ascii_lowercase()))
            && !incoming_long_plans.contains(&(prov_lower.clone(), prev_plan_id.clone()))
        {
            let prev_used = f64::from_bits(prev.used_percent_bits);
            if prev_used.is_finite() && prev_used > 0.0 {
                let eff_prev = prev
                    .resets_at_ms
                    .or(prev.last_reliable_reset_ms)
                    .or_else(|| {
                        if !crate::subscription::is_pool_qualified_window_name(prev_win_id) {
                            prev_payg_cycle_hints.get(&prov_lower).copied()
                        } else {
                            None
                        }
                    })
                    .filter(|&r| {
                        prev.invalidated_reset_ms
                            .is_none_or(|bad| (r - bad).abs() > 5_000)
                    });
                let proven_by_incoming_payg = eff_prev.is_some_and(|pr| {
                    envelope.payg_snapshots.iter().any(|p| {
                        p.enabled
                            && p.account_key.is_none()
                            && p.provider_id.eq_ignore_ascii_case(&prev.provider_id)
                            && p.cycle_reset_ms.is_some_and(|c| (c - pr).abs() <= 5_000)
                    })
                });
                if let Some(pr) = eff_prev {
                    let prev_long_obs_ms = prev.clamped_observed_at_ms.unwrap_or(0);
                    let changed_sub_before_expiry = prepared_subs.iter().any(|ps| {
                        ps.prov_lower == prov_lower
                            && ps.ref_ms > prev_long_obs_ms
                            && pr > ps.ref_ms.saturating_add(5_000)
                            && ps.prev_opt.is_none_or(|old_s| {
                                old_s.used_percent_bits != ps.snap.used_percent.to_bits()
                                    || old_s.resets_at_ms != ps.normalized_reset
                                    || old_s.raw_observed_at_ms != ps.snap.observed_at_ms
                            })
                    });
                    let changed_payg_before_expiry = envelope.payg_snapshots.iter().any(|p| {
                        if !p.enabled || !p.provider_id.eq_ignore_ascii_case(&prev.provider_id) {
                            return false;
                        }
                        let Some(raw_f) = p.fetched_at_ms else {
                            return false;
                        };
                        let clamped_f = raw_f.min(received_at_ms);
                        clamped_f > prev_long_obs_ms
                            && pr > clamped_f.saturating_add(5_000)
                            && prev_payg.get(&p.account_id).is_none_or(|old_p| {
                                old_p.total_balance_micro != p.total_balance_micro
                                    || old_p.currency != p.currency
                                    || old_p.raw_fetched_at_ms != p.fetched_at_ms
                            })
                    });
                    let switched_before_expiry = pr > envelope_now_ms.saturating_add(5_000)
                        || changed_sub_before_expiry
                        || changed_payg_before_expiry;
                    if switched_before_expiry && !proven_by_incoming_payg {
                        active_to_zero_switched_plans
                            .insert((prov_lower.clone(), prev_plan_id.clone()));
                        let entry = invalidated_resets_by_prov
                            .entry(prov_lower.clone())
                            .or_default();
                        if !entry.iter().any(|&e| (e - pr).abs() <= 5_000) {
                            entry.push(pr);
                        }
                    }
                }
            }
        }
    }

    fn is_invalidated_for_prov(
        invalidated: &HashMap<String, Vec<i64>>,
        prov_lower: &str,
        cycle_ms: i64,
    ) -> bool {
        invalidated
            .get(prov_lower)
            .is_some_and(|bads| bads.iter().any(|&b| (b - cycle_ms).abs() <= 5_000))
    }

    let incoming_payg_cycle_hints: HashMap<String, i64> = {
        let mut official_counts: HashMap<String, usize> = HashMap::new();
        for p in &envelope.payg_snapshots {
            let has_official = p.currency.as_deref().is_some_and(|c| {
                let t = c.trim();
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("QUOTA")
                    && (t.eq_ignore_ascii_case("CREDITS_UNLIMITED")
                        || p.total_balance_micro.is_some())
            });
            if p.enabled && has_official {
                *official_counts
                    .entry(p.provider_id.to_ascii_lowercase())
                    .or_default() += 1;
            }
        }
        let mut incoming_plans_by_prov: HashMap<String, BTreeSet<String>> = HashMap::new();
        for s in &envelope.subscription_snapshots {
            incoming_plans_by_prov
                .entry(s.provider_id.to_ascii_lowercase())
                .or_default()
                .insert(s.plan_id.clone());
        }
        let mut hints = HashMap::new();
        for p in &envelope.payg_snapshots {
            let prov_lower = p.provider_id.to_ascii_lowercase();
            let has_official = p.currency.as_deref().is_some_and(|c| {
                let t = c.trim();
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("QUOTA")
                    && (t.eq_ignore_ascii_case("CREDITS_UNLIMITED")
                        || p.total_balance_micro.is_some())
            });
            if p.enabled
                && has_official
                && p.account_key.is_none()
                && crate::account_quota::is_matched_by_cycle(&p.provider_id)
                && official_counts.get(&prov_lower).copied() == Some(1)
                && incoming_plans_by_prov.get(&prov_lower).map(BTreeSet::len) == Some(1)
                && long_window_has_nonzero_by_prov.get(&prov_lower) != Some(&false)
            {
                if let Some(reset_ms) = p
                    .cycle_reset_ms
                    .filter(|&c| {
                        !is_invalidated_for_prov(&invalidated_resets_by_prov, &prov_lower, c)
                    })
                {
                    hints.insert(prov_lower, reset_ms);
                }
            }
        }
        hints
    };

    tx.execute(
        "DELETE FROM remote_subscription_snapshots WHERE device_id = ?1",
        params![remote_device_id],
    )?;
    let mut sub_stmt = tx.prepare_cached(
        r#"
        INSERT INTO remote_subscription_snapshots (
            device_id, device_display_name, plan_id, window_id, provider_id,
            plan_name, window_label, used_percent, resets_at_ms, source,
            monthly_fee_micro_usd, updated_at_ms, account_key, observed_at_ms, changed_at_ms,
            raw_observed_at_ms, last_reliable_reset_ms, invalidated_reset_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
        "#,
    )?;
    // Pre-compute PAYG-hint-driven mid-cycle switches across all long windows before evaluating
    // any row's `changed_at_ms` baseline or `invalidated_reset_ms`, so window order (`[5h, 7d]`
    // from Worker `ORDER BY window_id ASC` vs `[7d, 5h]`) never alters `changed_at_ms` or
    // invalidation propagation onto sibling short windows.
    for p in &prepared_subs {
        let is_long = crate::account_quota::is_long_window(&p.snap.window_id);
        if is_long
            && !p.is_zero_usage
            && p.normalized_reset.is_none()
            && !crate::subscription::is_pool_qualified_window_name(&p.snap.window_id)
            && p.snap.account_key.is_none()
            && crate::account_quota::is_matched_by_cycle(&p.snap.provider_id)
        {
            if let (Some(pr), Some(&hint)) = (
                p.effective_prev_reset,
                incoming_payg_cycle_hints.get(&p.prov_lower),
            ) {
                if pr > p.ref_ms.saturating_add(5_000)
                    && (pr - hint).abs() > 5_000
                    && hint < pr.saturating_add(7 * DAY_MS - 60_000)
                {
                    active_to_zero_switched_plans
                        .insert((p.prov_lower.clone(), p.snap.plan_id.clone()));
                    let entry = invalidated_resets_by_prov
                        .entry(p.prov_lower.clone())
                        .or_default();
                    if !entry.iter().any(|&e| (e - pr).abs() <= 5_000) {
                        entry.push(pr);
                    }
                }
            }
        }
    }
    let switched_plans_ci: BTreeSet<(String, String)> = active_to_zero_switched_plans
        .iter()
        .map(|(prov, plan)| (prov.clone(), plan.to_ascii_lowercase()))
        .collect();

    for p in &prepared_subs {
        let is_long = crate::account_quota::is_long_window(&p.snap.window_id);
        let next_reliable_reset = if !is_long || p.is_zero_usage {
            None
        } else if let Some(nr) = p.normalized_reset {
            Some(nr)
        } else if !crate::subscription::is_pool_qualified_window_name(&p.snap.window_id)
            && incoming_payg_cycle_hints.contains_key(&p.prov_lower)
        {
            incoming_payg_cycle_hints.get(&p.prov_lower).copied()
        } else if !p.mid_cycle_drop_without_reset {
            if let Some(prev) = p.prev_opt {
                let prev_used = f64::from_bits(prev.used_percent_bits);
                if prev.provider_id.eq_ignore_ascii_case(&p.snap.provider_id)
                    && prev.account_key == p.snap.account_key
                    && prev_used.is_finite()
                    && prev_used > 0.0
                    && p.snap.used_percent + 0.5 >= prev_used
                {
                    p.effective_prev_reset.filter(|&pr| pr > p.ref_ms)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        let plan_switched =
            switched_plans_ci.contains(&(p.prov_lower.clone(), p.snap.plan_id.to_ascii_lowercase()));
        let base_invalidated = p.candidate_invalidated_reset.or_else(|| {
            if plan_switched {
                invalidated_resets_by_prov
                    .get(&p.prov_lower)
                    .and_then(|v| v.first().copied())
            } else {
                None
            }
        });
        // Persist revoked long-cycle identity independently of any short window (`5h`) reset;
        // clear it across all rows of the plan once a long window positively proves that cycle again.
        let final_invalidated_reset = base_invalidated.filter(|&bad| {
            !is_proven_incoming_long_for_prov(&p.prov_lower, bad)
                && !(is_long && next_reliable_reset.is_some_and(|nr| (nr - bad).abs() <= 5_000))
        });
        let incoming_changed = p.snap.changed_at_ms.map(|ts| ts.min(received_at_ms));
        let same_baseline = prev_subs_ci
            .get(&(
                p.snap.plan_id.to_ascii_lowercase(),
                p.snap.window_id.to_ascii_lowercase(),
            ))
            .copied()
            .filter(|prev| {
                prev.provider_id.eq_ignore_ascii_case(&p.snap.provider_id)
                    && prev.account_key == p.snap.account_key
                    && !plan_switched
            });
        let effective_changed = match same_baseline {
            Some(prev) => {
                let prev_used = f64::from_bits(prev.used_percent_bits);
                let used_moved = (p.snap.used_percent - prev_used).abs() > 1e-6;
                let reset_moved = match (prev.resets_at_ms, p.normalized_reset) {
                    (Some(a), Some(b)) => (a - b).abs() > 60_000,
                    (None, None) => false,
                    _ => true,
                };
                if used_moved || reset_moved {
                    incoming_changed.or_else(|| {
                        Some(
                            p.clamped_observed
                                .unwrap_or_else(|| envelope.generated_at_ms.min(received_at_ms))
                                .min(received_at_ms),
                        )
                    })
                } else {
                    let observation_ceiling = p
                        .snap
                        .observed_at_ms
                        .unwrap_or(envelope.generated_at_ms);
                    match p.snap.changed_at_ms {
                        Some(raw_changed)
                            if raw_changed <= received_at_ms
                                && raw_changed <= observation_ceiling =>
                        {
                            [prev.changed_at_ms, Some(raw_changed)]
                                .into_iter()
                                .flatten()
                                .max()
                        }
                        Some(_) => prev.changed_at_ms.or(incoming_changed),
                        None => prev.changed_at_ms,
                    }
                }
            }
            None => incoming_changed,
        };
        sub_stmt.execute(params![
            remote_device_id,
            display_name,
            p.snap.plan_id,
            p.snap.window_id,
            p.snap.provider_id,
            p.snap.plan_name,
            p.snap.window_label,
            p.snap.used_percent,
            p.normalized_reset,
            p.snap.source,
            p.snap.monthly_fee_micro_usd,
            envelope.generated_at_ms.max(received_at_ms),
            p.snap.account_key,
            p.clamped_observed,
            effective_changed,
            p.snap.observed_at_ms,
            next_reliable_reset,
            final_invalidated_reset,
        ])?;
    }
    for (prov_lower, plan_id) in active_to_zero_switched_plans {
        tx.execute(
            r#"
            DELETE FROM inferred_account_links
            WHERE provider_id = ?1
              AND ((device_a = ?2 AND plan_a = ?3) OR (device_b = ?2 AND plan_b = ?3))
            "#,
            params![prov_lower, remote_device_id, plan_id],
        )?;
    }

    tx.execute(
        "DELETE FROM remote_payg_snapshots WHERE device_id = ?1",
        params![remote_device_id],
    )?;
    let mut payg_stmt = tx.prepare_cached(
        r#"
        INSERT INTO remote_payg_snapshots (
            device_id, device_display_name, account_id, provider_id, account_name,
            enabled, currency, total_balance_micro, granted_balance_micro,
            topped_up_balance_micro, remaining_manual_balance_micro_usd,
            monthly_budget_micro_usd, today_cost_micro_usd, month_cost_micro_usd,
            fetched_at_ms, updated_at_ms, account_key, device_scoped_spend,
            raw_fetched_at_ms, cycle_reset_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
        "#,
    )?;
    for payg in &envelope.payg_snapshots {
        let prov_lower = payg.provider_id.to_ascii_lowercase();
        let max_sub_ref_ms = max_sub_ref_by_prov
            .get(&prov_lower)
            .copied()
            .unwrap_or(received_at_ms);
        let effective_payg_cycle = payg.cycle_reset_ms.filter(|&c| {
            !is_invalidated_for_prov(&invalidated_resets_by_prov, &prov_lower, c)
                && !(long_window_has_nonzero_by_prov.get(&prov_lower) == Some(&false)
                    && c > max_sub_ref_ms.saturating_add(5_000))
        });
        // Clamp future-dated readings to `received_at_ms`, and preserve that first effective arrival
        // time whenever the exact same raw observation timestamp + provider + currency + balance amounts
        // are re-uploaded — independently of transient `account_key` / `cycle_reset_ms` loss or restoration
        // across older plaintext Workers and live relays, or consecutive weekly rollover lineage advances.
        // A genuine newer raw observation (`raw_ts != prev.raw_fetched_at_ms`) advances normally.
        let clamped_fetched = payg.fetched_at_ms.map(|raw_ts| {
            let capped = raw_ts.min(received_at_ms);
            match prev_payg.get(&payg.account_id) {
                Some(prev)
                    if prev.provider_id.eq_ignore_ascii_case(&payg.provider_id)
                        && (prev.account_key == payg.account_key
                            || prev.account_key.is_none()
                            || payg.account_key.is_none())
                        && (prev.cycle_reset_ms == effective_payg_cycle
                            || prev.cycle_reset_ms.is_none()
                            || effective_payg_cycle.is_none()
                            || matches!(
                                (prev.cycle_reset_ms, effective_payg_cycle),
                                (Some(pr), Some(nr))
                                    if (pr - nr).abs() <= 5_000
                                        || nr >= pr.saturating_add(7 * DAY_MS - 60_000)
                            ))
                        && prev.currency == payg.currency
                        && prev.total_balance_micro == payg.total_balance_micro
                        && prev.granted_balance_micro == payg.granted_balance_micro
                        && prev.topped_up_balance_micro == payg.topped_up_balance_micro
                        && prev.raw_fetched_at_ms == Some(raw_ts) =>
                {
                    prev.clamped_fetched_at_ms.unwrap_or(capped)
                }
                _ => capped,
            }
        });
        payg_stmt.execute(params![
            remote_device_id,
            display_name,
            payg.account_id,
            payg.provider_id,
            payg.account_name,
            i64::from(payg.enabled),
            payg.currency,
            payg.total_balance_micro,
            payg.granted_balance_micro,
            payg.topped_up_balance_micro,
            payg.remaining_manual_balance_micro_usd,
            payg.monthly_budget_micro_usd,
            payg.today_cost_micro_usd,
            payg.month_cost_micro_usd,
            clamped_fetched,
            // Its "today" and "this month" end when the sender counted them, however late they arrive.
            payg.updated_at_ms.max(envelope.generated_at_ms).min(received_at_ms),
            payg.account_key,
            i64::from(payg.device_scoped_spend),
            payg.fetched_at_ms,
            effective_payg_cycle,
        ])?;
    }
    if refresh_links {
        refresh_inferred_account_links(tx, received_at_ms)?;
        crate::account_quota::mark_vanished_codex_windows(tx, received_at_ms)?;
    }

    Ok(RemoteSyncApplyResult {
        device_id: remote_device_id.to_string(),
        hourly_buckets_applied: hourly_applied,
        hourly_buckets_deleted: hourly_deleted,
        subscription_snapshots_applied: envelope.subscription_snapshots.len(),
        payg_snapshots_applied: envelope.payg_snapshots.len(),
    })
}

pub(crate) fn rebuild_remote_daily_rollups_tx(
    tx: &rusqlite::Transaction<'_>,
    affected_days: &BTreeSet<(String, i64)>,
) -> CoreResult<()> {
    if affected_days.is_empty() {
        return Ok(());
    }
    let mut del_stmt = tx.prepare_cached(
        "DELETE FROM usage_daily_rollups WHERE device_id = ?1 AND bucket_start_ms = ?2",
    )?;
    let mut ins_stmt = tx.prepare_cached(
        r#"
        INSERT INTO usage_daily_rollups (
            device_id, provider_id, model_id, bucket_start_ms,
            request_count, observable_step_count, input_tokens, output_tokens,
            cache_read_tokens, cache_write_tokens, reasoning_tokens,
            estimated_cost_micro_usd, cache_saved_micro_usd,
            total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
        )
        SELECT
            device_id,
            provider_id,
            model_id,
            ?2 AS bucket_start_ms,
            SUM(request_count),
            SUM(observable_step_count),
            SUM(input_tokens),
            SUM(output_tokens),
            SUM(cache_read_tokens),
            SUM(cache_write_tokens),
            SUM(reasoning_tokens),
            SUM(estimated_cost_micro_usd),
            SUM(cache_saved_micro_usd),
            SUM(total_duration_ms),
            SUM(tps_sample_count),
            SUM(tps_sum),
            MAX(max_output_tps),
            MAX(updated_at_ms)
        FROM usage_hourly_rollups
        WHERE device_id = ?1 AND bucket_start_ms >= ?2 AND bucket_start_ms <= ?3
        GROUP BY device_id, provider_id, model_id
        "#,
    )?;
    for (remote_device_id, day_start_ms) in affected_days {
        let day_end_ms = day_start_ms.saturating_add(DAY_MS - 1);
        del_stmt.execute(params![remote_device_id, day_start_ms])?;
        ins_stmt.execute(params![remote_device_id, day_start_ms, day_end_ms])?;
    }
    Ok(())
}
