//! Today overview, live sessions, model speed pulse and tray summary.

use super::*;

impl Storage {
    pub fn query_overview(&self, filter: &AnalyticsFilter, now_ms: i64) -> CoreResult<OverviewReport> {
        self.query_overview_inner(filter, now_ms, false)
    }

    fn query_overview_inner(
        &self,
        filter: &AnalyticsFilter,
        now_ms: i64,
        mobile_rollup_speeds: bool,
    ) -> CoreResult<OverviewReport> {
        self.with_read_conn(|conn| {
            let provider = normalized_optional_filter(&filter.provider_id);
            let device_id = normalized_optional_filter(&filter.device_id);
            let (eff_start_ms, eff_end_ms) =
                resolve_effective_window(conn, filter, provider, device_id, now_ms)?;
            let current = query_period_totals(conn, eff_start_ms, eff_end_ms, provider, device_id)?;

            let span = inclusive_window_span(eff_start_ms, eff_end_ms);
            let (tokens_delta_pct, cost_delta_pct, cache_delta_pct, tps_delta_pct) =
                if filter.all_time {
                    (None, None, None, None)
                } else {
                    let prev_start = eff_start_ms.saturating_sub(span);
                    let prev_end = eff_start_ms.saturating_sub(1);
                    let previous =
                        query_period_totals(conn, prev_start, prev_end, provider, device_id)?;
                    (
                        pct_change(current.total_tokens() as f64, previous.total_tokens() as f64),
                        pct_change(current.cost_micro_usd as f64, previous.cost_micro_usd as f64),
                        pct_change(current.cache_hit_ratio(), previous.cache_hit_ratio()),
                        pct_change(current.avg_tps(), previous.avg_tps()),
                    )
                };

            // Choose hourly series when range <= 48 hours, otherwise daily series.
            // Query (bucket_start_ms, provider_id) once and derive both `series` and `provider_series`.
            let use_hourly = span <= 48 * HOUR_MS;
            let (table_name, bucket_size, series_granularity) = if use_hourly {
                ("usage_hourly_rollups", HOUR_MS, "hourly".to_string())
            } else {
                ("usage_daily_rollups", DAY_MS, "daily".to_string())
            };
            let aligned_start = eff_start_ms.div_euclid(bucket_size) * bucket_size;
            let scope = build_scope_clause(2, provider, device_id);
            let series_bound = bound_range_params(aligned_start, eff_end_ms, &scope.params);

            let combined_series_sql = format!(
                r#"
                SELECT bucket_start_ms, provider_id,
                       SUM(input_tokens), SUM(output_tokens),
                       SUM(cache_read_tokens), SUM(cache_write_tokens),
                       SUM(reasoning_tokens), SUM(estimated_cost_micro_usd),
                       SUM(request_count)
                FROM {table_name}
                WHERE bucket_start_ms >= ?1 AND bucket_start_ms <= ?2{where_and}
                GROUP BY bucket_start_ms, provider_id
                ORDER BY bucket_start_ms ASC
                "#,
                where_and = scope.sql_and
            );

            let mut total_by_bucket: BTreeMap<i64, TimeBucketPoint> = BTreeMap::new();
            let mut prov_buckets: BTreeMap<String, BTreeMap<i64, (i64, i64, i64)>> =
                BTreeMap::new();
            {
                let mut stmt = conn.prepare_cached(&combined_series_sql)?;
                let rows = stmt.query_map(params_from_iter(series_bound), |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, i64>(8)?,
                    ))
                })?;
                for row in rows {
                    let (b, pid, inp, out, cr, cw, reas, cost, req) = row?;
                    let pt = total_by_bucket.entry(b).or_insert(TimeBucketPoint {
                        bucket_start_ms: b,
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        reasoning_tokens: 0,
                        cost_micro_usd: 0,
                        requests: 0,
                    });
                    pt.input_tokens += inp;
                    pt.output_tokens += out;
                    pt.cache_read_tokens += cr;
                    pt.cache_write_tokens += cw;
                    pt.reasoning_tokens += reas;
                    pt.cost_micro_usd += cost;
                    pt.requests += req;

                    let tok = inp + out + cr + cw + reas;
                    prov_buckets.entry(pid).or_default().insert(b, (tok, cost, req));
                }
            }

            let mut series: Vec<TimeBucketPoint> = total_by_bucket.into_values().collect();
            if !series.is_empty() {
                let aligned_end = eff_end_ms.div_euclid(bucket_size) * bucket_size;
                let first_bucket = series[0].bucket_start_ms;
                let last_bucket = series
                    .last()
                    .map(|p| p.bucket_start_ms)
                    .unwrap_or(first_bucket);
                let (fill_start, fill_end) = if !filter.all_time {
                    (aligned_start.min(first_bucket), aligned_end.max(last_bucket))
                } else {
                    (first_bucket, last_bucket)
                };
                let bucket_span = (fill_end - fill_start).div_euclid(bucket_size);
                if (0..=366).contains(&bucket_span) {
                    let existing: HashMap<i64, TimeBucketPoint> =
                        series.into_iter().map(|p| (p.bucket_start_ms, p)).collect();
                    let mut filled = Vec::with_capacity((bucket_span + 1) as usize);
                    let mut cursor_b = fill_start;
                    while cursor_b <= fill_end {
                        if let Some(pt) = existing.get(&cursor_b) {
                            filled.push(pt.clone());
                        } else {
                            filled.push(TimeBucketPoint {
                                bucket_start_ms: cursor_b,
                                input_tokens: 0,
                                output_tokens: 0,
                                cache_read_tokens: 0,
                                cache_write_tokens: 0,
                                reasoning_tokens: 0,
                                cost_micro_usd: 0,
                                requests: 0,
                            });
                        }
                        cursor_b = cursor_b.saturating_add(bucket_size);
                    }
                    series = filled;
                }
            }

            let aligned_buckets: Vec<i64> = series.iter().map(|p| p.bucket_start_ms).collect();
            let mut provider_series: Vec<TrendSeries> = prov_buckets
                .into_iter()
                .map(|(pid, bucket_map)| {
                    let mut total_tokens = 0i64;
                    let mut total_cost = 0i64;
                    let points = aligned_buckets
                        .iter()
                        .map(|&b| {
                            let (t, c, r) = bucket_map.get(&b).copied().unwrap_or((0, 0, 0));
                            total_tokens += t;
                            total_cost += c;
                            TrendPoint {
                                bucket_start_ms: b,
                                tokens: t,
                                cost_micro_usd: c,
                                requests: r,
                                cache_hit_ratio: 0.0,
                            }
                        })
                        .collect();
                    TrendSeries {
                        label: format_dimension_label(StackDimension::Provider, &pid),
                        provider_id: Some(pid.clone()),
                        key: pid,
                        total_tokens,
                        total_cost_micro_usd: total_cost,
                        points,
                    }
                })
                .filter(|s| s.total_tokens > 0)
                .collect();
            provider_series.sort_by(|a, b| {
                b.total_tokens
                    .cmp(&a.total_tokens)
                    .then_with(|| a.key.cmp(&b.key))
            });

            // Build today hourly pulse + today totals/by-provider/shares in one scan of today's hourly rollups.
            let (today_start_ms, month_start_ms) =
                local_day_bounds_ms(now_ms, filter.tz_offset_minutes);
            // Today is still running, so compare it with yesterday up to the same time of day.
            let (yesterday_tokens, yesterday_cost) = query_usage_until(
                conn,
                today_start_ms.saturating_sub(DAY_MS),
                now_ms.saturating_sub(DAY_MS),
                provider,
                device_id,
            )?;

            let today_day_end_ms = today_start_ms.saturating_add(24 * HOUR_MS - 1);
            let today_hourly_rows =
                fetch_hourly_rows(conn, today_start_ms, today_day_end_ms.max(now_ms), provider, device_id)?;
            let mut today_hourly_pulse: Vec<TimeBucketPoint> = (0..24)
                .map(|hour_idx| TimeBucketPoint {
                    bucket_start_ms: today_start_ms.saturating_add(hour_idx * HOUR_MS),
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    reasoning_tokens: 0,
                    cost_micro_usd: 0,
                    requests: 0,
                })
                .collect();
            let mut today_prov_hourly: BTreeMap<String, [(i64, i64, i64); 24]> = BTreeMap::new();
            let mut today_model_hourly: BTreeMap<String, [(i64, i64, i64); 24]> = BTreeMap::new();
            let mut today_model_provider_tokens: HashMap<String, HashMap<String, i64>> =
                HashMap::new();
            let mut today_totals = PeriodTotals::default();
            let mut today_by_provider: HashMap<String, PeriodTotals> = HashMap::new();
            let mut today_share_by_provider: HashMap<String, (i64, i64)> = HashMap::new();
            let mut today_share_by_model: HashMap<String, (i64, i64)> = HashMap::new();

            for r in today_hourly_rows {
                let tokens = r.total_tokens();
                if r.bucket_start_ms <= now_ms {
                    today_totals.requests += r.requests;
                    today_totals.observable_steps += r.observable_steps;
                    today_totals.input += r.input_tokens;
                    today_totals.output += r.output_tokens;
                    today_totals.cache_read += r.cache_read_tokens;
                    today_totals.cache_write += r.cache_write_tokens;
                    today_totals.reasoning += r.reasoning_tokens;
                    today_totals.cost_micro_usd += r.cost_micro_usd;
                    today_totals.cache_saved_micro_usd += r.cache_saved_micro_usd;

                    let pid_lower = r.provider_id.to_ascii_lowercase();
                    let p_tot = today_by_provider.entry(pid_lower).or_default();
                    p_tot.requests += r.requests;
                    p_tot.observable_steps += r.observable_steps;
                    p_tot.input += r.input_tokens;
                    p_tot.output += r.output_tokens;
                    p_tot.cache_read += r.cache_read_tokens;
                    p_tot.cache_write += r.cache_write_tokens;
                    p_tot.reasoning += r.reasoning_tokens;
                    p_tot.cost_micro_usd += r.cost_micro_usd;
                    p_tot.cache_saved_micro_usd += r.cache_saved_micro_usd;

                    let ps = today_share_by_provider
                        .entry(r.provider_id.clone())
                        .or_default();
                    ps.0 += tokens;
                    ps.1 += r.cost_micro_usd;

                    let ms = today_share_by_model
                        .entry(r.model_id.clone())
                        .or_default();
                    ms.0 += tokens;
                    ms.1 += r.cost_micro_usd;
                }

                if r.bucket_start_ms >= today_start_ms && r.bucket_start_ms <= today_day_end_ms {
                    let idx = ((r.bucket_start_ms - today_start_ms) / HOUR_MS) as usize;
                    if let Some(pt) = today_hourly_pulse.get_mut(idx) {
                        pt.input_tokens += r.input_tokens;
                        pt.output_tokens += r.output_tokens;
                        pt.cache_read_tokens += r.cache_read_tokens;
                        pt.cache_write_tokens += r.cache_write_tokens;
                        pt.reasoning_tokens += r.reasoning_tokens;
                        pt.cost_micro_usd += r.cost_micro_usd;
                        pt.requests += r.requests;

                        let prov_slot =
                            &mut today_prov_hourly.entry(r.provider_id.clone()).or_default()[idx];
                        prov_slot.0 += tokens;
                        prov_slot.1 += r.cost_micro_usd;
                        prov_slot.2 += r.requests;

                        *today_model_provider_tokens
                            .entry(r.model_id.clone())
                            .or_default()
                            .entry(r.provider_id.clone())
                            .or_default() += tokens;

                        let model_slot =
                            &mut today_model_hourly.entry(r.model_id).or_default()[idx];
                        model_slot.0 += tokens;
                        model_slot.1 += r.cost_micro_usd;
                        model_slot.2 += r.requests;
                    }
                }
            }
            let today_tokens_delta_pct = pct_change(
                today_totals.total_tokens() as f64,
                yesterday_tokens,
            );
            let today_cost_delta_pct = pct_change(
                today_totals.cost_micro_usd as f64,
                yesterday_cost,
            );
            let today_hourly_provider_series = build_today_hourly_series(
                StackDimension::Provider,
                today_start_ms,
                today_prov_hourly,
                None,
            );
            let today_hourly_model_series = build_today_hourly_series(
                StackDimension::Model,
                today_start_ms,
                today_model_hourly,
                Some(&today_model_provider_tokens),
            );

            let plans = load_subscription_plans(conn)?;
            let observed = load_observed_rate_limits(conn)?;
            let active_plans: Vec<SubscriptionPlan> = plans
                .iter()
                .filter(|p| {
                    p.enabled
                        && p.is_user_configured
                        && provider.is_none_or(|filter_pid| p.provider_id.eq_ignore_ascii_case(filter_pid))
                })
                .cloned()
                .collect();
            let samples_map =
                load_window_samples_map_for_plans(conn, &active_plans, &observed, now_ms)?;

            // Evaluate all active plans once and batch-apply shared account readings (avoids N+1 queries).
            let mut active_evals: Vec<SubscriptionPlanStatus> = active_plans
                .iter()
                .map(|plan| {
                    let samples = samples_map
                        .get(&plan.provider_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    evaluate_subscription_plan(plan, samples, &observed, now_ms)
                })
                .collect();
            if !active_evals.is_empty() {
                apply_shared_account_readings(conn, &mut active_evals, now_ms)?;
                append_reset_codex_windows(
                    &mut active_evals,
                    &observed,
                    &load_vanished_windows(conn)?,
                    now_ms,
                );
            }
            let mut quota_by_provider: HashMap<String, ProviderQuota> = HashMap::new();
            for eval in &active_evals {
                if let Some(quota) = ProviderQuota::from_windows(&eval.windows) {
                    quota_by_provider
                        .entry(eval.plan.provider_id.to_ascii_lowercase())
                        .or_insert(quota);
                }
            }

            let period_by_provider =
                query_period_totals_by_provider(conn, eff_start_ms, eff_end_ms, provider, device_id)?;
            let month_by_provider =
                query_period_totals_by_provider(conn, month_start_ms, now_ms, provider, device_id)?;

            let mut prov_rows = Vec::new();
            let mut seen_providers: HashSet<String> = HashSet::new();
            let mut cfg_stmt = conn.prepare_cached(
                "SELECT provider_id, enabled, last_sync_at_ms, last_error FROM provider_configs ORDER BY provider_id ASC",
            )?;
            let cfg_rows = cfg_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;

            let mut provider_entries: Vec<(String, bool, Option<i64>, Option<String>)> = Vec::new();
            for cfg in cfg_rows {
                let item = cfg?;
                seen_providers.insert(item.0.to_ascii_lowercase());
                provider_entries.push(item);
            }

            // Include any custom or dynamically synced providers present in rollups.
            // Scan the compact daily rollup table (indexed by provider_id) rather than all hourly rows.
            let mut extra_stmt = conn.prepare_cached(
                "SELECT DISTINCT provider_id FROM usage_daily_rollups ORDER BY provider_id ASC",
            )?;
            let extra_rows = extra_stmt.query_map([], |r| r.get::<_, String>(0))?;
            for extra in extra_rows {
                let pid = extra?;
                if seen_providers.insert(pid.to_ascii_lowercase()) {
                    provider_entries.push((pid, true, None, None));
                }
            }

            // Quotas other devices reported, one entry per account; loaded only when needed.
            let mut remote_accounts: Option<Vec<Vec<RemoteSubscriptionSnapshot>>> = None;

            for (pid, enabled, last_sync_at_ms, last_error) in provider_entries {
                if let Some(filter_pid) = provider {
                    if !pid.eq_ignore_ascii_case(filter_pid) {
                        continue;
                    }
                }
                let pid_lower = pid.to_ascii_lowercase();
                let period_t = period_by_provider.get(&pid_lower);
                let today_t = today_by_provider.get(&pid_lower);
                let month_t = month_by_provider.get(&pid_lower);

                let mut quota = quota_by_provider
                    .remove(&pid_lower)
                    .or_else(|| observed_provider_quota(&observed, &pid, now_ms));
                if quota.is_none() {
                    let accounts = match remote_accounts.as_ref() {
                        Some(loaded) => loaded,
                        None => remote_accounts.insert(load_remote_accounts(conn, device_id, now_ms)?),
                    };
                    quota = remote_provider_quota(accounts, &pid);
                }
                let (active, quota_windows) =
                    quota.map_or((None, Vec::new()), |q| (Some(q.active), q.windows));
                let (active_window_label, active_window_used_percent) =
                    active.map_or((None, None), |w| (Some(w.label), Some(w.used_percent)));

                prov_rows.push(ProviderSummaryRow {
                    provider_id: pid,
                    enabled,
                    period_tokens: period_t.map_or(0, |t| t.total_tokens()),
                    period_cost_micro_usd: period_t.map_or(0, |t| t.cost_micro_usd),
                    today_tokens: today_t.map_or(0, |t| t.total_tokens()),
                    today_cost_micro_usd: today_t.map_or(0, |t| t.cost_micro_usd),
                    month_tokens: month_t.map_or(0, |t| t.total_tokens()),
                    month_cost_micro_usd: month_t.map_or(0, |t| t.cost_micro_usd),
                    cache_hit_ratio: period_t.map_or(0.0, |t| t.cache_hit_ratio()),
                    observable_steps: period_t.map_or(0, |t| t.observable_steps),
                    active_window_label,
                    active_window_used_percent,
                    quota_windows,
                    last_sync_at_ms,
                    last_error,
                });
            }

            let today_tot_tokens = today_totals.total_tokens();
            let today_tot_cost = today_totals.cost_micro_usd;
            let mut provider_shares: Vec<UsageShareItem> = today_share_by_provider
                .into_iter()
                .filter(|(_, (tok, cost))| *tok > 0 || *cost > 0)
                .map(|(pid, (tokens, cost_micro_usd))| UsageShareItem {
                    label: provider_ids::display_name(&pid).to_string(),
                    key: pid,
                    tokens,
                    token_share_percent: pct_share(tokens, today_tot_tokens),
                    cost_micro_usd,
                    cost_share_percent: pct_share(cost_micro_usd, today_tot_cost),
                })
                .collect();
            provider_shares.sort_by(|a, b| {
                b.tokens
                    .cmp(&a.tokens)
                    .then_with(|| b.cost_micro_usd.cmp(&a.cost_micro_usd))
                    .then_with(|| a.key.cmp(&b.key))
            });

            let mut top_model_shares: Vec<UsageShareItem> = today_share_by_model
                .into_iter()
                .filter(|(_, (tok, cost))| *tok > 0 || *cost > 0)
                .map(|(model_id, (tokens, cost_micro_usd))| UsageShareItem {
                    label: model_id.clone(),
                    key: model_id,
                    tokens,
                    token_share_percent: pct_share(tokens, today_tot_tokens),
                    cost_micro_usd,
                    cost_share_percent: pct_share(cost_micro_usd, today_tot_cost),
                })
                .collect();
            top_model_shares.sort_by(|a, b| {
                b.tokens
                    .cmp(&a.tokens)
                    .then_with(|| b.cost_micro_usd.cmp(&a.cost_micro_usd))
                    .then_with(|| a.key.cmp(&b.key))
            });
            top_model_shares.truncate(3);

            let active_sessions =
                query_active_work(conn, now_ms, today_start_ms, provider, device_id, 8)?;
            let (latest_output_tps, live_model_speeds) = if mobile_rollup_speeds {
                let live = query_recent_rollup_live_speeds(conn, now_ms, provider, device_id)?;
                let tps = if live.is_empty() {
                    let has_live_active_tps = active_sessions.iter().any(|s| {
                        s.activity_state == "active"
                            && s.latest_output_tps
                                .is_some_and(|v| v.is_finite() && v > 0.0)
                    });
                    let fallback_latest = if has_live_active_tps {
                        None
                    } else {
                        query_latest_tps_with_model(conn, eff_start_ms, eff_end_ms, provider, device_id)?
                    };
                    compute_live_model_speeds_and_tps(&active_sessions, fallback_latest).0
                } else {
                    Some(live.iter().map(|s| s.output_tps).sum::<f64>() / live.len() as f64)
                };
                (tps, live)
            } else {
                let has_live_active_tps = active_sessions.iter().any(|s| {
                    s.activity_state == "active"
                        && s.latest_output_tps
                            .is_some_and(|v| v.is_finite() && v > 0.0)
                });
                let fallback_latest = if has_live_active_tps {
                    None
                } else {
                    query_latest_tps_with_model(conn, eff_start_ms, eff_end_ms, provider, device_id)?
                };
                compute_live_model_speeds_and_tps(&active_sessions, fallback_latest)
            };

            Ok(OverviewReport {
                total_tokens: current.total_tokens(),
                total_cost_micro_usd: current.cost_micro_usd,
                today_tokens: today_tot_tokens,
                today_cost_micro_usd: today_tot_cost,
                today_requests: today_totals.requests,
                today_cache_hit_ratio: today_totals.cache_hit_ratio(),
                today_cache_saved_micro_usd: today_totals.cache_saved_micro_usd,
                today_tokens_delta_pct,
                today_cost_delta_pct,
                today_hourly_pulse,
                today_hourly_provider_series,
                today_hourly_model_series,
                cache_hit_ratio: current.cache_hit_ratio(),
                avg_output_tps: current.avg_tps(),
                peak_output_tps: current.max_tps,
                latest_output_tps,
                live_model_speeds,
                total_requests: current.requests,
                observable_steps: current.observable_steps,
                tokens_delta_pct,
                cost_delta_pct,
                cache_delta_pct,
                tps_delta_pct,
                series_granularity,
                series,
                provider_series,
                providers: prov_rows,
                provider_shares,
                top_model_shares,
                active_sessions,
            })
        })
    }

    /// The overview of a device that only displays what others synced. Its live speed follows the
    /// same rule as the mobile widget.
    pub fn query_mobile_overview(
        &self,
        filter: &AnalyticsFilter,
        now_ms: i64,
    ) -> CoreResult<OverviewReport> {
        self.query_overview_inner(filter, now_ms, true)
    }

    pub fn query_tray_summary(&self, now_ms: i64, tz_offset_minutes: i32) -> CoreResult<TraySummary> {
        self.with_read_conn(|conn| {
            let (today_start_ms, _) = local_day_bounds_ms(now_ms, tz_offset_minutes);
            let today_totals = query_period_totals(conn, today_start_ms, now_ms, None, None)?;
            let prefs = load_preferences(conn)?;

            let plans = load_subscription_plans(conn)?;
            let observed = load_observed_rate_limits(conn)?;
            let unbound_quota_windows = unbound_tray_quotas(conn, &plans, &observed, now_ms)?;
            let subscriptions = evaluate_subscriptions_with_spend(
                conn,
                plans,
                &observed,
                now_ms,
                tz_offset_minutes,
                false,
            )?;

            let provider_shares = query_provider_shares(conn, today_start_ms, now_ms, None, None)?;
            let active_sessions = query_active_work(conn, now_ms, today_start_ms, None, None, 8)?;
            let has_live_active_tps = active_sessions.iter().any(|s| {
                s.activity_state == "active"
                    && s.latest_output_tps
                        .is_some_and(|v| v.is_finite() && v > 0.0)
            });
            let fallback_latest = if has_live_active_tps {
                None
            } else {
                query_latest_tps_with_model(conn, today_start_ms, now_ms, None, None)?
            };
            let (latest_output_tps, live_model_speeds) =
                compute_live_model_speeds_and_tps(&active_sessions, fallback_latest);

            let active_providers_count: i64 = conn
                .prepare_cached("SELECT COUNT(*) FROM provider_configs WHERE enabled = 1")?
                .query_row([], |r| r.get(0))?;
            let total_ingested_events = self.total_event_count(conn)?;

            Ok(TraySummary {
                today_tokens: today_totals.total_tokens(),
                today_cost_micro_usd: today_totals.cost_micro_usd,
                today_requests: today_totals.requests,
                latest_output_tps,
                live_model_speeds,
                subscriptions,
                unbound_quota_windows,
                provider_shares,
                active_sessions,
                currency: prefs.currency,
                usd_to_cny_rate: prefs.usd_to_cny_rate,
                active_providers_count: active_providers_count.max(0) as usize,
                total_ingested_events,
            })
        })
    }
}

pub(crate) fn query_latest_tps_with_model(
    conn: &Connection,
    start_ms: i64,
    end_ms: i64,
    provider: Option<&str>,
    device_id: Option<&str>,
) -> CoreResult<Option<(f64, String, String)>> {
    let scope = build_scope_clause(2, provider, device_id);
    let sql = format!(
        r#"
        SELECT output_tps, model_id, provider_id FROM usage_events
        WHERE timestamp_ms >= ?1 AND timestamp_ms <= ?2{where_and}
          AND LOWER(model_id) NOT LIKE '%auto-review%'
          AND LOWER(model_id) NOT LIKE '%auto_review%'
          AND NOT EXISTS (
              SELECT 1 FROM session_titles st
              WHERE st.session_key = usage_events.provider_id || ':' || usage_events.session_id
                AND st.source = 'background'
          )
          AND output_tps IS NOT NULL
          AND output_tps > 0.0
          AND output_tps <= {MAX_VALID_OUTPUT_TPS}
          AND duration_ms IS NOT NULL
          AND duration_ms >= {MIN_VALID_TPS_DURATION_MS}
          AND (output_tokens + reasoning_tokens) >= {MIN_VALID_TPS_OUTPUT_TOKENS}
        ORDER BY timestamp_ms DESC, rowid DESC LIMIT 6
        "#,
        where_and = scope.sql_and
    );
    let bound = bound_range_params(start_ms, end_ms, &scope.params);
    let mut stmt = conn.prepare_cached(&sql)?;
    let recent_rows: Vec<(f64, String, String)> = stmt
        .query_map(params_from_iter(bound), |r| {
            Ok((
                r.get::<_, f64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if let Some((_, latest_model, latest_provider)) = recent_rows.first().cloned() {
        let mut recent_tps: Vec<f64> = recent_rows
            .iter()
            .filter(|(_, m, p)| m == &latest_model && p == &latest_provider)
            .map(|(tps, _, _)| *tps)
            .collect();
        recent_tps.reverse();
        if let Some(smoothed) = compute_ewma_tps(&recent_tps, 0.45) {
            return Ok(Some((smoothed, latest_model, latest_provider)));
        }
    }

    // Pure-rollup devices (e.g. mobile clients) do not hold raw `usage_events`.
    let aligned_start = start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let rollup_sql = format!(
        r#"
        SELECT tps_sum / tps_sample_count AS avg_tps, model_id, provider_id
        FROM usage_hourly_rollups
        WHERE bucket_start_ms >= ?1 AND bucket_start_ms <= ?2{where_and}
          AND LOWER(model_id) NOT LIKE '%auto-review%'
          AND LOWER(model_id) NOT LIKE '%auto_review%'
          AND tps_sample_count > 0
          AND tps_sum > 0.0
        ORDER BY bucket_start_ms DESC, updated_at_ms DESC, rowid DESC
        LIMIT 1
        "#,
        where_and = scope.sql_and
    );
    let rollup_bound = bound_range_params(aligned_start, end_ms, &scope.params);
    match conn.query_row(&rollup_sql, params_from_iter(rollup_bound), |r| {
        Ok((
            r.get::<_, f64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) {
        Ok((v, m, p)) if v.is_finite() && v > 0.0 && v <= MAX_VALID_OUTPUT_TPS => {
            Ok(Some((v, m, p)))
        }
        Ok(_) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(CoreError::from(e)),
    }
}

/// Returns `(latest_output_tps, live_model_speeds)`.
///
/// `live_model_speeds` only ever contains sessions that are *currently active*
/// (last request within `ACTIVE_STATE_WINDOW_MS`), so the live readout drops
/// to empty as soon as generation stops instead of freezing on a stale value.
/// `latest_output_tps` keeps the most recent observed speed as a historical
/// reference (active mean when available, otherwise the latest sample).
pub(super) fn compute_live_model_speeds_and_tps(
    active_sessions: &[ActiveSessionSummary],
    fallback_recent: Option<(f64, String, String)>,
) -> (Option<f64>, Vec<LiveModelSpeed>) {
    let mut grouped_order: Vec<(String, String)> = Vec::new();
    let mut grouped_vals: HashMap<(String, String), Vec<f64>> = HashMap::new();

    for sess in active_sessions {
        if sess.activity_state != "active" {
            continue;
        }
        let Some(tps) = sess.latest_output_tps.filter(|v| v.is_finite() && *v > 0.0) else {
            continue;
        };
        let key = (sess.provider_id.clone(), sess.model_id.clone());
        if !grouped_vals.contains_key(&key) {
            grouped_order.push(key.clone());
        }
        grouped_vals.entry(key).or_default().push(tps);
    }

    let mut items = Vec::with_capacity(grouped_order.len());
    for key in grouped_order {
        if let Some(vals) = grouped_vals.remove(&key) {
            let mean = vals.iter().sum::<f64>() / vals.len() as f64;
            items.push(LiveModelSpeed {
                provider_id: key.0,
                model_id: key.1,
                output_tps: mean,
                activity_state: "active".to_string(),
            });
        }
    }

    if !items.is_empty() {
        let primary_tps = items.iter().map(|i| i.output_tps).sum::<f64>() / items.len() as f64;
        return (Some(primary_tps), items);
    }

    (fallback_recent.map(|(tps, _, _)| tps), Vec::new())
}

/// Remote quota rows grouped by account, or by plan when only one device is looked at.
fn load_remote_accounts(
    conn: &Connection,
    device_id: Option<&str>,
    now_ms: i64,
) -> CoreResult<Vec<Vec<RemoteSubscriptionSnapshot>>> {
    let Some(device_id) = device_id else {
        return Ok(load_synced_account_groups(conn, now_ms)?
            .into_iter()
            .map(|g| g.rows.into_iter().map(|r| r.snapshot).collect())
            .collect());
    };
    let mut by_plan: BTreeMap<String, Vec<RemoteSubscriptionSnapshot>> = BTreeMap::new();
    for row in load_remote_subscription_snapshots(conn)? {
        if row.device_id == device_id && !is_expired(&row, now_ms) {
            by_plan.entry(row.plan_id.clone()).or_default().push(row);
        }
    }
    Ok(by_plan.into_values().collect())
}

/// The account with the most used window stands for the provider. Its own pool comes before
/// Antigravity's Claude / GPT one.
fn remote_provider_quota(
    accounts: &[Vec<RemoteSubscriptionSnapshot>],
    provider_id: &str,
) -> Option<ProviderQuota> {
    let (rows, active) = accounts
        .iter()
        .flat_map(|rows| rows.iter().map(move |row| (rows, row)))
        .filter(|(_, row)| row.provider_id.eq_ignore_ascii_case(provider_id))
        .max_by(|(_, a), (_, b)| {
            is_third_party_pool_window(&b.window_id)
                .cmp(&is_third_party_pool_window(&a.window_id))
                .then_with(|| a.used_percent.total_cmp(&b.used_percent))
        })?;
    let third_party = is_third_party_pool_window(&active.window_id);
    let mut pool: Vec<_> = rows
        .iter()
        .filter(|row| is_third_party_pool_window(&row.window_id) == third_party)
        .collect();
    pool.sort_by_key(|row| (window_hours(&row.window_id), &row.window_id));
    let window = |row: &RemoteSubscriptionSnapshot| ProviderQuotaWindow {
        label: row.window_label.clone(),
        used_percent: row.used_percent,
    };
    Some(ProviderQuota {
        active: window(active),
        windows: pool.into_iter().map(window).collect(),
    })
}

/// Recent live generation speeds for pure-rollup mobile databases (active if updated within 3 minutes).
pub(crate) fn query_recent_rollup_live_speeds(
    conn: &Connection,
    now_ms: i64,
    provider: Option<&str>,
    device_id: Option<&str>,
) -> CoreResult<Vec<LiveModelSpeed>> {
    const MOBILE_ROLLUP_ACTIVE_WINDOW_MS: i64 = 180_000;
    let since_ms = now_ms.saturating_sub(MOBILE_ROLLUP_ACTIVE_WINDOW_MS);
    let scope = build_scope_clause(2, provider, device_id);
    let bound = bound_range_params(since_ms, now_ms, &scope.params);
    let sql = format!(
        r#"
        SELECT provider_id,
               model_id,
               SUM(tps_sum) / SUM(tps_sample_count) AS mean_tps
        FROM usage_hourly_rollups
        WHERE updated_at_ms >= ?1 AND updated_at_ms <= ?2{where_and}
          AND tps_sample_count > 0
          AND tps_sum > 0.0
          AND LOWER(model_id) NOT LIKE '%auto-review%'
          AND LOWER(model_id) NOT LIKE '%auto_review%'
        GROUP BY provider_id, model_id
        ORDER BY MAX(updated_at_ms) DESC, SUM(tps_sample_count) DESC
        LIMIT 6
        "#,
        where_and = scope.sql_and
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(bound), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (provider_id, model_id, tps) = r?;
        if tps.is_finite() && tps > 0.0 && tps <= MAX_VALID_OUTPUT_TPS {
            out.push(LiveModelSpeed {
                provider_id,
                model_id,
                output_tps: tps,
                activity_state: "active".to_string(),
            });
        }
    }
    Ok(out)
}

pub(crate) fn query_provider_shares(
    conn: &Connection,
    start_ms: i64,
    end_ms: i64,
    provider: Option<&str>,
    device_id: Option<&str>,
) -> CoreResult<Vec<UsageShareItem>> {
    let aligned_start = start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let scope = build_scope_clause(2, provider, device_id);
    let sql = format!(
        r#"
        SELECT provider_id,
               SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens + reasoning_tokens) AS total_tok,
               SUM(estimated_cost_micro_usd) AS total_cost
        FROM usage_hourly_rollups
        WHERE bucket_start_ms >= ?1 AND bucket_start_ms <= ?2{where_and}
        GROUP BY provider_id
        HAVING total_tok > 0 OR total_cost > 0
        ORDER BY total_tok DESC, total_cost DESC, provider_id ASC
        "#,
        where_and = scope.sql_and
    );
    let bound = bound_range_params(aligned_start, end_ms, &scope.params);
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut raw = Vec::new();
    let rows = stmt.query_map(params_from_iter(bound), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    for row in rows {
        raw.push(row?);
    }
    let total_tokens: i64 = raw.iter().map(|(_, t, _)| *t).sum();
    let total_cost: i64 = raw.iter().map(|(_, _, c)| *c).sum();
    Ok(raw
        .into_iter()
        .map(|(pid, tokens, cost_micro_usd)| UsageShareItem {
            label: provider_ids::display_name(&pid).to_string(),
            key: pid,
            tokens,
            token_share_percent: pct_share(tokens, total_tokens),
            cost_micro_usd,
            cost_share_percent: pct_share(cost_micro_usd, total_cost),
        })
        .collect())
}

pub(super) fn is_background_session_marker(
    session_id: &str,
    model_id: &str,
    stored_title: Option<&str>,
    stored_source: Option<&str>,
) -> bool {
    if stored_source == Some("background") {
        return true;
    }
    let sid_lower = session_id.to_ascii_lowercase();
    if sid_lower.contains("/subagents/") || sid_lower.contains("\\subagents\\") {
        return true;
    }
    let model_lower = model_id.to_ascii_lowercase();
    if model_lower.contains("auto-review") || model_lower.contains("auto_review") {
        return true;
    }
    if let Some(title) = stored_title {
        let title_lower = title.trim().to_ascii_lowercase();
        if matches!(
            title_lower.as_str(),
            "guardian review" | "codex-auto-review" | "auto-review" | "auto review"
        ) {
            return true;
        }
    }
    false
}

/// Sessions of this device and the work of other synced devices, most recent first.
fn query_active_work(
    conn: &Connection,
    now_ms: i64,
    today_start_ms: i64,
    provider: Option<&str>,
    device_id: Option<&str>,
    limit: usize,
) -> CoreResult<Vec<ActiveSessionSummary>> {
    let mut work = query_active_sessions(conn, now_ms, provider, device_id, limit)?;
    work.extend(query_remote_activity(conn, now_ms, today_start_ms, provider, device_id, limit)?);
    work.sort_by_key(|w| std::cmp::Reverse(w.last_active_at_ms));
    work.truncate(limit);
    Ok(work)
}

/// What other synced devices worked on in the last minutes, one entry per device and model with
/// today's usage. Only hourly totals are synced, so the speed is the mean of the current hour.
fn query_remote_activity(
    conn: &Connection,
    now_ms: i64,
    today_start_ms: i64,
    provider: Option<&str>,
    device_id: Option<&str>,
    limit: usize,
) -> CoreResult<Vec<ActiveSessionSummary>> {
    let scope = build_scope_clause(2, provider, device_id);
    let today_at = 3 + scope.params.len();
    let (now_at, limit_at) = (today_at + 1, today_at + 2);
    let sql = format!(
        r#"
        WITH recent AS (
            SELECT * FROM remote_activity a
            WHERE last_active_at_ms >= ?1 AND last_active_at_ms <= ?2{where_and}
              AND EXISTS (
                  SELECT 1 FROM usage_hourly_rollups u
                  WHERE u.device_id = a.device_id AND u.provider_id = a.provider_id
                    AND u.model_id = a.model_id AND u.bucket_start_ms = a.bucket_start_ms
                    AND u.request_count > 0
              )
              AND LOWER(model_id) NOT LIKE '%auto-review%'
              AND LOWER(model_id) NOT LIKE '%auto_review%'
            ORDER BY last_active_at_ms DESC
            LIMIT ?{limit_at}
        )
        SELECT a.device_id, a.provider_id, a.model_id, a.last_active_at_ms, d.device_name,
               COALESCE(MIN(u.bucket_start_ms), a.bucket_start_ms),
               COALESCE(SUM(u.request_count), 0),
               COALESCE(SUM(u.input_tokens), 0),
               COALESCE(SUM(u.output_tokens), 0),
               COALESCE(SUM(u.cache_read_tokens), 0),
               COALESCE(SUM(u.cache_write_tokens + u.reasoning_tokens), 0),
               COALESCE(SUM(u.estimated_cost_micro_usd), 0),
               SUM(CASE WHEN u.bucket_start_ms = a.bucket_start_ms THEN u.tps_sum END)
                   / NULLIF(SUM(CASE WHEN u.bucket_start_ms = a.bucket_start_ms
                                THEN u.tps_sample_count END), 0)
        FROM recent a
        JOIN devices d ON d.device_id = a.device_id
        LEFT JOIN usage_hourly_rollups u
               ON u.device_id = a.device_id AND u.provider_id = a.provider_id
              AND u.model_id = a.model_id
              AND u.bucket_start_ms BETWEEN ?{today_at} AND ?{now_at}
        GROUP BY a.device_id, a.provider_id, a.model_id
        "#,
        where_and = scope.sql_and
    );
    // The other device's clock may run slightly ahead.
    let latest_ms = now_ms.saturating_add(ACTIVE_STATE_WINDOW_MS);
    let mut bound =
        bound_range_params(now_ms.saturating_sub(RECENT_WINDOW_MS), latest_ms, &scope.params);
    bound.extend([
        Value::Integer(today_start_ms.div_euclid(HOUR_MS) * HOUR_MS),
        Value::Integer(now_ms),
        Value::Integer(limit as i64),
    ]);
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(bound), |r| {
        let (device_id, provider_id, model_id): (String, String, String) =
            (r.get(0)?, r.get(1)?, r.get(2)?);
        let last_active_at_ms = r.get::<_, i64>(3)?.min(now_ms);
        let (input_tokens, output_tokens, cache_read_tokens): (i64, i64, i64) =
            (r.get(7)?, r.get(8)?, r.get(9)?);
        Ok(ActiveSessionSummary {
            session_key: short_session_key(&provider_id, &format!("{device_id}:{model_id}")),
            session_title: None,
            device_name: Some(r.get(4)?),
            provider_id,
            model_id,
            project_label: "workspace".to_string(),
            activity_state: activity_state(last_active_at_ms, now_ms).to_string(),
            started_at_ms: r.get(5)?,
            last_active_at_ms,
            request_count: r.get(6)?,
            total_tokens: input_tokens + output_tokens + cache_read_tokens + r.get::<_, i64>(10)?,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            estimated_cost_micro_usd: r.get(11)?,
            latest_output_tps: r
                .get::<_, Option<f64>>(12)?
                .filter(|tps| *tps > 0.0 && *tps <= MAX_VALID_OUTPUT_TPS),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A session counts as active this long after its last request, and as recent for the longer time.
const ACTIVE_STATE_WINDOW_MS: i64 = 120_000;
const RECENT_WINDOW_MS: i64 = 900_000;

fn activity_state(last_active_at_ms: i64, now_ms: i64) -> &'static str {
    if now_ms.saturating_sub(last_active_at_ms) <= ACTIVE_STATE_WINDOW_MS {
        "active"
    } else {
        "recent"
    }
}

pub(super) fn query_active_sessions(
    conn: &Connection,
    now_ms: i64,
    provider: Option<&str>,
    device_id: Option<&str>,
    limit: usize,
) -> CoreResult<Vec<ActiveSessionSummary>> {
    let day_start_ms = now_ms.saturating_sub(DAY_MS);
    let recent_cutoff_ms = now_ms.saturating_sub(RECENT_WINDOW_MS);
    let scope = build_scope_clause(2, provider, device_id);

    // Fast 15-minute index probe: returns 0 rows immediately when idle instead of
    // scanning 24 hours of `usage_events`.
    let candidate_sql = format!(
        r#"
        SELECT DISTINCT provider_id, session_id
        FROM usage_events
        WHERE timestamp_ms >= ?1 AND timestamp_ms <= ?2{where_and}
          AND LOWER(model_id) NOT LIKE '%auto-review%'
          AND LOWER(model_id) NOT LIKE '%auto_review%'
        "#,
        where_and = scope.sql_and
    );
    let candidate_bound = bound_range_params(recent_cutoff_ms, now_ms, &scope.params);
    let candidates: Vec<(String, String)> = {
        let mut stmt = conn.prepare_cached(&candidate_sql)?;
        let rows = stmt.query_map(params_from_iter(candidate_bound), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let fetch_limit = (limit.max(1) * 4).min(128);

    #[allow(clippy::type_complexity)]
    struct SessionGroupRow {
        provider_id: String,
        session_id: String,
        started_at_ms: i64,
        last_active_at_ms: i64,
        request_count: i64,
        input_tokens: i64,
        output_tokens: i64,
        cache_read_tokens: i64,
        cache_write_tokens: i64,
        reasoning_tokens: i64,
        estimated_cost_micro_usd: i64,
    }

    let dev_clause = if device_id.is_some() {
        " AND device_id = ?5"
    } else {
        ""
    };
    let session_agg_sql = format!(
        r#"
        SELECT MIN(timestamp_ms) AS started_at_ms,
               MAX(timestamp_ms) AS last_active_at_ms,
               COUNT(*) AS request_count,
               SUM(input_tokens),
               SUM(output_tokens),
               SUM(cache_read_tokens),
               SUM(cache_write_tokens),
               SUM(reasoning_tokens),
               SUM(estimated_cost_micro_usd)
        FROM usage_events
        WHERE provider_id = ?3 AND session_id = ?4
          AND timestamp_ms >= ?1 AND timestamp_ms <= ?2{dev_clause}
          AND LOWER(model_id) NOT LIKE '%auto-review%'
          AND LOWER(model_id) NOT LIKE '%auto_review%'
        HAVING COUNT(*) > 0 AND MAX(timestamp_ms) >= ?1
        "#
    );

    let mut groups = Vec::with_capacity(candidates.len());
    {
        let mut agg_stmt = conn.prepare_cached(&session_agg_sql)?;
        for (cand_pid, cand_sid) in candidates {
            let mut p = vec![
                Value::Integer(day_start_ms),
                Value::Integer(now_ms),
                Value::Text(cand_pid.clone()),
                Value::Text(cand_sid.clone()),
            ];
            if let Some(dev) = device_id {
                p.push(Value::Text(dev.to_string()));
            }
            if let Some(row) = agg_stmt
                .query_row(params_from_iter(p), |r| {
                    Ok(SessionGroupRow {
                        provider_id: cand_pid.clone(),
                        session_id: cand_sid.clone(),
                        started_at_ms: r.get(0)?,
                        last_active_at_ms: r.get(1)?,
                        request_count: r.get(2)?,
                        input_tokens: r.get(3)?,
                        output_tokens: r.get(4)?,
                        cache_read_tokens: r.get(5)?,
                        cache_write_tokens: r.get(6)?,
                        reasoning_tokens: r.get(7)?,
                        estimated_cost_micro_usd: r.get(8)?,
                    })
                })
                .optional()?
            {
                groups.push(row);
            }
        }
    }

    groups.sort_by(|a, b| {
        b.last_active_at_ms
            .cmp(&a.last_active_at_ms)
            .then_with(|| b.request_count.cmp(&a.request_count))
    });
    groups.truncate(fetch_limit);

    let latest_meta_sql = format!(
        r#"
        SELECT model_id, project_label
        FROM usage_events
        WHERE timestamp_ms >= ?1 AND timestamp_ms <= ?2
          AND provider_id = ?3 AND session_id = ?4{dev_clause}
        ORDER BY timestamp_ms DESC, rowid DESC
        LIMIT 1
        "#
    );
    let latest_tps_sql = format!(
        r#"
        SELECT output_tps
        FROM usage_events
        WHERE timestamp_ms >= ?1 AND timestamp_ms <= ?2
          AND provider_id = ?3 AND session_id = ?4{dev_clause}
          AND output_tps IS NOT NULL
          AND output_tps > 0.0
          AND output_tps <= {MAX_VALID_OUTPUT_TPS}
          AND duration_ms IS NOT NULL
          AND duration_ms >= {MIN_VALID_TPS_DURATION_MS}
          AND (output_tokens + reasoning_tokens) >= {MIN_VALID_TPS_OUTPUT_TOKENS}
        ORDER BY timestamp_ms DESC, rowid DESC
        LIMIT 6
        "#
    );

    let mut meta_stmt = conn.prepare_cached(&latest_meta_sql)?;
    let mut tps_stmt = conn.prepare_cached(&latest_tps_sql)?;
    let mut title_stmt =
        conn.prepare_cached("SELECT title, source FROM session_titles WHERE session_key = ?1 LIMIT 1")?;

    let mut out = Vec::with_capacity(limit);
    for g in groups {
        let mut p = vec![
            Value::Integer(day_start_ms),
            Value::Integer(now_ms),
            Value::Text(g.provider_id.clone()),
            Value::Text(g.session_id.clone()),
        ];
        if let Some(dev) = device_id {
            p.push(Value::Text(dev.to_string()));
        }

        let (model_id, raw_project) = match meta_stmt
            .query_row(params_from_iter(p.clone()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            }) {
            Ok(pair) => pair,
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                ("unknown".to_string(), "workspace".to_string())
            }
            Err(e) => return Err(CoreError::from(e)),
        };

        let canonical_key = format!("{}:{}", g.provider_id, g.session_id);
        let mut stored_entry: Option<(String, String)> = title_stmt
            .query_row(params![canonical_key], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?;
        if stored_entry.is_none() {
            if let Some((base_sid, _)) = g.session_id.split_once('/') {
                let base_key = format!("{}:{}", g.provider_id, base_sid);
                stored_entry = title_stmt
                    .query_row(params![base_key], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .optional()?;
            }
        }
        let stored_title = stored_entry.as_ref().map(|(t, _)| t.as_str());
        let stored_source = stored_entry.as_ref().map(|(_, s)| s.as_str());
        if is_background_session_marker(&g.session_id, &model_id, stored_title, stored_source) {
            continue;
        }

        let mut session_tps_desc: Vec<f64> = tps_stmt
            .query_map(params_from_iter(p), |r| r.get::<_, f64>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        session_tps_desc.reverse();
        let latest_output_tps = compute_ewma_tps(&session_tps_desc, 0.45);

        let total_tokens = g.input_tokens
            + g.output_tokens
            + g.cache_read_tokens
            + g.cache_write_tokens
            + g.reasoning_tokens;

        let session_title = stored_entry.map(|(t, _)| t).or_else(|| {
            let trimmed = g.session_id.trim();
            let lower = trimmed.to_ascii_lowercase();
            let looks_synthetic_id = lower.is_empty()
                || lower == "unknown"
                || lower == "default"
                || lower == "wire"
                || lower == "context"
                || lower.starts_with("sess-")
                || lower.starts_with("session-")
                || lower.starts_with("kimi-session")
                || lower.starts_with("conv-")
                || lower.starts_with("rollout-")
                || lower.contains('/')
                || trimmed.chars().all(|c| c.is_ascii_hexdigit() || c == '-' || c == '_');
            if looks_synthetic_id {
                None
            } else {
                sanitize_session_title(trimmed)
            }
        });

        out.push(ActiveSessionSummary {
            session_key: short_session_key(&g.provider_id, &g.session_id),
            session_title,
            device_name: None,
            provider_id: g.provider_id,
            model_id,
            project_label: sanitize_project_label(&raw_project),
            activity_state: activity_state(g.last_active_at_ms, now_ms).to_string(),
            started_at_ms: g.started_at_ms,
            last_active_at_ms: g.last_active_at_ms,
            request_count: g.request_count,
            total_tokens,
            input_tokens: g.input_tokens,
            output_tokens: g.output_tokens,
            cache_read_tokens: g.cache_read_tokens,
            estimated_cost_micro_usd: g.estimated_cost_micro_usd,
            latest_output_tps,
        });
        if out.len() >= limit {
            break;
        }
    }

    Ok(out)
}

fn build_today_hourly_series(
    dimension: StackDimension,
    today_start_ms: i64,
    buckets: BTreeMap<String, [(i64, i64, i64); 24]>,
    model_provider_tokens: Option<&HashMap<String, HashMap<String, i64>>>,
) -> Vec<TrendSeries> {
    let mut series: Vec<TrendSeries> = buckets
        .into_iter()
        .filter_map(|(key, slots)| {
            let mut total_tokens = 0i64;
            let mut total_cost = 0i64;
            let mut points = Vec::with_capacity(24);
            for (hour_idx, &(tokens, cost_micro_usd, requests)) in slots.iter().enumerate() {
                total_tokens += tokens;
                total_cost += cost_micro_usd;
                points.push(TrendPoint {
                    bucket_start_ms: today_start_ms.saturating_add(hour_idx as i64 * HOUR_MS),
                    tokens,
                    cost_micro_usd,
                    requests,
                    cache_hit_ratio: 0.0,
                });
            }
            if total_tokens <= 0 {
                return None;
            }
            let provider_id = match dimension {
                StackDimension::Provider => Some(key.clone()),
                StackDimension::Model => model_provider_tokens
                    .and_then(|map| map.get(&key))
                    .and_then(|counts| {
                        counts
                            .iter()
                            .max_by(|(p_a, t_a), (p_b, t_b)| t_a.cmp(t_b).then_with(|| p_b.cmp(p_a)))
                            .map(|(provider_id, _)| provider_id.clone())
                    }),
                StackDimension::TokenType => None,
            };
            Some(TrendSeries {
                label: format_dimension_label(dimension, &key),
                provider_id,
                key,
                total_tokens,
                total_cost_micro_usd: total_cost,
                points,
            })
        })
        .collect();
    series.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| a.key.cmp(&b.key))
    });
    series
}
