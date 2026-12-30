//! Subscription plans, observed rate-limit windows and pay-as-you-go accounts.

use super::*;
use crate::pricing::KIMI_PROFILE_HINT_SOURCE;

impl Storage {
    pub fn list_observed_rate_limits(&self) -> CoreResult<Vec<ObservedRateLimitWindow>> {
        self.with_read_conn(|conn| {
            // Windows of a provider whose auto-discovered plan the user removed stay hidden, so a
            // removed row never comes back as a separate observed-window row.
            let mut stmt = conn.prepare_cached(
                "SELECT provider_id FROM subscription_plans WHERE plan_id LIKE 'auto_%' AND user_dismissed = 1",
            )?;
            let dismissed: BTreeSet<String> = stmt
                .query_map([], |row| {
                    row.get::<_, String>(0).map(|p| p.to_ascii_lowercase())
                })?
                .collect::<Result<_, _>>()?;
            Ok(load_observed_rate_limits(conn)?
                .into_iter()
                .filter(|o| {
                    o.source.as_deref() != Some("local_log_hint")
                        && o.window_name != "tier_hint"
                        && !dismissed.contains(&o.provider_id.to_ascii_lowercase())
                })
                .collect())
        })
    }

    /// Replace the synced `AI Subscription Catalog` template table atomically and refresh any
    /// untouched auto-discovered subscription rows if their catalog tier name or fee changed.
    /// Returns `(catalog_updated, synced_plans_count)`.
    pub fn apply_synced_subscription_catalog(
        &self,
        remote_templates: &[SubscriptionPlanTemplate],
        synced_at_ms: i64,
    ) -> CoreResult<(bool, usize)> {
        if remote_templates.is_empty() {
            return Err(CoreError::Validation(
                "Synced subscription catalog cannot be empty".to_string(),
            ));
        }

        let new_hash = compute_subscription_catalog_hash(remote_templates);
        let plan_count = remote_templates.len();

        self.with_conn_mut(|conn| {
            let existing_hash: Option<String> = conn
                .query_row(
                    "SELECT subscription_catalog_hash FROM app_preferences WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let existing_rows: i64 =
                conn.query_row("SELECT COUNT(*) FROM subscription_catalog", [], |r| {
                    r.get(0)
                })?;

            if existing_hash.as_deref() == Some(new_hash.as_str()) && existing_rows > 0 {
                conn.execute(
                    "UPDATE app_preferences SET last_subscription_sync_at_ms = ?1, updated_at_ms = ?1 WHERE id = 1",
                    params![synced_at_ms],
                )?;
                return Ok((false, existing_rows as usize));
            }

            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM subscription_catalog", [])?;

            {
                let mut stmt = tx.prepare(
                    r#"
                    INSERT INTO subscription_catalog (
                        template_id, provider_id, plan_name, monthly_fee_micro_usd,
                        windows_json, description, sort_order, updated_at_ms
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                    "#,
                )?;

                for (idx, tpl) in remote_templates.iter().enumerate() {
                    let windows_json = serde_json::to_string(&tpl.windows)?;
                    stmt.execute(params![
                        tpl.template_id,
                        tpl.provider_id,
                        tpl.plan_name,
                        tpl.monthly_fee_micro_usd,
                        windows_json,
                        tpl.description,
                        idx as i64,
                        synced_at_ms,
                    ])?;
                }
            }

            tx.execute(
                r#"
                UPDATE app_preferences
                SET last_subscription_sync_at_ms = ?1,
                    subscription_catalog_hash = ?2,
                    updated_at_ms = ?1
                WHERE id = 1
                "#,
                params![synced_at_ms, new_hash],
            )?;

            let auto_providers: Vec<String> = {
                let mut stmt = tx.prepare(
                    r#"
                    SELECT DISTINCT provider_id
                    FROM subscription_plans
                    WHERE (plan_id LIKE 'auto_%' OR auto_source IS NOT NULL)
                      AND user_customized = 0
                      AND user_dismissed = 0
                    "#,
                )?;
                let mapped = stmt.query_map([], |row| row.get::<_, String>(0))?;
                mapped.collect::<Result<Vec<_>, _>>()?
            };

            for pid in auto_providers {
                sync_auto_subscription_for_provider_conn(&tx, &pid, synced_at_ms)?;
            }

            tx.commit()?;
            Ok((true, plan_count))
        })
    }

    pub fn list_subscription_plans(&self) -> CoreResult<Vec<SubscriptionPlan>> {
        self.with_read_conn(load_subscription_plans)
    }

    pub fn upsert_subscription_plan(&self, plan: &SubscriptionPlan) -> CoreResult<()> {
        let now_ms = Utc::now().timestamp_millis();
        let windows_json = serde_json::to_string(&plan.windows)?;
        let is_auto = plan.auto_source.is_some();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !is_auto {
                tx.execute(
                    r#"
                    DELETE FROM subscription_plans
                    WHERE provider_id = ?1
                      AND plan_id != ?2
                      AND (plan_id LIKE 'auto_%' OR auto_source IS NOT NULL)
                      AND user_customized = 0
                    "#,
                    params![plan.provider_id, plan.plan_id],
                )?;
            }
            tx.execute(
                r#"
                INSERT INTO subscription_plans
                    (plan_id, provider_id, plan_name, enabled, monthly_fee_micro_usd, windows_json, is_user_configured, auto_source, user_customized, user_dismissed, updated_at_ms)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, 1, 0, ?8)
                ON CONFLICT(plan_id) DO UPDATE SET
                    provider_id = excluded.provider_id,
                    plan_name = excluded.plan_name,
                    enabled = excluded.enabled,
                    monthly_fee_micro_usd = excluded.monthly_fee_micro_usd,
                    windows_json = excluded.windows_json,
                    is_user_configured = 1,
                    auto_source = excluded.auto_source,
                    user_customized = 1,
                    user_dismissed = 0,
                    updated_at_ms = excluded.updated_at_ms
                "#,
                params![
                    plan.plan_id,
                    plan.provider_id,
                    plan.plan_name,
                    i64::from(plan.enabled),
                    plan.monthly_fee_micro_usd,
                    windows_json,
                    plan.auto_source,
                    now_ms,
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Flip a plan's `enabled` flag only. Unlike [`Self::upsert_subscription_plan`] this does not
    /// mark an auto-discovered plan as user-customized, so its tier name, fee and windows keep
    /// following official observations after the user pauses or resumes it.
    pub fn set_subscription_plan_enabled(&self, plan_id: &str, enabled: bool) -> CoreResult<()> {
        let trimmed = plan_id.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Validation("plan_id cannot be empty".to_string()));
        }
        let now_ms = Utc::now().timestamp_millis();
        self.with_conn_mut(|conn| {
            let changed = conn.execute(
                "UPDATE subscription_plans SET enabled = ?2, updated_at_ms = ?3 WHERE plan_id = ?1",
                params![trimmed, i64::from(enabled), now_ms],
            )?;
            if changed == 0 {
                return Err(CoreError::Validation(format!(
                    "subscription plan {trimmed} not found"
                )));
            }
            Ok(())
        })
    }

    pub fn delete_subscription_plan(&self, plan_id: &str) -> CoreResult<()> {
        let trimmed = plan_id.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Validation(
                "Subscription plan_id cannot be empty".to_string(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();
        self.with_conn(|conn| {
            let auto_source: Option<Option<String>> = conn
                .query_row(
                    "SELECT auto_source FROM subscription_plans WHERE plan_id = ?1",
                    params![trimmed],
                    |row| row.get(0),
                )
                .optional()?;

            if auto_source.is_none() {
                // Removing an auto-discovered provider that has observed windows but no plan row
                // yet: record the dismissal so its windows stay hidden like any removed plan.
                if let Some(provider_id) = trimmed.strip_prefix("auto_").filter(|p| !p.is_empty()) {
                    conn.execute(
                        r#"
                        INSERT INTO subscription_plans
                            (plan_id, provider_id, plan_name, enabled, monthly_fee_micro_usd, windows_json, is_user_configured, auto_source, user_customized, user_dismissed, updated_at_ms)
                        VALUES (?1, ?2, ?2, 0, 0, '[]', 0, NULL, 0, 1, ?3)
                        "#,
                        params![trimmed, provider_id, now_ms],
                    )?;
                }
                return Ok(());
            }
            if auto_source.flatten().is_some() || trimmed.starts_with("auto_") {
                conn.execute(
                    r#"
                    UPDATE subscription_plans
                    SET enabled = 0, is_user_configured = 0, user_dismissed = 1, updated_at_ms = ?2
                    WHERE plan_id = ?1
                    "#,
                    params![trimmed, now_ms],
                )?;
            } else {
                conn.execute(
                    "DELETE FROM subscription_plans WHERE plan_id = ?1",
                    params![trimmed],
                )?;
            }
            Ok(())
        })
    }

    pub fn reset_auto_subscription_dismissal(&self, provider_id: &str) -> CoreResult<()> {
        let now_ms = Utc::now().timestamp_millis();
        self.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE subscription_plans
                SET user_dismissed = 0, updated_at_ms = ?2
                WHERE provider_id = ?1 AND (plan_id LIKE 'auto_%' OR auto_source IS NOT NULL)
                "#,
                params![provider_id, now_ms],
            )?;
            conn.execute(
                r#"
                UPDATE payg_accounts
                SET user_dismissed = 0, enabled = 1, updated_at_ms = ?2
                WHERE provider_id = ?1 AND is_auto = 1
                "#,
                params![provider_id, now_ms],
            )?;
            Ok(())
        })
    }

    pub fn upsert_payg_account(&self, account: &PaygAccount) -> CoreResult<()> {
        let account_id = account.account_id.trim();
        let provider_id = account.provider_id.trim();
        let account_name = account.account_name.trim();
        if account_id.is_empty() || provider_id.is_empty() || account_name.is_empty() {
            return Err(CoreError::Validation(
                "PAYG account_id, provider_id, and account_name cannot be empty".to_string(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();
        let updated_at_ms = if account.updated_at_ms > 0 {
            account.updated_at_ms
        } else {
            now_ms
        };
        let is_auto = account.is_auto || account_id.starts_with("auto_");
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !is_auto {
                tx.execute(
                    "DELETE FROM payg_accounts WHERE provider_id = ?1 AND account_id != ?2 AND is_auto = 1",
                    params![provider_id, account_id],
                )?;
            }
            tx.execute(
                r#"
                INSERT INTO payg_accounts (
                    account_id, provider_id, account_name, enabled,
                    manual_balance_micro_usd, balance_anchor_ms, monthly_budget_micro_usd,
                    is_auto, user_dismissed, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9)
                ON CONFLICT(account_id) DO UPDATE SET
                    provider_id = excluded.provider_id,
                    account_name = excluded.account_name,
                    enabled = excluded.enabled,
                    manual_balance_micro_usd = excluded.manual_balance_micro_usd,
                    balance_anchor_ms = excluded.balance_anchor_ms,
                    monthly_budget_micro_usd = excluded.monthly_budget_micro_usd,
                    is_auto = CASE
                        WHEN payg_accounts.account_id LIKE 'auto_%' THEN payg_accounts.is_auto
                        ELSE excluded.is_auto
                    END,
                    user_dismissed = 0,
                    updated_at_ms = excluded.updated_at_ms
                "#,
                params![
                    account_id,
                    provider_id,
                    account_name,
                    i64::from(account.enabled),
                    account.manual_balance_micro_usd,
                    account.balance_anchor_ms,
                    account.monthly_budget_micro_usd,
                    i64::from(account.is_auto),
                    updated_at_ms,
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn delete_payg_account(&self, account_id: &str) -> CoreResult<()> {
        let trimmed = account_id.trim();
        if trimmed.is_empty() {
            return Err(CoreError::Validation(
                "PAYG account_id cannot be empty".to_string(),
            ));
        }
        let now_ms = Utc::now().timestamp_millis();
        self.with_conn(|conn| {
            let is_auto: Option<i64> = conn
                .query_row(
                    "SELECT is_auto FROM payg_accounts WHERE account_id = ?1",
                    params![trimmed],
                    |row| row.get(0),
                )
                .optional()?;
            if is_auto == Some(1) || trimmed.starts_with("auto_") {
                conn.execute(
                    "UPDATE payg_accounts SET enabled = 0, user_dismissed = 1, updated_at_ms = ?2 WHERE account_id = ?1",
                    params![trimmed, now_ms],
                )?;
            } else {
                conn.execute(
                    "DELETE FROM payg_accounts WHERE account_id = ?1",
                    params![trimmed],
                )?;
            }
            Ok(())
        })
    }

    pub fn query_payg_accounts(
        &self,
        now_ms: i64,
        tz_offset_minutes: i32,
    ) -> CoreResult<Vec<PaygAccountStatus>> {
        self.with_conn_mut(|conn| {
            let mut own =
                query_own_payg_accounts_conn(conn, now_ms, tz_offset_minutes, false, true)?;
            crate::account_quota::apply_shared_account_balances(
                conn,
                &mut own,
                now_ms,
                tz_offset_minutes,
            )?;
            Ok(own.into_iter().map(|(status, _, _)| status).collect())
        })
    }

    pub fn upsert_observed_rate_limits(
        &self,
        rate_limits: &[ObservedRateLimitWindow],
    ) -> CoreResult<()> {
        if rate_limits.is_empty() {
            return Ok(());
        }
        let now_ms = rate_limits
            .iter()
            .map(|o| o.observed_at_ms)
            .max()
            .unwrap_or(0)
            .max(Utc::now().timestamp_millis());
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut rate_limit_providers: BTreeSet<String> = BTreeSet::new();
            for obs in rate_limits {
                rate_limit_providers.insert(obs.provider_id.clone());
                upsert_rate_limit_conn(&tx, obs)?;
            }

            for pid in &rate_limit_providers {
                sync_auto_subscription_for_provider_conn(&tx, pid, now_ms)?;
            }
            if rate_limit_providers.iter().any(|p| is_matched_by_cycle(p)) {
                refresh_inferred_account_links(&tx, now_ms)?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Store what an official API reported for the account behind `account_key`, all or nothing. The answer may
    /// leave windows out, or have none at all; what is known about another account goes either way.
    /// `is_complete`: windows missing from the answer no longer exist.
    ///
    /// Returns `false` if a request made later has been answered already; nothing is stored then.
    pub fn store_api_reading(
        &self,
        balance: &ProviderBalanceSnapshot,
        account_key: Option<&str>,
        rate_limits: &[ObservedRateLimitWindow],
        tier_hint: Option<&ObservedRateLimitWindow>,
        is_complete: bool,
    ) -> CoreResult<bool> {
        let now_ms = Utc::now().timestamp_millis();
        let provider_id = balance.provider_id.as_str();
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // A time in the future stems from a clock that has been set back since.
            let is_outdated: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM provider_balances WHERE provider_id = ?1 AND fetched_at_ms > ?2 AND fetched_at_ms <= ?3)",
                params![provider_id, balance.fetched_at_ms, now_ms],
                |r| r.get(0),
            )?;
            if is_outdated {
                return Ok(false);
            }
            // Keys of the Moonshot platform have a balance in money and no plan. Any plan data stems from another
            // key then, even if it was stored before accounts were tracked.
            let is_platform_key = provider_id == provider_ids::KIMI_CODE
                && rate_limits.is_empty()
                && !balance.currency.eq_ignore_ascii_case("QUOTA");
            let mut has_changed_account = is_platform_key;
            if is_platform_key {
                tx.execute(
                    "DELETE FROM observed_rate_limits WHERE provider_id = ?1 AND (source = 'official_api' OR window_name = 'tier_hint')",
                    params![provider_id],
                )?;
            } else if account_key.is_some() {
                has_changed_account = tx.query_row(
                    r#"
                    SELECT EXISTS (
                        SELECT 1 FROM observed_rate_limits
                        WHERE provider_id = ?1 AND (source = 'official_api' OR window_name = 'tier_hint') AND account_key != ?2
                    ) OR EXISTS (
                        SELECT 1 FROM provider_balances
                        WHERE provider_id = ?1 AND account_key != ?2
                    )
                    "#,
                    params![provider_id, account_key],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "DELETE FROM observed_rate_limits WHERE provider_id = ?1 AND source = 'official_api' AND account_key IS NOT ?2",
                    params![provider_id, account_key],
                )?;
                // Hints stored before accounts were tracked may well belong to this one.
                tx.execute(
                    "DELETE FROM observed_rate_limits WHERE provider_id = ?1 AND window_name = 'tier_hint' AND account_key != ?2",
                    params![provider_id, account_key],
                )?;
            }
            super::providers::upsert_provider_balance_with_key_conn(&tx, balance, account_key)?;
            if has_changed_account {
                // The plan and its fee were read off the previous account. If this one has a plan, it is
                // discovered below.
                tx.execute(
                    r#"
                    DELETE FROM subscription_plans
                    WHERE plan_id = 'auto_' || ?1 AND enabled = 1 AND user_customized = 0 AND user_dismissed = 0
                    "#,
                    params![provider_id],
                )?;
            }
            let mut incoming_windows: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for obs in rate_limits.iter().chain(tier_hint) {
                let mut obs = obs.clone();
                obs.account_key = account_key.map(str::to_string);
                incoming_windows.insert(obs.window_name.clone());
                upsert_rate_limit_conn(&tx, &obs)?;
            }
            if is_complete {
                prune_vanished_rate_limits_conn(&tx, provider_id, "official_api", &incoming_windows)?;
            }
            sync_auto_subscription_for_provider_conn(&tx, provider_id, now_ms)?;
            tx.commit()?;
            Ok(true)
        })
    }

    /// Atomically replace all observed rate-limit windows for `(provider_id, source)` and refresh
    /// any auto-discovered subscription record. Useful for CLI / API snapshots that report a
    /// canonical active bucket list where vanished buckets should not linger.
    pub fn replace_provider_source_rate_limits(
        &self,
        provider_id: &str,
        source: &str,
        rate_limits: &[ObservedRateLimitWindow],
    ) -> CoreResult<()> {
        let trimmed_provider = provider_id.trim();
        let trimmed_source = source.trim();
        if trimmed_provider.is_empty() || trimmed_source.is_empty() {
            return Ok(());
        }
        let now_ms = rate_limits
            .iter()
            .map(|o| o.observed_at_ms)
            .max()
            .unwrap_or(0)
            .max(Utc::now().timestamp_millis());
        self.with_conn_mut(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut incoming_windows: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for obs in rate_limits {
                let mut obs = obs.clone();
                obs.provider_id = trimmed_provider.to_string();
                obs.source.get_or_insert_with(|| trimmed_source.to_string());
                incoming_windows.insert(obs.window_name.clone());
                upsert_rate_limit_conn(&tx, &obs)?;
            }
            prune_vanished_rate_limits_conn(&tx, trimmed_provider, trimmed_source, &incoming_windows)?;
            sync_auto_subscription_for_provider_conn(&tx, trimmed_provider, now_ms)?;
            if is_matched_by_cycle(trimmed_provider) {
                refresh_inferred_account_links(&tx, now_ms)?;
            }
            tx.commit()?;
            Ok(())
        })
    }
}

/// Remove observed windows for `(provider_id, source)` that are absent from a complete snapshot,
/// keeping surviving rows in place so `upsert_rate_limit_conn` can diff them and preserve `changed_at_ms`.
fn prune_vanished_rate_limits_conn(
    conn: &Connection,
    provider_id: &str,
    source: &str,
    keep_windows: &std::collections::HashSet<String>,
) -> CoreResult<()> {
    if keep_windows.is_empty() {
        conn.execute(
            "DELETE FROM observed_rate_limits WHERE provider_id = ?1 AND source = ?2",
            params![provider_id, source],
        )?;
        return Ok(());
    }
    let existing: Vec<String> = {
        let mut stmt = conn.prepare_cached(
            "SELECT window_name FROM observed_rate_limits WHERE provider_id = ?1 AND source = ?2",
        )?;
        let rows = stmt.query_map(params![provider_id, source], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut del_stmt = conn.prepare_cached(
        "DELETE FROM observed_rate_limits WHERE provider_id = ?1 AND source = ?2 AND window_name = ?3",
    )?;
    for window_name in existing {
        if !keep_windows.contains(&window_name) {
            del_stmt.execute(params![provider_id, source, window_name])?;
        }
    }
    Ok(())
}

fn long_cycle_duration_ms(window_name: &str, window_minutes: Option<i64>) -> i64 {
    if let Some(m) = window_minutes.filter(|&m| m >= 9_600) {
        return m.saturating_mul(60_000);
    }
    let lower = window_name.to_ascii_lowercase();
    if lower.contains("month") || lower.contains("30d") {
        30 * DAY_MS
    } else {
        7 * DAY_MS
    }
}

fn cycles_overlap_but_disagree(
    reset_a: i64,
    dur_a_ms: i64,
    obs_a_ms: i64,
    reset_b: i64,
    dur_b_ms: i64,
    obs_b_ms: i64,
) -> bool {
    if (reset_a - reset_b).abs() <= 5_000 {
        return false;
    }
    let ref_ms = obs_a_ms.max(obs_b_ms);
    if reset_a > ref_ms.saturating_add(5_000) && reset_b > ref_ms.saturating_add(5_000) {
        return true;
    }
    let start_a = reset_a.saturating_sub(dur_a_ms);
    let start_b = reset_b.saturating_sub(dur_b_ms);
    let tol_a = if dur_a_ms <= 8 * DAY_MS { 60_000 } else { 2 * DAY_MS };
    let tol_b = if dur_b_ms <= 8 * DAY_MS { 60_000 } else { 2 * DAY_MS };
    // Two long cycles of the same account cannot end strictly inside each other's active span.
    let b_inside_a =
        reset_b > start_a.saturating_add(tol_a) && reset_b < reset_a.saturating_sub(5_000);
    let a_inside_b =
        reset_a > start_b.saturating_add(tol_b) && reset_a < reset_b.saturating_sub(5_000);
    b_inside_a || a_inside_b
}

#[derive(Debug, Clone, Default)]
struct ProviderCyclePoolState {
    active_reset_ms: Option<i64>,
    active_duration_ms: Option<i64>,
    active_observed_at_ms: Option<i64>,
    switched_at_ms: Option<i64>,
}

fn load_provider_cycle_pool_state_conn(
    conn: &Connection,
    provider_id: &str,
    pool_key: &str,
) -> CoreResult<ProviderCyclePoolState> {
    let normalized = provider_id.trim().to_ascii_lowercase();
    if let Some(state) = conn
        .query_row(
            r#"
            SELECT active_reset_ms, active_duration_ms, active_observed_at_ms, switched_at_ms
            FROM provider_cycle_state
            WHERE provider_id = ?1 AND pool_key = ?2
            "#,
            params![normalized, pool_key],
            |r| {
                Ok(ProviderCyclePoolState {
                    active_reset_ms: r.get(0)?,
                    active_duration_ms: r.get(1)?,
                    active_observed_at_ms: r.get(2)?,
                    switched_at_ms: r.get(3)?,
                })
            },
        )
        .optional()?
    {
        if state.active_reset_ms.is_some()
            || state.active_observed_at_ms.is_some()
            || state.switched_at_ms.is_some()
        {
            return Ok(state);
        }
    }

    // Fallback to any informative (`used_percent > 0`, `resets_at_ms > observed_at_ms`) row in
    // `observed_rate_limits` if `provider_cycle_state` has not been populated yet.
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT window_name, window_minutes, used_percent, observed_at_ms, resets_at_ms
        FROM observed_rate_limits
        WHERE LOWER(provider_id) = ?1 AND account_key IS NULL
        "#,
    )?;
    let rows = stmt.query_map(params![normalized], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, Option<i64>>(4)?,
        ))
    })?;
    let mut best: Option<(i64, i64, i64)> = None;
    for row in rows {
        let (wname, wmins, used_pct, obs_ms, reset_opt) = row?;
        if !used_pct.is_finite() || used_pct <= 0.0 {
            continue;
        }
        if crate::account_quota::long_cycle_pool_key(&wname, wmins).as_deref() != Some(pool_key) {
            continue;
        }
        let Some(reset_ms) = reset_opt.filter(|&ts| ts > obs_ms) else {
            continue;
        };
        if best.is_none_or(|(_, _, prev_obs)| obs_ms >= prev_obs) {
            best = Some((reset_ms, long_cycle_duration_ms(&wname, wmins), obs_ms));
        }
    }
    Ok(match best {
        Some((reset_ms, dur_ms, obs_ms)) => ProviderCyclePoolState {
            active_reset_ms: Some(reset_ms),
            active_duration_ms: Some(dur_ms),
            active_observed_at_ms: Some(obs_ms),
            switched_at_ms: None,
        },
        None => ProviderCyclePoolState::default(),
    })
}

fn save_provider_cycle_pool_state_conn(
    conn: &Connection,
    provider_id: &str,
    pool_key: &str,
    state: &ProviderCyclePoolState,
) -> CoreResult<()> {
    let normalized = provider_id.trim().to_ascii_lowercase();
    conn.execute(
        r#"
        INSERT INTO provider_cycle_state
            (provider_id, pool_key, active_reset_ms, active_duration_ms, active_observed_at_ms, switched_at_ms)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(provider_id, pool_key) DO UPDATE SET
            active_reset_ms = excluded.active_reset_ms,
            active_duration_ms = excluded.active_duration_ms,
            active_observed_at_ms = excluded.active_observed_at_ms,
            switched_at_ms = excluded.switched_at_ms
        "#,
        params![
            normalized,
            pool_key,
            state.active_reset_ms,
            state.active_duration_ms,
            state.active_observed_at_ms,
            state.switched_at_ms,
        ],
    )?;
    Ok(())
}

/// Returns true when an unkeyed cycle-matched balance/clear at `fetched_at_ms` (optionally tagged
/// with its `cycle_reset_ms`) conflicts with the authoritative running cycle in `provider_cycle_state`
/// or predates a detected account switch / newer observed cycle without positive cycle proof.
pub(super) fn unkeyed_balance_conflicts_with_newer_cycle_conn(
    conn: &Connection,
    provider_id: &str,
    fetched_at_ms: i64,
    cycle_reset_ms: Option<i64>,
) -> CoreResult<bool> {
    let state = load_provider_cycle_pool_state_conn(conn, provider_id, "long")?;

    // Positive match with the authoritative active long cycle always succeeds, including across
    // incomplete window updates (`resets_at = NULL`), `0%` rollover placeholders, and prior reverse switches.
    if let (Some(bal_reset), Some(sr)) = (cycle_reset_ms, state.active_reset_ms) {
        if (sr - bal_reset).abs() <= 5_000 {
            return Ok(false);
        }
    }

    if state.switched_at_ms.is_some_and(|sw| fetched_at_ms < sw) {
        return Ok(true);
    }

    // When the current account switched into an untouched `0%` state (`active_reset_ms` cleared),
    // any reading still tagged with a `> 0%` cycle comes from a superseded active-account file.
    if state.active_reset_ms.is_none() && state.switched_at_ms.is_some() && cycle_reset_ms.is_some()
    {
        return Ok(true);
    }

    if let (Some(sr), Some(obs_ms)) = (state.active_reset_ms, state.active_observed_at_ms) {
        let dur_ms = state.active_duration_ms.unwrap_or(7 * DAY_MS);
        match cycle_reset_ms {
            Some(bal_reset) => {
                let superseded_conflict = obs_ms >= fetched_at_ms
                    && bal_reset > obs_ms.saturating_add(5_000)
                    && (sr - bal_reset).abs() > 5_000;
                if superseded_conflict
                    || cycles_overlap_but_disagree(
                        sr,
                        dur_ms,
                        obs_ms,
                        bal_reset,
                        dur_ms,
                        fetched_at_ms,
                    )
                {
                    return Ok(true);
                }
            }
            None => {
                // An older un-cycled balance cannot be proven to belong to a newer informative cycle.
                if obs_ms > fetched_at_ms {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn purge_incompatible_cycle_balance_conn(
    conn: &Connection,
    provider_id: &str,
    switch_obs_ms: i64,
    active_reset_ms: i64,
) -> CoreResult<()> {
    let removed = conn.execute(
        r#"
        DELETE FROM provider_balances
        WHERE LOWER(provider_id) = LOWER(?1)
          AND account_key IS NULL
          AND fetched_at_ms < ?2
          AND (
              cycle_reset_ms IS NULL
              OR ABS(cycle_reset_ms - ?3) > 5000
          )
        "#,
        params![provider_id, switch_obs_ms, active_reset_ms],
    )?;
    if removed > 0 {
        conn.execute(
            r#"
            DELETE FROM payg_accounts
            WHERE LOWER(provider_id) = LOWER(?1)
              AND is_auto = 1
              AND user_dismissed = 0
              AND manual_balance_micro_usd IS NULL
              AND monthly_budget_micro_usd IS NULL
            "#,
            params![provider_id],
        )?;
    }
    Ok(())
}

fn maybe_tombstone_balance_on_cycle_switch(
    conn: &Connection,
    obs: &ObservedRateLimitWindow,
) -> CoreResult<()> {
    if obs.account_key.is_none() && is_matched_by_cycle(&obs.provider_id) {
        let Some(obs_pool) =
            crate::account_quota::long_cycle_pool_key(&obs.window_name, obs.window_minutes)
        else {
            return Ok(());
        };
        // Ignore moving `0%` placeholders and incomplete (`resets_at = NULL`) updates so reliable
        // cycle state is never erased or falsely treated as an account switch — except when an
        // active `> 0%` cycle has NOT ended yet and a newer reading either drops to `0%` (without a
        // matching reset) or drops significantly in usage (`40% -> 5%` with `resets_at = NULL`).
        let Some(new_reset) = crate::account_quota::informative_long_cycle_reset_ms(obs) else {
            let is_zero = !obs.used_percent.is_finite() || obs.used_percent <= 0.0;
            let non_informative_reset = obs.resets_at_ms.is_none_or(|r| r <= obs.observed_at_ms);
            if is_zero || non_informative_reset {
                let mut state =
                    load_provider_cycle_pool_state_conn(conn, &obs.provider_id, &obs_pool)?;
                let is_newer_or_equal = state
                    .active_observed_at_ms
                    .is_none_or(|prev_obs| obs.observed_at_ms >= prev_obs);
                if is_newer_or_equal {
                    if let (Some(prev_reset), Some(prev_obs_ms)) =
                        (state.active_reset_ms, state.active_observed_at_ms)
                    {
                        if obs.observed_at_ms >= prev_obs_ms
                            && prev_reset > obs.observed_at_ms.saturating_add(5_000)
                        {
                            let mid_cycle_zero = is_zero
                                && obs.resets_at_ms.is_none_or(|zero_r| {
                                    zero_r <= obs.observed_at_ms
                                        || (prev_reset - zero_r).abs() > 5_000
                                });
                            let mid_cycle_drop = if !is_zero && non_informative_reset {
                                let mut stmt = conn.prepare_cached(
                                    r#"
                                    SELECT window_name, window_minutes, used_percent, observed_at_ms
                                    FROM observed_rate_limits
                                    WHERE LOWER(provider_id) = LOWER(?1) AND account_key IS NULL
                                    "#,
                                )?;
                                let rows = stmt.query_map(params![obs.provider_id], |r| {
                                    Ok((
                                        r.get::<_, String>(0)?,
                                        r.get::<_, Option<i64>>(1)?,
                                        r.get::<_, f64>(2)?,
                                        r.get::<_, i64>(3)?,
                                    ))
                                })?;
                                let mut best: Option<(f64, i64)> = None;
                                for row in rows {
                                    let (wname, wmins, upct, oms) = row?;
                                    if crate::account_quota::long_cycle_pool_key(&wname, wmins)
                                        .as_deref()
                                        == Some(obs_pool.as_str())
                                        && oms <= obs.observed_at_ms
                                        && best.is_none_or(|(_, b_ms)| oms >= b_ms)
                                    {
                                        best = Some((upct, oms));
                                    }
                                }
                                best.is_some_and(|(pu, _)| {
                                    pu.is_finite() && pu > 0.0 && obs.used_percent + 0.5 < pu
                                })
                            } else {
                                false
                            };
                            if mid_cycle_zero || mid_cycle_drop {
                                state.switched_at_ms = Some(
                                    state
                                        .switched_at_ms
                                        .map_or(obs.observed_at_ms, |s| s.max(obs.observed_at_ms)),
                                );
                                purge_incompatible_cycle_balance_conn(
                                    conn,
                                    &obs.provider_id,
                                    obs.observed_at_ms,
                                    i64::MIN / 2,
                                )?;
                                if let Ok(local_dev) = super::query_local_device(conn) {
                                    conn.execute(
                                        "DELETE FROM inferred_account_links WHERE LOWER(provider_id) = LOWER(?1) AND (device_a = ?2 OR device_b = ?2)",
                                        params![obs.provider_id.trim(), local_dev.device_id],
                                    )?;
                                }
                                state.active_reset_ms = None;
                                state.active_duration_ms = None;
                                state.active_observed_at_ms = Some(obs.observed_at_ms);
                                save_provider_cycle_pool_state_conn(
                                    conn,
                                    &obs.provider_id,
                                    &obs_pool,
                                    &state,
                                )?;
                            }
                        }
                    } else if is_zero && state.active_reset_ms.is_none() {
                        state.active_observed_at_ms = Some(obs.observed_at_ms);
                        save_provider_cycle_pool_state_conn(
                            conn,
                            &obs.provider_id,
                            &obs_pool,
                            &state,
                        )?;
                    }
                }
            }
            return Ok(());
        };
        let new_dur_ms = long_cycle_duration_ms(&obs.window_name, obs.window_minutes);
        let mut state = load_provider_cycle_pool_state_conn(conn, &obs.provider_id, &obs_pool)?;

        // Never let a replayed pre-switch observation evict or alter post-switch pool state.
        if state
            .switched_at_ms
            .is_some_and(|sw| obs.observed_at_ms < sw)
        {
            return Ok(());
        }

        // Check whether a newer observation for this pool was already ingested out-of-order.
        // If that newer stored row has no informative reset (`resets_at = NULL` / `<= oms` or `0%`),
        // compare its usage against this older running cycle before installing or advancing `state`
        // — unless `state` already holds a newer informative cycle from a different account (`Y` at
        // `t + 60s` followed by `6%` NULL `Y` at `t + 120s`, when `X` at `t` is scanned later).
        let superseded_by_newer_other_cycle = match (state.active_reset_ms, state.active_observed_at_ms)
        {
            (Some(prev_reset), Some(prev_obs_ms)) => {
                prev_obs_ms > obs.observed_at_ms && (prev_reset - new_reset).abs() > 5_000
            }
            _ => false,
        };
        type NewerPoolRow = (f64, Option<i64>, i64);
        let newer_pool_reading: Option<NewerPoolRow> = if superseded_by_newer_other_cycle {
            None
        } else {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT window_name, window_minutes, used_percent, resets_at_ms, observed_at_ms
                FROM observed_rate_limits
                WHERE LOWER(provider_id) = LOWER(?1) AND account_key IS NULL AND observed_at_ms > ?2
                "#,
            )?;
            let rows = stmt.query_map(params![obs.provider_id, obs.observed_at_ms], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?;
            let mut best: Option<NewerPoolRow> = None;
            for row in rows {
                let (wname, wmins, upct, r_opt, oms) = row?;
                if crate::account_quota::long_cycle_pool_key(&wname, wmins).as_deref()
                    == Some(obs_pool.as_str())
                    && best.is_none_or(|(_, _, b_ms)| oms >= b_ms)
                {
                    best = Some((upct, r_opt, oms));
                }
            }
            best
        };
        let newer_incomplete_obs_ms = if let Some((newer_used, newer_reset, newer_obs_ms)) =
            newer_pool_reading
        {
            let newer_has_informative_reset =
                newer_used.is_finite() && newer_used > 0.0 && newer_reset.is_some_and(|r| r > newer_obs_ms);
            if !newer_has_informative_reset {
                if new_reset <= newer_obs_ms {
                    if state.active_reset_ms.is_some_and(|pr| pr <= newer_obs_ms) {
                        state.active_reset_ms = None;
                        state.active_duration_ms = None;
                        save_provider_cycle_pool_state_conn(
                            conn,
                            &obs.provider_id,
                            &obs_pool,
                            &state,
                        )?;
                    }
                    return Ok(());
                }
                let newer_contradicts = !newer_used.is_finite()
                    || newer_used <= 0.0
                    || newer_used + 0.5 < obs.used_percent;
                if new_reset > newer_obs_ms.saturating_add(5_000) && newer_contradicts {
                    let boundary_ms = obs.observed_at_ms.saturating_add(1);
                    state.switched_at_ms = Some(
                        state
                            .switched_at_ms
                            .map_or(boundary_ms, |s| s.max(boundary_ms)),
                    );
                    state.active_reset_ms = None;
                    state.active_duration_ms = None;
                    state.active_observed_at_ms = Some(
                        state
                            .active_observed_at_ms
                            .map_or(newer_obs_ms, |o| o.max(newer_obs_ms)),
                    );
                    purge_incompatible_cycle_balance_conn(
                        conn,
                        &obs.provider_id,
                        boundary_ms,
                        i64::MIN / 2,
                    )?;
                    if let Ok(local_dev) = super::query_local_device(conn) {
                        conn.execute(
                            "DELETE FROM inferred_account_links WHERE LOWER(provider_id) = LOWER(?1) AND (device_a = ?2 OR device_b = ?2)",
                            params![obs.provider_id.trim(), local_dev.device_id],
                        )?;
                    }
                    save_provider_cycle_pool_state_conn(
                        conn,
                        &obs.provider_id,
                        &obs_pool,
                        &state,
                    )?;
                    return Ok(());
                }
                Some(newer_obs_ms)
            } else {
                None
            }
        } else {
            None
        };

        match (state.active_reset_ms, state.active_observed_at_ms) {
            (None, Some(prev_obs_ms)) if obs.observed_at_ms < prev_obs_ms => {
                // Current state is a newer `0%` account (observed at `prev_obs_ms > obs.observed_at_ms`).
                // Never overwrite the zero-state boundary or advance an already-established switch
                // boundary past post-switch `0%` balances when an older X window is replayed.
                if state
                    .switched_at_ms
                    .is_some_and(|sw| obs.observed_at_ms < sw)
                {
                    return Ok(());
                }
                if new_reset > prev_obs_ms.saturating_add(5_000) {
                    let boundary_ms = obs.observed_at_ms.saturating_add(1);
                    state.switched_at_ms = Some(
                        state
                            .switched_at_ms
                            .map_or(boundary_ms, |s| s.max(boundary_ms)),
                    );
                    purge_incompatible_cycle_balance_conn(
                        conn,
                        &obs.provider_id,
                        boundary_ms,
                        i64::MIN / 2,
                    )?;
                    save_provider_cycle_pool_state_conn(
                        conn,
                        &obs.provider_id,
                        &obs_pool,
                        &state,
                    )?;
                }
            }
            (None, _) => {
                if state
                    .switched_at_ms
                    .is_some_and(|sw| obs.observed_at_ms < sw)
                {
                    return Ok(());
                }
                let max_adopt_obs_ms = newer_incomplete_obs_ms.unwrap_or(obs.observed_at_ms);
                // First informative cycle observed for this pool (at or after any `0%` boundary):
                // check whether an untagged balance belongs to or predates the start of this cycle.
                if obs_pool == "long" {
                    let untagged_fetched: Option<i64> = conn
                        .query_row(
                            "SELECT fetched_at_ms FROM provider_balances WHERE LOWER(provider_id) = LOWER(?1) AND account_key IS NULL AND cycle_reset_ms IS NULL",
                            params![obs.provider_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(bal_fetched_ms) = untagged_fetched {
                        if bal_fetched_ms <= max_adopt_obs_ms && bal_fetched_ms < new_reset {
                            let new_start_ms = new_reset.saturating_sub(new_dur_ms);
                            let tol_ms = if new_dur_ms <= 8 * DAY_MS { 60_000 } else { 2 * DAY_MS };
                            if bal_fetched_ms <= obs.observed_at_ms
                                && new_start_ms.saturating_add(tol_ms) < bal_fetched_ms
                            {
                                state.switched_at_ms = Some(
                                    state
                                        .switched_at_ms
                                        .map_or(obs.observed_at_ms, |s| s.max(obs.observed_at_ms)),
                                );
                                purge_incompatible_cycle_balance_conn(
                                    conn,
                                    &obs.provider_id,
                                    obs.observed_at_ms,
                                    new_reset,
                                )?;
                                if let Ok(local_dev) = super::query_local_device(conn) {
                                    conn.execute(
                                        "DELETE FROM inferred_account_links WHERE LOWER(provider_id) = LOWER(?1) AND (device_a = ?2 OR device_b = ?2)",
                                        params![obs.provider_id.trim(), local_dev.device_id],
                                    )?;
                                }
                            } else {
                                conn.execute(
                                    "UPDATE provider_balances SET cycle_reset_ms = ?2 WHERE LOWER(provider_id) = LOWER(?1) AND account_key IS NULL AND cycle_reset_ms IS NULL AND fetched_at_ms <= ?3",
                                    params![obs.provider_id, new_reset, max_adopt_obs_ms],
                                )?;
                            }
                        }
                    }
                }
                state.active_reset_ms = Some(new_reset);
                state.active_duration_ms = Some(new_dur_ms);
                state.active_observed_at_ms = Some(max_adopt_obs_ms);
                save_provider_cycle_pool_state_conn(conn, &obs.provider_id, &obs_pool, &state)?;
            }
            (Some(prev_reset), Some(prev_obs_ms)) => {
                let prev_dur_ms = state.active_duration_ms.unwrap_or(7 * DAY_MS);
                let same_cycle = (prev_reset - new_reset).abs() <= 5_000;
                if obs.observed_at_ms >= prev_obs_ms {
                    let max_adopt_obs_ms =
                        newer_incomplete_obs_ms.unwrap_or(obs.observed_at_ms);
                    let conflicts = !same_cycle
                        && (prev_reset > obs.observed_at_ms.saturating_add(5_000)
                            || cycles_overlap_but_disagree(
                                prev_reset,
                                prev_dur_ms,
                                prev_obs_ms,
                                new_reset,
                                new_dur_ms,
                                obs.observed_at_ms,
                            ));
                    if conflicts {
                        state.switched_at_ms = Some(
                            state
                                .switched_at_ms
                                .map_or(obs.observed_at_ms, |s| s.max(obs.observed_at_ms)),
                        );
                        purge_incompatible_cycle_balance_conn(
                            conn,
                            &obs.provider_id,
                            obs.observed_at_ms,
                            new_reset,
                        )?;
                        if let Ok(local_dev) = super::query_local_device(conn) {
                            conn.execute(
                                "DELETE FROM inferred_account_links WHERE LOWER(provider_id) = LOWER(?1) AND (device_a = ?2 OR device_b = ?2)",
                                params![obs.provider_id.trim(), local_dev.device_id],
                            )?;
                        }
                    } else if same_cycle && obs_pool == "long" {
                        conn.execute(
                            r#"
                            UPDATE provider_balances
                            SET cycle_reset_ms = ?2
                            WHERE LOWER(provider_id) = LOWER(?1)
                              AND account_key IS NULL
                              AND cycle_reset_ms IS NULL
                              AND fetched_at_ms >= ?3
                              AND fetched_at_ms <= ?4
                              AND fetched_at_ms < ?2
                            "#,
                            params![
                                obs.provider_id,
                                new_reset,
                                prev_obs_ms,
                                max_adopt_obs_ms,
                            ],
                        )?;
                    } else if !same_cycle && obs_pool == "long" {
                        // Natural consecutive rollover of the active cycle: advance the accepted
                        // balance's cycle lineage (and adopt any fresh untagged `0%` balance
                        // fetched during the rollover window) so prior switch boundaries or newer
                        // window timestamps never hide valid Credits.
                        let new_start_ms = new_reset.saturating_sub(new_dur_ms);
                        let tol_ms = if new_dur_ms <= 8 * DAY_MS { 60_000 } else { 2 * DAY_MS };
                        conn.execute(
                            r#"
                            UPDATE provider_balances
                            SET cycle_reset_ms = ?2
                            WHERE LOWER(provider_id) = LOWER(?1)
                              AND account_key IS NULL
                              AND (
                                  (cycle_reset_ms IS NOT NULL AND ABS(cycle_reset_ms - ?3) <= 5000)
                                  OR (
                                      cycle_reset_ms IS NULL
                                      AND fetched_at_ms <= ?4
                                      AND fetched_at_ms + 5000 >= ?3
                                      AND ?5 >= fetched_at_ms
                                  )
                              )
                            "#,
                            params![
                                obs.provider_id,
                                new_reset,
                                prev_reset,
                                max_adopt_obs_ms,
                                new_start_ms.saturating_add(tol_ms),
                            ],
                        )?;
                    }
                    state.active_reset_ms = Some(new_reset);
                    state.active_duration_ms = Some(new_dur_ms);
                    state.active_observed_at_ms = Some(max_adopt_obs_ms);
                    save_provider_cycle_pool_state_conn(conn, &obs.provider_id, &obs_pool, &state)?;
                } else {
                    let conflicts = !same_cycle
                        && (new_reset > prev_obs_ms.saturating_add(5_000)
                            || cycles_overlap_but_disagree(
                                prev_reset,
                                prev_dur_ms,
                                prev_obs_ms,
                                new_reset,
                                new_dur_ms,
                                obs.observed_at_ms,
                            ));
                    if conflicts {
                        state.switched_at_ms = Some(
                            state
                                .switched_at_ms
                                .map_or(prev_obs_ms, |s| s.max(prev_obs_ms)),
                        );
                        purge_incompatible_cycle_balance_conn(
                            conn,
                            &obs.provider_id,
                            prev_obs_ms,
                            prev_reset,
                        )?;
                        if let Ok(local_dev) = super::query_local_device(conn) {
                            conn.execute(
                                "DELETE FROM inferred_account_links WHERE LOWER(provider_id) = LOWER(?1) AND (device_a = ?2 OR device_b = ?2)",
                                params![obs.provider_id.trim(), local_dev.device_id],
                            )?;
                        }
                        save_provider_cycle_pool_state_conn(
                            conn,
                            &obs.provider_id,
                            &obs_pool,
                            &state,
                        )?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Store one observed window unless a newer reading is already there.
pub(super) fn upsert_rate_limit_conn(
    conn: &Connection,
    obs: &ObservedRateLimitWindow,
) -> CoreResult<()> {
    let account_changed_since: bool = conn
        .prepare_cached(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM observed_rate_limits
                WHERE provider_id = ?1 AND source IS ?2 AND account_key IS NOT ?3 AND observed_at_ms > ?4
            )
            "#,
        )?
        .query_row(
            params![obs.provider_id, obs.source, obs.account_key, obs.observed_at_ms],
            |r| r.get(0),
        )?;
    if account_changed_since {
        return Ok(());
    }
    maybe_tombstone_balance_on_cycle_switch(conn, obs)?;

    // A balance of another or an unknown account must not pass for one of the account known now.
    if obs.account_key.is_some() && is_matched_by_cycle(&obs.provider_id) {
        conn.execute(
            "DELETE FROM provider_balances WHERE LOWER(provider_id) = LOWER(?1) AND account_key IS NOT ?2 AND fetched_at_ms < ?3",
            params![obs.provider_id, obs.account_key, obs.observed_at_ms],
        )?;
    }

    // Prevent stale weekly/monthly window aliases (`secondary/10080` vs `primary/10080` vs `7d`)
    // of the same logical pool from coexisting in `observed_rate_limits` across either forward
    // switches or reverse-order scans, while keeping distinct pool-qualified windows separate.
    if is_matched_by_cycle(&obs.provider_id) {
        if let Some(obs_pool) =
            crate::account_quota::long_cycle_pool_key(&obs.window_name, obs.window_minutes)
        {
            let mut stmt = conn.prepare_cached(
                r#"
                SELECT window_name, window_minutes, observed_at_ms
                FROM observed_rate_limits
                WHERE LOWER(provider_id) = LOWER(?1) AND account_key IS ?2
                "#,
            )?;
            let existing_long: Vec<(String, Option<i64>, i64)> = stmt
                .query_map(params![obs.provider_id, obs.account_key], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if existing_long.iter().any(|(wname, wmins, prev_ms)| {
                crate::account_quota::long_cycle_pool_key(wname, *wmins).as_deref()
                    == Some(obs_pool.as_str())
                    && *prev_ms > obs.observed_at_ms
            }) {
                return Ok(());
            }
            for (wname, wmins, prev_ms) in existing_long {
                if wname != obs.window_name
                    && crate::account_quota::long_cycle_pool_key(&wname, wmins).as_deref()
                        == Some(obs_pool.as_str())
                    && prev_ms <= obs.observed_at_ms
                {
                    conn.execute(
                        "DELETE FROM observed_rate_limits WHERE LOWER(provider_id) = LOWER(?1) AND window_name = ?2 AND account_key IS ?3",
                        params![obs.provider_id, wname, obs.account_key],
                    )?;
                }
            }
        }
    }
    // After signing in to another account, windows only the old account has would otherwise linger and
    // pass for windows of the new one.
    conn.prepare_cached(
        r#"
        DELETE FROM observed_rate_limits
        WHERE provider_id = ?1 AND source IS ?2 AND account_key IS NOT ?3 AND observed_at_ms <= ?4
        "#,
    )?
    .execute(params![obs.provider_id, obs.source, obs.account_key, obs.observed_at_ms])?;
    conn.prepare_cached(
        r#"
        INSERT INTO observed_rate_limits
            (provider_id, window_name, used_percent, window_minutes, resets_at_ms, observed_at_ms, source, plan_hint, account_key)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
        ON CONFLICT(provider_id, window_name) DO UPDATE SET
            changed_at_ms = CASE
                WHEN ABS(excluded.used_percent - observed_rate_limits.used_percent) > 1e-6
                  OR ((excluded.resets_at_ms IS NOT NULL AND excluded.resets_at_ms > 0)
                      != (observed_rate_limits.resets_at_ms IS NOT NULL AND observed_rate_limits.resets_at_ms > 0))
                  OR (excluded.resets_at_ms IS NOT NULL AND excluded.resets_at_ms > 0
                      AND observed_rate_limits.resets_at_ms IS NOT NULL AND observed_rate_limits.resets_at_ms > 0
                      AND ABS(excluded.resets_at_ms - observed_rate_limits.resets_at_ms) > 60000)
                THEN excluded.observed_at_ms
                ELSE observed_rate_limits.changed_at_ms
            END,
            used_percent = excluded.used_percent,
            window_minutes = excluded.window_minutes,
            resets_at_ms = excluded.resets_at_ms,
            observed_at_ms = excluded.observed_at_ms,
            source = COALESCE(excluded.source, observed_rate_limits.source),
            plan_hint = COALESCE(excluded.plan_hint, observed_rate_limits.plan_hint),
            account_key = excluded.account_key,
            vanished_at_ms = CASE
                WHEN excluded.observed_at_ms > observed_rate_limits.vanished_at_ms THEN NULL
                ELSE observed_rate_limits.vanished_at_ms
            END
        WHERE excluded.observed_at_ms >= observed_rate_limits.observed_at_ms
        "#,
    )?
    .execute(params![
        obs.provider_id,
        obs.window_name,
        obs.used_percent,
        obs.window_minutes,
        obs.resets_at_ms,
        obs.observed_at_ms,
        obs.source,
        obs.plan_hint,
        obs.account_key,
    ])?;
    Ok(())
}

pub(crate) fn load_subscription_plans(conn: &Connection) -> CoreResult<Vec<SubscriptionPlan>> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT plan_id, provider_id, plan_name, enabled, monthly_fee_micro_usd,
               windows_json, is_user_configured, auto_source, updated_at_ms
        FROM subscription_plans
        ORDER BY provider_id ASC, monthly_fee_micro_usd ASC
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        let windows_json: String = row.get(5)?;
        let windows =
            serde_json::from_str::<Vec<SubscriptionWindowRule>>(&windows_json).unwrap_or_default();
        Ok(SubscriptionPlan {
            plan_id: row.get(0)?,
            provider_id: row.get(1)?,
            plan_name: row.get(2)?,
            enabled: row.get::<_, i64>(3)? != 0,
            monthly_fee_micro_usd: row.get(4)?,
            windows,
            is_user_configured: row.get::<_, i64>(6)? != 0,
            auto_source: row.get(7)?,
            updated_at_ms: row.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub(crate) fn load_observed_rate_limits(
    conn: &Connection,
) -> CoreResult<Vec<ObservedRateLimitWindow>> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT provider_id, window_name, used_percent, window_minutes, resets_at_ms,
               observed_at_ms, source, plan_hint, account_key
        FROM observed_rate_limits
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(ObservedRateLimitWindow {
            provider_id: row.get(0)?,
            window_name: row.get(1)?,
            used_percent: row.get(2)?,
            window_minutes: row.get(3)?,
            resets_at_ms: row.get(4)?,
            observed_at_ms: row.get(5)?,
            source: row.get(6)?,
            plan_hint: row.get(7)?,
            account_key: row.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub(crate) fn load_observed_rate_limit_change_times(
    conn: &Connection,
) -> CoreResult<HashMap<(String, String), i64>> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT provider_id, window_name, changed_at_ms
        FROM observed_rate_limits
        WHERE changed_at_ms IS NOT NULL
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        let provider_id: String = row.get(0)?;
        let window_name: String = row.get(1)?;
        let changed_at_ms: i64 = row.get(2)?;
        Ok((
            (
                provider_id.to_ascii_lowercase(),
                window_name.to_ascii_lowercase(),
            ),
            changed_at_ms,
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (key, ts) = row?;
        out.insert(key, ts);
    }
    Ok(out)
}

pub(super) fn infer_window_rule_from_observed(
    provider_id: &str,
    obs: &ObservedRateLimitWindow,
    template_windows: &[SubscriptionWindowRule],
    daily_quota_limit_micro: Option<i64>,
    balance_currency: Option<&str>,
) -> SubscriptionWindowRule {
    let name = obs.window_name.to_ascii_lowercase();
    if obs.source.as_deref() == Some("official_cli")
        || crate::subscription::is_pool_qualified_window_name(&obs.window_name)
    {
        let duration_hours = obs
            .window_minutes
            .map(|m| (m / 60).max(1))
            .unwrap_or_else(|| {
                if name.contains("week") || name.contains("7d") {
                    168
                } else if name.contains("daily") || name.contains("24h") {
                    24
                } else if name.contains("month") || name.contains("30d") {
                    720
                } else {
                    5
                }
            });
        return SubscriptionWindowRule {
            window_id: obs.window_name.clone(),
            label: crate::subscription::format_authoritative_window_label(
                &obs.window_name,
                obs.window_minutes,
            ),
            duration_hours,
            rolling: duration_hours <= 168,
            unit: QuotaUnit::Tokens,
            limit_value: 100,
            warning_percent: 80,
            critical_percent: 95,
        };
    }

    let (window_id, default_label, duration_hours, rolling) = match obs.window_minutes {
        Some(m) if (240..=360).contains(&m) => ("5h".to_string(), "5h 滚动窗口".to_string(), 5, true),
        Some(m) if (1_200..=1_680).contains(&m) => {
            ("24h".to_string(), "24h 日额度".to_string(), 24, false)
        }
        Some(m) if (9_600..=10_560).contains(&m) => {
            ("7d".to_string(), "7d 周额度".to_string(), 168, true)
        }
        Some(m) if m >= 40_000 => ("30d".to_string(), "30d 月度限额".to_string(), 720, false),
        Some(m) => {
            let hours = (m / 60).max(1);
            (
                format!("{hours}h"),
                format!("{hours}h 窗口"),
                hours,
                hours <= 168,
            )
        }
        None if name.contains("primary") || name.contains("5h") => {
            ("5h".to_string(), "5h 滚动窗口".to_string(), 5, true)
        }
        None if name.contains("secondary") || name.contains("7d") || name.contains("week") => {
            ("7d".to_string(), "7d 周额度".to_string(), 168, true)
        }
        None if name.contains("30d") || name.contains("month") => {
            ("30d".to_string(), "30d 月度限额".to_string(), 720, false)
        }
        None if name.contains("daily") || name.contains("24h") || name.contains("day") => {
            ("24h".to_string(), "24h 日额度".to_string(), 24, false)
        }
        None => ("5h".to_string(), "5h 滚动窗口".to_string(), 5, true),
    };

    if provider_id == provider_ids::QCODE && window_id == "24h" {
        if let Some(limit) = daily_quota_limit_micro.filter(|&v| v > 0) {
            return SubscriptionWindowRule {
                window_id,
                label: default_label,
                duration_hours,
                rolling,
                unit: QuotaUnit::MicroUsd,
                limit_value: limit,
                warning_percent: 80,
                critical_percent: 95,
            };
        }
    }

    if let Some(tpl_win) = template_windows.iter().find(|w| w.window_id == window_id) {
        let mut cloned = tpl_win.clone();
        if provider_id == provider_ids::KIMI_CODE && balance_currency == Some("QUOTA") {
            cloned.label = match window_id.as_str() {
                "5h" => "5h 请求/频次窗口".to_string(),
                "7d" => "7d 周额度窗口".to_string(),
                "30d" => "30d 月度限额".to_string(),
                _ => cloned.label,
            };
        }
        return cloned;
    }

    SubscriptionWindowRule {
        window_id: window_id.clone(),
        label: default_label,
        duration_hours,
        rolling,
        unit: QuotaUnit::MicroUsd,
        limit_value: if window_id == "30d" {
            120_000_000
        } else {
            20_000_000
        },
        warning_percent: 80,
        critical_percent: 95,
    }
}

/// Map a Kimi Code membership level onto the catalog tier it corresponds to. Accepts the legacy
/// `LEVEL_*` enums as well as plan names such as `Allegretto` or `Kimi Pro`. Returns `None` for an
/// empty, free or unrecognised level.
fn kimi_template_for_hint(hint_lower: &str) -> Option<&'static str> {
    let hint = hint_lower.trim();
    match hint {
        "level_basic" | "basic" => return Some("kimi_code_plus"),
        "level_intermediate" | "intermediate" => return Some("kimi_code_allegretto"),
        "level_advanced" | "advanced" => return Some("kimi_code_max"),
        "level_max" => return Some("kimi_code_ultra"),
        _ => {}
    }
    hint.split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|token| match token {
            "moderato" | "plus" => Some("kimi_code_plus"),
            "allegretto" | "pro" => Some("kimi_code_allegretto"),
            "allegro" | "max" => Some("kimi_code_max"),
            "vivace" | "ultra" => Some("kimi_code_ultra"),
            _ => None,
        })
}

fn kimi_hint_is_free(hint_lower: &str) -> bool {
    hint_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token == "free")
}

pub(crate) fn sync_auto_subscription_for_provider_conn(
    conn: &Connection,
    provider_id: &str,
    now_ms: i64,
) -> CoreResult<()> {
    let trimmed = provider_id.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    // Do not auto-seed if the user already maintains an active manually created plan for this provider.
    let has_manual_plan: Option<i64> = conn
        .query_row(
            r#"
            SELECT 1
            FROM subscription_plans
            WHERE provider_id = ?1
              AND is_user_configured = 1
              AND auto_source IS NULL
              AND plan_id NOT LIKE 'auto_%'
            LIMIT 1
            "#,
            params![trimmed],
            |row| row.get(0),
        )
        .optional()?;
    if has_manual_plan.is_some() {
        return Ok(());
    }

    let obs_rows: Vec<ObservedRateLimitWindow> = load_observed_rate_limits(conn)?
        .into_iter()
        .filter(|o| o.provider_id.eq_ignore_ascii_case(trimmed))
        .collect();

    // Kimi Code plan level read from the official profile endpoint (`/coding/v1/me`).
    let profile_level: Option<String> = obs_rows
        .iter()
        .filter(|o| {
            o.window_name == "tier_hint" && o.source.as_deref() == Some(KIMI_PROFILE_HINT_SOURCE)
        })
        .max_by_key(|o| o.observed_at_ms)
        .and_then(|o| o.plan_hint.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    // A recognised official plan level is authoritative: it replaces a manual tier pick, which
    // is only a fallback for when the level is unknown.
    let official_level_known = trimmed == provider_ids::KIMI_CODE
        && profile_level.as_deref().is_some_and(|level| {
            let lower = level.to_ascii_lowercase();
            kimi_template_for_hint(&lower).is_some() || kimi_hint_is_free(&lower)
        });

    let auto_plan_id = format!("auto_{trimmed}");
    let existing_flags: Option<(i64, i64)> = conn
        .query_row(
            "SELECT user_dismissed, user_customized FROM subscription_plans WHERE plan_id = ?1",
            params![auto_plan_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((dismissed, customized)) = existing_flags {
        if dismissed != 0 || (customized != 0 && !official_level_known) {
            return Ok(());
        }
    }
    if obs_rows.is_empty() && trimmed != provider_ids::ANTIGRAVITY {
        return Ok(());
    }

    let bal_info: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT currency, daily_quota_limit_micro FROM provider_balances WHERE provider_id = ?1",
            params![trimmed],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let balance_currency = bal_info.as_ref().map(|(c, _)| c.as_str());
    let daily_quota_limit = bal_info.as_ref().and_then(|(_, l)| *l);

    let auto_source = if obs_rows
        .iter()
        .any(|o| o.source.as_deref() == Some("official_api"))
        || matches!(
            trimmed,
            provider_ids::KIMI_CODE | provider_ids::MINIMAX_CODE | provider_ids::QCODE
        ) {
        "official_api".to_string()
    } else if obs_rows
        .iter()
        .any(|o| o.source.as_deref() == Some("official_cli"))
    {
        "official_cli".to_string()
    } else if !obs_rows.is_empty()
        && obs_rows
            .iter()
            .any(|o| o.source.as_deref() != Some("local_log_hint"))
    {
        "official_log_snapshot".to_string()
    } else {
        "local_log".to_string()
    };

    let plan_hint = profile_level
        .clone()
        .or_else(|| {
            obs_rows
                .iter()
                .filter_map(|o| {
            o.plan_hint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| (o.observed_at_ms, s.to_string()))
        })
                .max_by_key(|(ts, _)| *ts)
                .map(|(_, s)| s)
        })
        .or_else(|| {
            if trimmed == provider_ids::ANTIGRAVITY {
                // Query the compact daily rollups table first (orders of magnitude fewer rows
                // than usage_events); fall back to usage_events only if rollups are empty.
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT DISTINCT LOWER(model_id) FROM usage_daily_rollups WHERE provider_id = ?1",
                    )
                    .ok()?;
                let mut models: Vec<String> = stmt
                    .query_map(params![provider_ids::ANTIGRAVITY], |r| r.get::<_, String>(0))
                    .ok()?
                    .flatten()
                    .collect();
                if models.is_empty() {
                    if let Ok(mut ev_stmt) = conn.prepare_cached(
                        "SELECT DISTINCT LOWER(model_id) FROM usage_events WHERE provider_id = ?1",
                    ) {
                        if let Ok(rows) =
                            ev_stmt.query_map(params![provider_ids::ANTIGRAVITY], |r| r.get::<_, String>(0))
                        {
                            models = rows.flatten().collect();
                        }
                    }
                }
                if models
                    .iter()
                    .any(|m| m.contains("ultra") && (m.contains("5x") || m.contains("99")))
                {
                    Some("ultra_5x".to_string())
                } else if models
                    .iter()
                    .any(|m| m.contains("ultra") || m.contains("carbon") || m.contains("g1-ultra"))
                {
                    Some("ultra".to_string())
                } else if models.iter().any(|m| m.contains("enterprise")) {
                    Some("enterprise".to_string())
                } else {
                    None
                }
            } else {
                None
            }
        });

    let real_obs_rows: Vec<&ObservedRateLimitWindow> = obs_rows
        .iter()
        .filter(|o| o.source.as_deref() != Some("local_log_hint") && o.window_name != "tier_hint")
        .collect();
    if trimmed == provider_ids::ANTIGRAVITY && plan_hint.is_none() && real_obs_rows.is_empty() {
        return Ok(());
    }

    let hint_lower = plan_hint
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();

    let templates = load_subscription_catalog_templates(conn)?;
    let preferred_tpl = templates.iter().find(|tpl| {
        tpl.provider_id == trimmed
            && match trimmed {
                provider_ids::CODEX if hint_lower.contains("pro") && hint_lower.contains("100") => {
                    tpl.template_id == "codex_pro_100"
                }
                provider_ids::CODEX if hint_lower.contains("pro") && hint_lower.contains("500") => {
                    tpl.template_id == "codex_pro_500"
                }
                provider_ids::CODEX if hint_lower.contains("pro") => tpl.template_id == "codex_pro",
                provider_ids::CODEX if hint_lower.contains("team") => {
                    tpl.template_id == "codex_team"
                }
                provider_ids::CODEX => tpl.template_id == "codex_plus",
                provider_ids::ANTIGRAVITY
                    if hint_lower.contains("ultra")
                        && (hint_lower.contains("5x") || hint_lower.contains("99")) =>
                {
                    tpl.template_id == "google_ai_ultra_5x"
                }
                provider_ids::ANTIGRAVITY if hint_lower.contains("ultra") => {
                    tpl.template_id == "google_ai_ultra"
                }
                provider_ids::ANTIGRAVITY
                    if hint_lower.contains("enterprise") || hint_lower.contains("business") =>
                {
                    tpl.template_id == "gemini_enterprise"
                }
                provider_ids::ANTIGRAVITY if hint_lower.contains("plus") => {
                    tpl.template_id == "google_ai_plus"
                }
                provider_ids::ANTIGRAVITY if hint_lower.contains("free") => {
                    tpl.template_id == "google_ai_free"
                }
                provider_ids::ANTIGRAVITY if hint_lower.contains("pro") => {
                    tpl.template_id == "google_ai_pro"
                }
                provider_ids::ANTIGRAVITY => false,
                provider_ids::KIMI_CODE => {
                    tpl.template_id
                        == kimi_template_for_hint(&hint_lower).unwrap_or("kimi_code_allegretto")
                }
                _ => true,
            }
    });
    let tpl_windows: Vec<SubscriptionWindowRule> = preferred_tpl
        .map(|t| t.windows.clone())
        .unwrap_or_default();

    let mut rules_by_id: BTreeMap<String, SubscriptionWindowRule> = BTreeMap::new();
    for obs in &real_obs_rows {
        let rule = infer_window_rule_from_observed(
            trimmed,
            obs,
            &tpl_windows,
            daily_quota_limit,
            balance_currency,
        );
        rules_by_id.entry(rule.window_id.clone()).or_insert(rule);
    }

    // Only keep windows backed by actual authoritative observations (never fabricate unverified
    // local_estimation windows for Antigravity or unreturned monthly windows).
    let mut windows: Vec<SubscriptionWindowRule> = rules_by_id.into_values().collect();
    windows.sort_by(|a, b| {
        let a_3p = a.window_id.to_ascii_lowercase().starts_with("3p-");
        let b_3p = b.window_id.to_ascii_lowercase().starts_with("3p-");
        a_3p.cmp(&b_3p)
            .then_with(|| a.duration_hours.cmp(&b.duration_hours))
            .then_with(|| a.window_id.cmp(&b.window_id))
    });
    // A known official Kimi level (e.g. a free account whose coding plan lapsed) still defines
    // the plan even when the usages endpoint returns no quota windows.
    if windows.is_empty() && trimmed != provider_ids::ANTIGRAVITY && !official_level_known {
        return Ok(());
    }

    let (plan_name, monthly_fee_micro_usd) = match trimmed {
        provider_ids::CLAUDE_CODE => {
            if hint_lower.contains("max") && (hint_lower.contains("20") || hint_lower.contains("200")) {
                ("Claude Max ($200)".to_string(), 200_000_000)
            } else if hint_lower.contains("max") {
                ("Claude Max ($100)".to_string(), 100_000_000)
            } else if hint_lower.contains("team") {
                ("Claude Team".to_string(), 30_000_000)
            } else if hint_lower.contains("pro") {
                ("Claude Pro".to_string(), 20_000_000)
            } else {
                ("Claude Code 官方订阅".to_string(), 0)
            }
        }
        provider_ids::CODEX => {
            if hint_lower.contains("pro") && hint_lower.contains("500") {
                (
                    preferred_tpl
                        .map(|t| t.plan_name.clone())
                        .unwrap_or_else(|| "ChatGPT Pro ($500) / Codex".to_string()),
                    preferred_tpl
                        .map(|t| t.monthly_fee_micro_usd)
                        .unwrap_or(500_000_000),
                )
            } else if hint_lower.contains("pro") && hint_lower.contains("100") {
                (
                    preferred_tpl
                        .map(|t| t.plan_name.clone())
                        .unwrap_or_else(|| "ChatGPT Pro ($100) / Codex".to_string()),
                    preferred_tpl
                        .map(|t| t.monthly_fee_micro_usd)
                        .unwrap_or(100_000_000),
                )
            } else if hint_lower.contains("pro") {
                ("ChatGPT Pro / Codex".to_string(), 200_000_000)
            } else if hint_lower.contains("team") {
                ("ChatGPT Team / Codex".to_string(), 25_000_000)
            } else if hint_lower.contains("enterprise") {
                ("ChatGPT Enterprise / Codex".to_string(), 0)
            } else if hint_lower.contains("edu") {
                ("ChatGPT Edu / Codex".to_string(), 0)
            } else if hint_lower.contains("plus") {
                ("ChatGPT Plus / Codex".to_string(), 20_000_000)
            } else if hint_lower.contains("free") {
                ("ChatGPT Free / Codex".to_string(), 0)
            } else {
                ("Codex 官方订阅".to_string(), 0)
            }
        }
        provider_ids::ANTIGRAVITY => {
            if hint_lower.contains("ultra")
                && (hint_lower.contains("5x") || hint_lower.contains("99"))
            {
                (
                    preferred_tpl
                        .map(|t| t.plan_name.clone())
                        .unwrap_or_else(|| "Google AI Ultra 5x".to_string()),
                    preferred_tpl
                        .map(|t| t.monthly_fee_micro_usd)
                        .unwrap_or(99_990_000),
                )
            } else if hint_lower.contains("ultra") && hint_lower.contains("249") {
                ("Google AI Ultra".to_string(), 249_990_000)
            } else if hint_lower.contains("ultra") {
                (
                    preferred_tpl
                        .map(|t| t.plan_name.clone())
                        .unwrap_or_else(|| "Google AI Ultra".to_string()),
                    preferred_tpl
                        .map(|t| t.monthly_fee_micro_usd)
                        .unwrap_or(199_990_000),
                )
            } else if hint_lower.contains("enterprise") || hint_lower.contains("business") {
                ("Gemini Enterprise / Antigravity".to_string(), 30_000_000)
            } else if hint_lower.contains("plus") {
                (
                    preferred_tpl
                        .map(|t| t.plan_name.clone())
                        .unwrap_or_else(|| "Google AI Plus".to_string()),
                    preferred_tpl
                        .map(|t| t.monthly_fee_micro_usd)
                        .unwrap_or(4_990_000),
                )
            } else if hint_lower.contains("free") {
                ("Google AI Free / Antigravity".to_string(), 0)
            } else if hint_lower.contains("pro") {
                (
                    preferred_tpl
                        .map(|t| t.plan_name.clone())
                        .unwrap_or_else(|| "Google AI Pro".to_string()),
                    preferred_tpl
                        .map(|t| t.monthly_fee_micro_usd)
                        .unwrap_or(19_990_000),
                )
            } else {
                ("Antigravity 官方配额".to_string(), 0)
            }
        }
        provider_ids::KIMI_CODE if kimi_hint_is_free(&hint_lower) => {
            ("Kimi Code Free".to_string(), 0)
        }
        provider_ids::KIMI_CODE => match (kimi_template_for_hint(&hint_lower), preferred_tpl) {
            // A recognised membership level maps 1:1 onto a catalog tier: take both the tier name
            // and its monthly fee from the catalog so they never drift apart.
            (Some(_), Some(tpl)) => (tpl.plan_name.clone(), tpl.monthly_fee_micro_usd),
            // The usages response carries no level: keep a neutral name and no fee so the user
            // picks the tier explicitly instead of us guessing a price.
            _ => ("Kimi Code 会员订阅".to_string(), 0),
        },
        provider_ids::MINIMAX_CODE => {
            if hint_lower.contains("max") {
                ("MiniMax Coding Max".to_string(), 0)
            } else if hint_lower.contains("pro") || hint_lower.contains("high") {
                ("MiniMax Coding Pro".to_string(), 0)
            } else if hint_lower.contains("plus") {
                ("MiniMax Coding Plus".to_string(), 0)
            } else if !hint_lower.is_empty() {
                let raw_hint = plan_hint.as_deref().unwrap_or("").trim();
                (format!("MiniMax Coding ({raw_hint})"), 0)
            } else {
                ("MiniMax Coding Plan".to_string(), 0)
            }
        }
        provider_ids::QCODE => {
            if hint_lower.contains("pro") || hint_lower.contains("max") {
                ("QCode Pro 订阅".to_string(), 0)
            } else if hint_lower.contains("plus") {
                ("QCode Plus 订阅".to_string(), 0)
            } else {
                ("QCode 日额度套餐".to_string(), 0)
            }
        }
        other => (format!("{other} 官方订阅"), 0),
    };

    let windows_json = serde_json::to_string(&windows)?;
    conn.execute(
        r#"
        INSERT INTO subscription_plans
            (plan_id, provider_id, plan_name, enabled, monthly_fee_micro_usd, windows_json, is_user_configured, auto_source, user_customized, user_dismissed, updated_at_ms)
        VALUES (?1, ?2, ?3, 1, ?4, ?5, 1, ?6, 0, 0, ?7)
        ON CONFLICT(plan_id) DO UPDATE SET
            plan_name = excluded.plan_name,
            monthly_fee_micro_usd = excluded.monthly_fee_micro_usd,
            windows_json = excluded.windows_json,
            is_user_configured = 1,
            auto_source = excluded.auto_source,
            user_customized = 0,
            updated_at_ms = excluded.updated_at_ms
        WHERE subscription_plans.user_dismissed = 0
          AND (subscription_plans.user_customized = 0 OR ?8 = 1)
        "#,
        params![
            auto_plan_id,
            trimmed,
            plan_name,
            monthly_fee_micro_usd,
            windows_json,
            auto_source,
            now_ms,
            i64::from(official_level_known),
        ],
    )?;

    Ok(())
}

pub(crate) fn load_subscription_catalog_templates(
    conn: &Connection,
) -> CoreResult<Vec<SubscriptionPlanTemplate>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT template_id, provider_id, plan_name, monthly_fee_micro_usd, windows_json, description
        FROM subscription_catalog
        ORDER BY sort_order ASC, template_id ASC
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        let windows_json: String = row.get(4)?;
        let windows =
            serde_json::from_str::<Vec<SubscriptionWindowRule>>(&windows_json).unwrap_or_default();
        Ok(SubscriptionPlanTemplate {
            template_id: row.get(0)?,
            provider_id: row.get(1)?,
            plan_name: row.get(2)?,
            monthly_fee_micro_usd: row.get(3)?,
            windows,
            description: row.get(5)?,
            live_windows: Vec::new(),
        })
    })?;
    let mut synced = Vec::new();
    for row in rows {
        synced.push(row?);
    }

    let built_in = subscription_plan_templates();
    if synced.is_empty() {
        return Ok(built_in);
    }

    let seen_ids: BTreeSet<String> = synced.iter().map(|t| t.template_id.clone()).collect();
    for tpl in built_in {
        if !seen_ids.contains(&tpl.template_id) {
            synced.push(tpl);
        }
    }
    Ok(synced)
}

pub(crate) fn default_payg_account_name(provider_id: &str, currency: &str) -> String {
    match (provider_id, currency) {
        (provider_ids::CODEX, c) if c.starts_with("CREDITS") => "Codex Credits".to_string(),
        (provider_ids::CODEX, _) => "Codex 按量余额".to_string(),
        (provider_ids::DEEPSEEK_HARNESS, _) => "DeepSeek 官方账户余额".to_string(),
        (provider_ids::KIMI_CODE, _) => "Kimi Code 账户余额".to_string(),
        (provider_ids::QCODE, _) => "QCode 账户余额".to_string(),
        (provider_ids::MINIMAX_CODE, _) => "MiniMax 账户余额".to_string(),
        (other, _) => format!("{} 账户余额", provider_ids::display_name(other)),
    }
}

pub(crate) fn sync_auto_payg_for_balance_conn(
    conn: &Connection,
    balance: &ProviderBalanceSnapshot,
) -> CoreResult<()> {
    let provider_id = balance.provider_id.trim();
    if provider_id.is_empty()
        || balance.currency.eq_ignore_ascii_case("QUOTA")
        || balance.currency.eq_ignore_ascii_case("CREDITS_NONE")
    {
        return Ok(());
    }
    let has_manual: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM payg_accounts WHERE provider_id = ?1 AND is_auto = 0 AND user_dismissed = 0 LIMIT 1",
            params![provider_id],
            |r| r.get(0),
        )
        .optional()?;
    if has_manual.is_some() {
        return Ok(());
    }

    let auto_id = format!("auto_{provider_id}");
    let dismissed: Option<i64> = conn
        .query_row(
            "SELECT user_dismissed FROM payg_accounts WHERE account_id = ?1",
            params![auto_id],
            |r| r.get(0),
        )
        .optional()?;
    if dismissed == Some(1) {
        return Ok(());
    }

    let account_name = default_payg_account_name(provider_id, &balance.currency);
    conn.execute(
        r#"
        INSERT INTO payg_accounts (
            account_id, provider_id, account_name, enabled,
            manual_balance_micro_usd, balance_anchor_ms, monthly_budget_micro_usd,
            is_auto, user_dismissed, updated_at_ms
        ) VALUES (?1, ?2, ?3, 1, NULL, NULL, NULL, 1, 0, ?4)
        ON CONFLICT(account_id) DO UPDATE SET
            account_name = excluded.account_name,
            updated_at_ms = excluded.updated_at_ms
        WHERE payg_accounts.user_dismissed = 0 AND payg_accounts.is_auto = 1
        "#,
        params![auto_id, provider_id, account_name, balance.fetched_at_ms],
    )?;
    Ok(())
}

pub(crate) type OwnPaygAccountRow = (PaygAccountStatus, Option<String>, Option<i64>);

/// Own PAYG accounts of this device with their local `account_key` and `cycle_reset_ms`
/// (before borrowing any shared reading).
/// When `local_spend_only` is `true` (sync export), `today_cost_micro_usd` and `month_cost_micro_usd`
/// count only `local_device.device_id` so foreign-account rollups are never exported as this device's spend.
pub(crate) fn query_own_payg_accounts_conn(
    conn: &Connection,
    now_ms: i64,
    tz_offset_minutes: i32,
    local_spend_only: bool,
    sync_missing_auto: bool,
) -> CoreResult<Vec<OwnPaygAccountRow>> {
    let local_device_id = query_local_device(conn)?.device_id;
    let balances = {
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT provider_id, currency, total_balance_micro, granted_balance_micro,
                   topped_up_balance_micro, daily_quota_used_micro, daily_quota_limit_micro,
                   fetched_at_ms, account_key, cycle_reset_ms
            FROM provider_balances
            WHERE UPPER(currency) NOT IN ('QUOTA', 'CREDITS_NONE')
            ORDER BY provider_id ASC
            "#,
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                ProviderBalanceSnapshot {
                    provider_id: row.get(0)?,
                    currency: row.get(1)?,
                    total_balance_micro: row.get(2)?,
                    granted_balance_micro: row.get(3)?,
                    topped_up_balance_micro: row.get(4)?,
                    daily_quota_used_micro: row.get(5)?,
                    daily_quota_limit_micro: row.get(6)?,
                    fetched_at_ms: row.get(7)?,
                },
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<i64>>(9)?,
            ))
        })?;
        let raw_rows: Vec<(ProviderBalanceSnapshot, Option<String>, Option<i64>)> =
            rows.collect::<rusqlite::Result<_>>()?;
        let mut map: HashMap<String, (ProviderBalanceSnapshot, Option<String>, Option<i64>)> =
            HashMap::new();
        for (bal, account_key, cycle_reset_ms) in raw_rows {
            if account_key.is_none()
                && is_matched_by_cycle(&bal.provider_id)
                && unkeyed_balance_conflicts_with_newer_cycle_conn(
                    conn,
                    &bal.provider_id,
                    bal.fetched_at_ms,
                    cycle_reset_ms,
                )?
            {
                continue;
            }
            if sync_missing_auto {
                sync_auto_payg_for_balance_conn(conn, &bal)?;
            }
            map.insert(
                bal.provider_id.to_ascii_lowercase(),
                (bal, account_key, cycle_reset_ms),
            );
        }
        map
    };

    let accounts = {
        let mut stmt = conn.prepare_cached(
            r#"
            SELECT account_id, provider_id, account_name, enabled,
                   manual_balance_micro_usd, balance_anchor_ms, monthly_budget_micro_usd,
                   is_auto, updated_at_ms
            FROM payg_accounts
            WHERE user_dismissed = 0
            ORDER BY enabled DESC, provider_id ASC, updated_at_ms DESC
            "#,
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(PaygAccount {
                account_id: row.get(0)?,
                provider_id: row.get(1)?,
                account_name: row.get(2)?,
                enabled: row.get::<_, i64>(3)? != 0,
                manual_balance_micro_usd: row.get(4)?,
                balance_anchor_ms: row.get(5)?,
                monthly_budget_micro_usd: row.get(6)?,
                is_auto: row.get::<_, i64>(7)? != 0,
                updated_at_ms: row.get(8)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let mut accounts_per_provider: HashMap<String, usize> = HashMap::new();
    for acc in &accounts {
        *accounts_per_provider
            .entry(acc.provider_id.to_ascii_lowercase())
            .or_default() += 1;
    }

    let (today_start_ms, month_start_ms) =
        crate::analytics::local_day_bounds_ms(now_ms, tz_offset_minutes);
    let today_bucket_start = today_start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let month_bucket_start = month_start_ms.div_euclid(HOUR_MS) * HOUR_MS;

    let mut local_today_costs: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            r#"
            SELECT LOWER(provider_id), COALESCE(SUM(estimated_cost_micro_usd), 0)
            FROM usage_hourly_rollups
            WHERE device_id = ?1 AND bucket_start_ms >= ?2 AND bucket_start_ms <= ?3
            GROUP BY LOWER(provider_id)
            "#,
        )?;
        let rows = stmt.query_map(params![local_device_id, today_bucket_start, now_ms], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (pid, cost) = row?;
            local_today_costs.insert(pid, cost);
        }
    }

    let mut local_month_costs: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            r#"
            SELECT LOWER(provider_id), COALESCE(SUM(estimated_cost_micro_usd), 0)
            FROM usage_hourly_rollups
            WHERE device_id = ?1 AND bucket_start_ms >= ?2 AND bucket_start_ms <= ?3
            GROUP BY LOWER(provider_id)
            "#,
        )?;
        let rows = stmt.query_map(params![local_device_id, month_bucket_start, now_ms], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (pid, cost) = row?;
            local_month_costs.insert(pid, cost);
        }
    }

    let has_raw_events: bool =
        conn.query_row("SELECT EXISTS(SELECT 1 FROM usage_events LIMIT 1)", [], |r| {
            r.get(0)
        })?;

    let (all_today_costs, all_month_costs) = if !local_spend_only && !has_raw_events {
        let mut t_map: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                r#"
                SELECT LOWER(provider_id), COALESCE(SUM(estimated_cost_micro_usd), 0)
                FROM usage_hourly_rollups
                WHERE bucket_start_ms >= ?1 AND bucket_start_ms <= ?2
                GROUP BY LOWER(provider_id)
                "#,
            )?;
            let rows = stmt.query_map(params![today_bucket_start, now_ms], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (pid, cost) = row?;
                t_map.insert(pid, cost);
            }
        }
        let mut m_map: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                r#"
                SELECT LOWER(provider_id), COALESCE(SUM(estimated_cost_micro_usd), 0)
                FROM usage_hourly_rollups
                WHERE bucket_start_ms >= ?1 AND bucket_start_ms <= ?2
                GROUP BY LOWER(provider_id)
                "#,
            )?;
            let rows = stmt.query_map(params![month_bucket_start, now_ms], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (pid, cost) = row?;
                m_map.insert(pid, cost);
            }
        }
        (t_map, m_map)
    } else {
        (HashMap::new(), HashMap::new())
    };

    let mut statuses = Vec::with_capacity(accounts.len());
    for account in accounts {
        let key = account.provider_id.to_ascii_lowercase();
        let single_provider_row = accounts_per_provider.get(&key).copied().unwrap_or(0) == 1;
        let (official_balance, account_key, cycle_reset_ms) = if single_provider_row {
            match balances.get(&key) {
                Some((bal, k, c)) => (Some(bal.clone()), k.clone(), *c),
                None => (None, None, None),
            }
        } else {
            (None, None, None)
        };

        let use_mobile_provider_rollup =
            !local_spend_only && !has_raw_events && official_balance.is_none();
        let today_cost_micro_usd = if use_mobile_provider_rollup {
            *all_today_costs.get(&key).unwrap_or(&0)
        } else {
            *local_today_costs.get(&key).unwrap_or(&0)
        };
        let month_cost_micro_usd = if use_mobile_provider_rollup {
            *all_month_costs.get(&key).unwrap_or(&0)
        } else {
            *local_month_costs.get(&key).unwrap_or(&0)
        };

        let remaining_manual_balance_micro_usd =
            if let Some(initial) = account.manual_balance_micro_usd {
                let anchor = account.balance_anchor_ms.unwrap_or(0);
                let spent_since: i64 = if has_raw_events {
                    conn.query_row(
                        r#"
                        SELECT COALESCE(SUM(estimated_cost_micro_usd), 0)
                        FROM usage_events
                        WHERE LOWER(provider_id) = ?1 AND timestamp_ms >= ?2 AND timestamp_ms <= ?3
                        "#,
                        params![key, anchor, now_ms],
                        |r| r.get(0),
                    )?
                } else {
                    let aligned_anchor = anchor.div_euclid(HOUR_MS) * HOUR_MS;
                    conn.query_row(
                        r#"
                        SELECT COALESCE(SUM(estimated_cost_micro_usd), 0)
                        FROM usage_hourly_rollups
                        WHERE LOWER(provider_id) = ?1 AND bucket_start_ms >= ?2 AND bucket_start_ms <= ?3
                        "#,
                        params![key, aligned_anchor, now_ms],
                        |r| r.get(0),
                    )?
                };
                Some(initial - spent_since)
            } else {
                None
            };

        let budget_used_percent = account
            .monthly_budget_micro_usd
            .filter(|&budget| budget > 0)
            .map(|budget| (month_cost_micro_usd as f64 / budget as f64) * 100.0);

        statuses.push((
            PaygAccountStatus {
                account,
                official_balance,
                remaining_manual_balance_micro_usd,
                today_cost_micro_usd,
                month_cost_micro_usd,
                budget_used_percent,
                shared_devices: Vec::new(),
                shared_device_ids: Vec::new(),
            },
            account_key,
            cycle_reset_ms,
        ));
    }

    Ok(statuses)
}

pub(crate) fn load_window_samples_map_for_plans(
    conn: &Connection,
    plans: &[SubscriptionPlan],
    observed: &[ObservedRateLimitWindow],
    now_ms: i64,
) -> CoreResult<HashMap<String, Vec<WindowUsageSample>>> {
    if plans.is_empty() {
        return Ok(HashMap::new());
    }

    let max_lookback_ms = 31 * DAY_MS;
    let mut lookback_by_provider: HashMap<String, i64> = HashMap::new();

    for plan in plans {
        let entry = lookback_by_provider
            .entry(plan.provider_id.clone())
            .or_insert(HOUR_MS);
        for rule in &plan.windows {
            if crate::subscription::has_authoritative_observed_snapshot(
                &plan.provider_id,
                rule,
                observed,
                now_ms,
            ) {
                continue;
            }
            let duration_ms = rule.duration_hours.max(1) * HOUR_MS;
            let rule_lookback = if rule.rolling {
                duration_ms
            } else {
                let window_start = now_ms.div_euclid(duration_ms) * duration_ms;
                now_ms.saturating_sub(window_start).max(HOUR_MS)
            };
            *entry = (*entry).max(rule_lookback.min(max_lookback_ms));
        }
    }

    let mut stmt = conn.prepare_cached(
        r#"
        SELECT timestamp_ms, estimated_cost_micro_usd,
               (input_tokens + output_tokens + cache_read_tokens + cache_write_tokens + reasoning_tokens) AS total_tokens
        FROM usage_events
        WHERE provider_id = ?1 AND timestamp_ms >= ?2 AND timestamp_ms <= ?3
        "#,
    )?;

    let mut map: HashMap<String, Vec<WindowUsageSample>> =
        HashMap::with_capacity(lookback_by_provider.len());
    for (provider_id, lookback_ms) in lookback_by_provider {
        let lookback_start = now_ms.saturating_sub(lookback_ms);
        let rows = stmt.query_map(params![provider_id, lookback_start, now_ms], |row| {
            Ok(WindowUsageSample {
                timestamp_ms: row.get(0)?,
                cost_micro_usd: row.get(1)?,
                total_tokens: row.get(2)?,
            })
        })?;
        let mut samples = Vec::new();
        for row in rows {
            samples.push(row?);
        }
        if !samples.is_empty() {
            map.insert(provider_id, samples);
        }
    }
    Ok(map)
}
