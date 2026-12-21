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
    envelope: SyncEnvelopeV1,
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

        return envelope
            .hourly_deltas
            .chunks(max_buckets)
            .enumerate()
            .map(|(idx, chunk)| SyncEnvelopeV1 {
                schema_version: envelope.schema_version,
                device_id: envelope.device_id.clone(),
                device_display_name: envelope.device_display_name.clone(),
                generated_at_ms: envelope.generated_at_ms,
                since_watermark_ms: envelope.since_watermark_ms,
                hourly_deltas: chunk.to_vec(),
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: idx == 0,
                subscription_snapshots: envelope.subscription_snapshots.clone(),
                payg_snapshots: envelope.payg_snapshots.clone(),
            })
            .collect();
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

    let mut batches = Vec::new();
    let mut d_idx = 0usize;
    let mut t_idx = 0usize;
    let deltas = &envelope.hourly_deltas;
    let deleted = &envelope.deleted_hourly_buckets;

    while d_idx < deltas.len() || t_idx < deleted.len() {
        let mut remaining = max_buckets;
        let d_take = (deltas.len() - d_idx).min(remaining);
        let batch_deltas = deltas[d_idx..d_idx + d_take].to_vec();
        d_idx += d_take;
        remaining -= d_take;

        let t_take = (deleted.len() - t_idx).min(remaining);
        let batch_deleted = deleted[t_idx..t_idx + t_take].to_vec();
        t_idx += t_take;

        batches.push(SyncEnvelopeV1 {
            schema_version: envelope.schema_version,
            device_id: envelope.device_id.clone(),
            device_display_name: envelope.device_display_name.clone(),
            generated_at_ms: envelope.generated_at_ms,
            since_watermark_ms: envelope.since_watermark_ms,
            hourly_deltas: batch_deltas,
            deleted_hourly_buckets: batch_deleted,
            replace_all_rollups: false,
            subscription_snapshots: envelope.subscription_snapshots.clone(),
            payg_snapshots: envelope.payg_snapshots.clone(),
        });
    }

    batches
}

impl Storage {
    pub fn get_sync_config_state(&self) -> CoreResult<SyncConfigState> {
        self.with_conn(|conn| {
            conn.query_row(
                r#"
                SELECT enabled, worker_url, e2ee_enabled, e2ee_kdf_salt_hex,
                       last_push_watermark_ms, last_pull_watermark_ms,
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
                        last_sync_at_ms: row.get(6)?,
                        last_sync_error: row.get(7)?,
                        full_rollup_push_state: row.get(8)?,
                        full_rollup_push_epoch: row.get(9)?,
                        updated_at_ms: row.get(10)?,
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
        self.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE sync_state
                SET last_pull_watermark_ms = MAX(last_pull_watermark_ms, ?1),
                    last_sync_at_ms = ?2,
                    last_sync_error = NULL,
                    updated_at_ms = ?2
                WHERE id = 1
                "#,
                params![pull_watermark_ms, synced_at_ms],
            )?;
            Ok(())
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
        live.devices.entry(device_id).or_default().live = Some((envelope, Instant::now()));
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
        clear_key_cache(&mut live.keys);
        Ok(())
    }

    pub fn list_remote_subscription_snapshots(
        &self,
    ) -> CoreResult<Vec<RemoteSubscriptionSnapshot>> {
        self.with_conn(load_remote_subscription_snapshots)
    }

    /// Quotas of the accounts other devices use, one row per window and account, busiest first. If this
    /// device uses such an account as well, its reading takes part.
    pub fn list_merged_remote_subscriptions(
        &self,
        now_ms: i64,
    ) -> CoreResult<Vec<MergedSubscriptionSnapshot>> {
        self.with_conn(|conn| Ok(merged_rows(load_synced_account_groups(conn, now_ms)?)))
    }

    /// Like [`Self::list_merged_remote_subscriptions`], without accounts this device also uses:
    /// those are already covered by its own plans.
    pub fn list_other_account_subscriptions(
        &self,
        now_ms: i64,
    ) -> CoreResult<Vec<MergedSubscriptionSnapshot>> {
        self.with_conn(|conn| {
            let local_id = query_local_device(conn)?.device_id;
            let mut groups = load_all_account_groups(conn, now_ms)?;
            groups.retain(|g| !g.includes_device(&local_id));
            Ok(merged_rows(groups))
        })
    }

    pub fn list_remote_payg_snapshots(&self) -> CoreResult<Vec<RemotePaygSnapshot>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                r#"
                SELECT device_id, device_display_name, account_id, provider_id, account_name,
                       enabled, currency, total_balance_micro, granted_balance_micro,
                       topped_up_balance_micro, remaining_manual_balance_micro_usd,
                       monthly_budget_micro_usd, today_cost_micro_usd, month_cost_micro_usd,
                       fetched_at_ms, updated_at_ms
                FROM remote_payg_snapshots
                ORDER BY device_display_name ASC, provider_id ASC, account_name ASC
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
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Build a Phase 2 ready `SyncEnvelopeV1` containing only desensitized hourly deltas,
    /// subscription window percentages/fees, and PAYG balance snapshots updated since `since_watermark_ms`.
    pub fn build_sync_envelope_v1(
        &self,
        since_watermark_ms: i64,
        now_ms: i64,
    ) -> CoreResult<SyncEnvelopeV1> {
        let payg_statuses = self.query_payg_accounts(now_ms, BEIJING_OFFSET_MINUTES)?;
        let payg_snapshots: Vec<SyncPaygSnapshot> = payg_statuses
            .into_iter()
            .map(|st| SyncPaygSnapshot {
                account_id: st.account.account_id,
                provider_id: st.account.provider_id,
                account_name: st.account.account_name,
                enabled: st.account.enabled,
                currency: st.official_balance.as_ref().map(|b| b.currency.clone()),
                total_balance_micro: st.official_balance.as_ref().and_then(|b| b.total_balance_micro),
                granted_balance_micro: st.official_balance.as_ref().and_then(|b| b.granted_balance_micro),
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
            })
            .collect();

        self.with_conn(|conn| {
            let device = query_local_device(conn)?;
            let prefs = load_preferences(conn)?;

            let mut stmt = conn.prepare(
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

            let mut tomb_stmt = conn.prepare(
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

            let plans = load_subscription_plans(conn)?;
            let observed = load_observed_rate_limits(conn)?;
            let observed_change_times = load_observed_rate_limit_change_times(conn)?;
            let samples_by_provider = load_window_samples_map(conn, now_ms)?;

            let mut configured_providers: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut subscription_snapshots = Vec::new();
            for plan in plans.iter().filter(|p| p.enabled && p.is_user_configured) {
                configured_providers.insert(plan.provider_id.to_ascii_lowercase());
                let samples = samples_by_provider
                    .get(&plan.provider_id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let eval = evaluate_subscription_plan(plan, samples, &observed, now_ms);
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

            Ok(SyncEnvelopeV1 {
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
            })
        })
    }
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

/// The latest live numbers per device. A pull may bring back an older stored copy, after which they
/// have to be applied again.
#[derive(Default)]
pub(crate) struct LiveNumbers {
    devices: HashMap<String, LiveDevice>,
    /// Derived decryption keys. Deriving one for every message would keep a phone busy.
    pub(crate) keys: HashMap<String, [u8; 32]>,
}

#[derive(Default)]
struct LiveDevice {
    live: Option<(SyncEnvelopeV1, Instant)>,
    stored_at_ms: Option<(i64, Instant)>,
}

impl LiveNumbers {
    fn is_newest(&self, envelope: &SyncEnvelopeV1) -> bool {
        let Some(device) = self.devices.get(envelope.device_id.trim()) else {
            return true;
        };
        let live = device.live.as_ref().map(|(env, at)| (env.generated_at_ms, *at));
        [live, device.stored_at_ms]
            .into_iter()
            .flatten()
            .all(|(generated_at_ms, at)| {
                generated_at_ms <= envelope.generated_at_ms || at.elapsed() > LIVE_PRECEDENCE
            })
    }

    /// Merge a pulled envelope, followed by the device's live numbers if those are newer.
    pub(crate) fn merge_stored_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        local_device_id: &str,
        envelope: &SyncEnvelopeV1,
        received_at_ms: i64,
        affected_days: &mut BTreeSet<(String, i64)>,
    ) -> CoreResult<RemoteSyncApplyResult> {
        let mut outcome =
            merge_remote_envelope_tx(tx, local_device_id, envelope, received_at_ms, affected_days)?;
        let live = self
            .devices
            .get(envelope.device_id.trim())
            .and_then(|device| device.live.as_ref());
        if let Some((live, at)) = live {
            if live.generated_at_ms > envelope.generated_at_ms && at.elapsed() <= LIVE_PRECEDENCE {
                let newer = merge_remote_envelope_tx(
                    tx,
                    local_device_id,
                    live,
                    received_at_ms,
                    affected_days,
                )?;
                outcome.hourly_buckets_applied += newer.hourly_buckets_applied;
                outcome.hourly_buckets_deleted += newer.hourly_buckets_deleted;
            }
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

pub(crate) fn merge_remote_envelope_tx(
    tx: &rusqlite::Transaction<'_>,
    local_device_id: &str,
    envelope: &SyncEnvelopeV1,
    received_at_ms: i64,
    affected_days: &mut BTreeSet<(String, i64)>,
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
    if envelope.replace_all_rollups {
        let removed = tx.execute(
            "DELETE FROM usage_hourly_rollups WHERE device_id = ?1",
            params![remote_device_id],
        )?;
        tx.execute(
            "DELETE FROM usage_daily_rollups WHERE device_id = ?1",
            params![remote_device_id],
        )?;
        hourly_deleted += removed;
    }
    {
        let mut hourly_stmt = tx.prepare_cached(
            r#"
            INSERT INTO usage_hourly_rollups (
                device_id, provider_id, model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            ) VALUES (
                ?1, ?2, ?3, ?4,
                ?5, ?6, ?7, ?8,
                ?9, ?10, ?11,
                ?12, ?13,
                ?14, ?15, ?16, ?17, ?18
            )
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
            WHERE excluded.updated_at_ms > usage_hourly_rollups.updated_at_ms
               OR (excluded.updated_at_ms = usage_hourly_rollups.updated_at_ms
                   AND (excluded.request_count != usage_hourly_rollups.request_count
                        OR excluded.input_tokens != usage_hourly_rollups.input_tokens
                        OR excluded.output_tokens != usage_hourly_rollups.output_tokens
                        OR excluded.estimated_cost_micro_usd != usage_hourly_rollups.estimated_cost_micro_usd))
            "#,
        )?;

        let mut canonical_deltas: BTreeMap<(String, String, i64), SyncHourlyDelta> = BTreeMap::new();
        for delta in &envelope.hourly_deltas {
            let canonical_model = canonical_model_id(&delta.model_id);
            let key = (
                delta.provider_id.clone(),
                canonical_model.clone(),
                delta.bucket_start_ms,
            );
            canonical_deltas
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
                    cloned.model_id = canonical_model;
                    cloned
                });
        }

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

        for delta in canonical_deltas.values() {
            if delta.request_count > 0 {
                activity_stmt.execute(params![
                    remote_device_id,
                    delta.provider_id,
                    delta.model_id,
                    delta.bucket_start_ms,
                    delta.request_count
                        + delta.input_tokens
                        + delta.output_tokens
                        + delta.cache_read_tokens
                        + delta.cache_write_tokens
                        + delta.reasoning_tokens,
                    delta.updated_at_ms,
                ])?;
            }
            let changed = hourly_stmt.execute(params![
                remote_device_id,
                delta.provider_id,
                delta.model_id,
                delta.bucket_start_ms,
                delta.request_count,
                delta.observable_step_count,
                delta.input_tokens,
                delta.output_tokens,
                delta.cache_read_tokens,
                delta.cache_write_tokens,
                delta.reasoning_tokens,
                delta.estimated_cost_micro_usd,
                delta.cache_saved_micro_usd,
                delta.total_duration_ms,
                delta.tps_sample_count,
                delta.tps_sum,
                delta.max_output_tps,
                delta.updated_at_ms,
            ])?;
            if changed > 0 {
                hourly_applied += 1;
                affected_days.insert((
                    remote_device_id.to_string(),
                    delta.bucket_start_ms.div_euclid(DAY_MS) * DAY_MS,
                ));
            }
        }
    }

    if !envelope.replace_all_rollups && !envelope.deleted_hourly_buckets.is_empty() {
        let mut del_stmt = tx.prepare_cached(
            r#"
            DELETE FROM usage_hourly_rollups
            WHERE device_id = ?1
              AND provider_id = ?2
              AND model_id = ?3
              AND bucket_start_ms = ?4
              AND updated_at_ms <= ?5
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
        for del in &envelope.deleted_hourly_buckets {
            let removed = del_stmt.execute(params![
                remote_device_id,
                del.provider_id,
                del.model_id,
                del.bucket_start_ms,
                del.deleted_at_ms,
            ])?;
            if removed > 0 {
                del_activity_stmt.execute(params![
                    remote_device_id,
                    del.provider_id,
                    del.model_id,
                    del.bucket_start_ms,
                ])?;
                hourly_deleted += removed;
                affected_days.insert((
                    remote_device_id.to_string(),
                    del.bucket_start_ms.div_euclid(DAY_MS) * DAY_MS,
                ));
            }
        }
    }

    struct PreviousRemoteSub {
        provider_id: String,
        account_key: Option<String>,
        used_percent: f64,
        resets_at_ms: Option<i64>,
        changed_at_ms: Option<i64>,
    }

    let mut previous_subs: HashMap<(String, String), PreviousRemoteSub> = HashMap::new();
    {
        let mut prev_stmt = tx.prepare_cached(
            r#"
            SELECT plan_id, window_id, provider_id, account_key, used_percent, resets_at_ms, changed_at_ms
            FROM remote_subscription_snapshots
            WHERE device_id = ?1
            "#,
        )?;
        let prev_rows = prev_stmt.query_map(params![remote_device_id], |row| {
            let plan_id: String = row.get(0)?;
            let window_id: String = row.get(1)?;
            Ok((
                (plan_id.to_ascii_lowercase(), window_id.to_ascii_lowercase()),
                PreviousRemoteSub {
                    provider_id: row.get(2)?,
                    account_key: row.get(3)?,
                    used_percent: row.get(4)?,
                    resets_at_ms: row.get::<_, Option<i64>>(5)?.filter(|&ts| ts > 0),
                    changed_at_ms: row.get(6)?,
                },
            ))
        })?;
        for row in prev_rows {
            let (key, val) = row?;
            previous_subs.insert(key, val);
        }
    }

    tx.execute(
        "DELETE FROM remote_subscription_snapshots WHERE device_id = ?1",
        params![remote_device_id],
    )?;
    let mut sub_stmt = tx.prepare_cached(
        r#"
        INSERT INTO remote_subscription_snapshots (
            device_id, device_display_name, plan_id, window_id, provider_id,
            plan_name, window_label, used_percent, resets_at_ms, source,
            monthly_fee_micro_usd, updated_at_ms, account_key, observed_at_ms, changed_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
        "#,
    )?;
    for snap in &envelope.subscription_snapshots {
        let normalized_reset = snap.resets_at_ms.filter(|&ts| ts > 0);
        // A device whose clock runs ahead must not look fresher than everyone else.
        let clamped_observed = snap.observed_at_ms.map(|ts| ts.min(received_at_ms));
        let incoming_changed = snap.changed_at_ms.map(|ts| ts.min(received_at_ms));
        let same_baseline = previous_subs
            .get(&(
                snap.plan_id.to_ascii_lowercase(),
                snap.window_id.to_ascii_lowercase(),
            ))
            .filter(|prev| {
                prev.provider_id.eq_ignore_ascii_case(&snap.provider_id)
                    && prev.account_key == snap.account_key
            });
        let effective_changed = match same_baseline {
            Some(prev) => {
                let used_moved = (snap.used_percent - prev.used_percent).abs() > 1e-6;
                let reset_moved = match (prev.resets_at_ms, normalized_reset) {
                    (Some(a), Some(b)) => (a - b).abs() > 60_000,
                    (None, None) => false,
                    _ => true,
                };
                if used_moved || reset_moved {
                    // Prefer the sender's authoritative change time when present; only infer from
                    // observation/envelope timestamps for older peers that omit `changed_at_ms`.
                    incoming_changed.or_else(|| {
                        Some(
                            clamped_observed
                                .unwrap_or_else(|| envelope.generated_at_ms.min(received_at_ms))
                                .min(received_at_ms),
                        )
                    })
                } else {
                    // Accept a legitimate newer sender `changed_at_ms` even when the net percentage
                    // returned to its previous value (e.g. 0% -> 33% -> 0% while offline), while
                    // preventing future-clock replays from drifting forward.
                    let observation_ceiling = snap
                        .observed_at_ms
                        .unwrap_or(envelope.generated_at_ms);
                    match snap.changed_at_ms {
                        Some(raw_changed)
                            if raw_changed <= received_at_ms && raw_changed <= observation_ceiling =>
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
            snap.plan_id,
            snap.window_id,
            snap.provider_id,
            snap.plan_name,
            snap.window_label,
            snap.used_percent,
            normalized_reset,
            snap.source,
            snap.monthly_fee_micro_usd,
            envelope.generated_at_ms.max(received_at_ms),
            snap.account_key,
            clamped_observed,
            effective_changed,
        ])?;
    }
    refresh_inferred_account_links(tx, received_at_ms)?;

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
            fetched_at_ms, updated_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
        "#,
    )?;
    for payg in &envelope.payg_snapshots {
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
            payg.fetched_at_ms,
            // Its "today" and "this month" end when the sender counted them, however late they arrive.
            payg.updated_at_ms.max(envelope.generated_at_ms).min(received_at_ms),
        ])?;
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
    for (remote_device_id, day_start_ms) in affected_days {
        let day_end_ms = day_start_ms.saturating_add(DAY_MS - 1);
        tx.execute(
            "DELETE FROM usage_daily_rollups WHERE device_id = ?1 AND bucket_start_ms = ?2",
            params![remote_device_id, day_start_ms],
        )?;
        tx.execute(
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
            params![remote_device_id, day_start_ms, day_end_ms],
        )?;
    }
    Ok(())
}
