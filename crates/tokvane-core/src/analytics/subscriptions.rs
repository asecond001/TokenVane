//! Subscription window evaluation against observed and local spend.

use super::*;

impl Storage {
    pub fn query_subscriptions(&self, now_ms: i64) -> CoreResult<Vec<SubscriptionPlanStatus>> {
        let tz_offset_minutes = Local::now().offset().local_minus_utc() / 60;
        self.query_subscriptions_with_tz(now_ms, tz_offset_minutes)
    }

    pub fn query_subscriptions_with_tz(
        &self,
        now_ms: i64,
        tz_offset_minutes: i32,
    ) -> CoreResult<Vec<SubscriptionPlanStatus>> {
        self.with_read_conn(|conn| {
            let plans = load_subscription_plans(conn)?;
            let observed = load_observed_rate_limits(conn)?;
            evaluate_subscriptions_with_spend(conn, plans, &observed, now_ms, tz_offset_minutes, true)
        })
    }

    pub fn query_subscription_templates(
        &self,
        now_ms: i64,
    ) -> CoreResult<Vec<crate::domain::SubscriptionPlanTemplate>> {
        self.with_read_conn(|conn| {
            let observed = load_observed_rate_limits(conn)?;
            let templates = load_subscription_catalog_templates(conn)?;
            // `evaluate_subscription_templates_from_list` filters out `local_estimation` windows,
            // so scanning 31 days of raw `usage_events` here is unnecessary.
            let empty_samples = HashMap::new();
            Ok(evaluate_subscription_templates_from_list(
                templates,
                &empty_samples,
                &observed,
                now_ms,
            ))
        })
    }
}

pub(super) fn is_observed_window_fresh(obs: &ObservedRateLimitWindow, is_secondary: bool, now_ms: i64) -> bool {
    match obs.resets_at_ms {
        Some(reset_ms) if reset_ms > 0 => reset_ms > now_ms,
        _ => {
            let fallback_ms = obs
                .window_minutes
                .map(|m| m.max(1) * 60_000)
                .unwrap_or_else(|| if is_secondary { 7 * DAY_MS } else { 5 * HOUR_MS });
            now_ms.saturating_sub(obs.observed_at_ms) < fallback_ms
        }
    }
}

pub(super) fn fallback_observed_window_status(
    observed: &[ObservedRateLimitWindow],
    provider_id: &str,
    now_ms: i64,
) -> (Option<String>, Option<f64>) {
    let mut best_primary: Option<(i64, f64)> = None;
    let mut best_secondary: Option<(i64, f64)> = None;

    for obs in observed {
        if !obs.provider_id.eq_ignore_ascii_case(provider_id) {
            continue;
        }
        let name = obs.window_name.to_ascii_lowercase();
        let is_secondary = obs.window_minutes.is_some_and(|m| m >= 1_440)
            || name.contains("secondary")
            || name.contains("7d");
        if !is_observed_window_fresh(obs, is_secondary, now_ms) {
            continue;
        }
        let pct = if obs.used_percent.is_finite() {
            obs.used_percent.clamp(0.0, 100.0)
        } else {
            continue;
        };
        if is_secondary {
            if best_secondary.is_none_or(|(ts, _)| obs.observed_at_ms >= ts) {
                best_secondary = Some((obs.observed_at_ms, pct));
            }
        } else if best_primary.is_none_or(|(ts, _)| obs.observed_at_ms >= ts) {
            best_primary = Some((obs.observed_at_ms, pct));
        }
    }

    if let Some((_, pct)) = best_primary {
        (Some("5h 官方限额".to_string()), Some(pct))
    } else if let Some((_, pct)) = best_secondary {
        (Some("7d 官方限额".to_string()), Some(pct))
    } else {
        (None, None)
    }
}

/// Match the usage page's unbound providers without reintroducing paused or removed plans.
pub(super) fn unbound_tray_quotas(
    conn: &Connection,
    plans: &[SubscriptionPlan],
    observed: &[ObservedRateLimitWindow],
    now_ms: i64,
) -> CoreResult<BTreeMap<String, Vec<crate::domain::SubscriptionWindowStatus>>> {
    let mut providers: BTreeSet<_> = observed
        .iter()
        .map(|obs| obs.provider_id.to_ascii_lowercase())
        .collect();
    for plan in plans.iter().filter(|p| p.is_user_configured) {
        providers.remove(&plan.provider_id.to_ascii_lowercase());
    }
    let mut result = BTreeMap::new();
    if providers.is_empty() {
        return Ok(result);
    }
    // Dismissed auto plans are no longer marked as user-configured.
    let mut stmt = conn.prepare_cached(
        "SELECT provider_id FROM subscription_plans WHERE user_dismissed = 1",
    )?;
    for row in stmt.query_map([], |row| row.get::<_, String>(0))? {
        providers.remove(&row?.to_ascii_lowercase());
    }
    for provider in providers {
        let mut windows = Vec::new();
        crate::subscription::append_unmatched_authoritative_windows(
            &provider, &mut windows, &[], observed, now_ms,
        );
        if !windows.is_empty() {
            windows.sort_by_key(|w| w.duration_hours);
            result.insert(provider, windows);
        }
    }
    Ok(result)
}

pub(super) fn evaluate_subscriptions_with_spend(
    conn: &Connection,
    plans: Vec<SubscriptionPlan>,
    observed: &[ObservedRateLimitWindow],
    now_ms: i64,
    tz_offset_minutes: i32,
    include_disabled: bool,
) -> CoreResult<Vec<SubscriptionPlanStatus>> {
    let filtered_plans: Vec<SubscriptionPlan> = plans
        .into_iter()
        .filter(|p| p.is_user_configured && (include_disabled || p.enabled))
        .collect();
    if filtered_plans.is_empty() {
        return Ok(Vec::new());
    }

    let samples_map = load_window_samples_map_for_plans(conn, &filtered_plans, observed, now_ms)?;
    let (today_start_ms, month_start_ms) = local_day_bounds_ms(now_ms, tz_offset_minutes);
    let week_start_ms = now_ms.saturating_sub(7 * DAY_MS);

    let first_provider = filtered_plans[0].provider_id.as_str();
    let single_provider = if filtered_plans
        .iter()
        .all(|p| p.provider_id.eq_ignore_ascii_case(first_provider))
    {
        Some(first_provider)
    } else {
        None
    };

    let today_aligned = today_start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let week_aligned = week_start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let month_aligned = month_start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let min_aligned = today_aligned.min(week_aligned).min(month_aligned);

    let scope = build_scope_clause(5, single_provider, None);
    let spend_sql = format!(
        r#"
        SELECT
            LOWER(provider_id),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?2 THEN estimated_cost_micro_usd ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?3 THEN estimated_cost_micro_usd ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?4 THEN estimated_cost_micro_usd ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?4 THEN input_tokens + output_tokens + cache_read_tokens + cache_write_tokens + reasoning_tokens ELSE 0 END), 0)
        FROM usage_hourly_rollups
        WHERE bucket_start_ms >= ?1 AND bucket_start_ms <= ?5{where_and}
        GROUP BY LOWER(provider_id)
        "#,
        where_and = scope.sql_and
    );
    let mut spend_params: Vec<Value> = Vec::with_capacity(5 + scope.params.len());
    spend_params.push(Value::Integer(min_aligned));
    spend_params.push(Value::Integer(today_aligned));
    spend_params.push(Value::Integer(week_aligned));
    spend_params.push(Value::Integer(month_aligned));
    spend_params.push(Value::Integer(now_ms));
    spend_params.extend_from_slice(&scope.params);

    let mut spend_by_provider: HashMap<String, (i64, i64, i64, i64)> = HashMap::new();
    {
        let mut stmt = conn.prepare_cached(&spend_sql)?;
        let rows = stmt.query_map(params_from_iter(spend_params), |r| {
            Ok((
                r.get::<_, String>(0)?,
                (
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ),
            ))
        })?;
        for row in rows {
            let (pid, vals) = row?;
            spend_by_provider.insert(pid, vals);
        }
    }

    let mut out: Vec<SubscriptionPlanStatus> = Vec::with_capacity(filtered_plans.len());

    for plan in filtered_plans {
        let samples = samples_map
            .get(&plan.provider_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut status = evaluate_subscription_plan(&plan, samples, observed, now_ms);

        let spend_key = plan.provider_id.to_ascii_lowercase();
        let (today_cost, week_cost, month_cost, month_tokens) = spend_by_provider
            .get(&spend_key)
            .copied()
            .unwrap_or((0, 0, 0, 0));

        status.today_cost_micro_usd = today_cost;
        status.week_cost_micro_usd = week_cost;
        status.month_cost_micro_usd = month_cost;
        status.month_tokens = month_tokens;
        out.push(status);
    }
    apply_shared_account_readings(conn, &mut out, now_ms)?;

    Ok(out)
}
