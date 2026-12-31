use super::*;
use crate::domain::{compute_event_id, NormalizedUsageEvent};

fn seed_sample_events(storage: &Storage) -> i64 {
    let dev = storage.local_device().expect("device").device_id;
    // 2026-11-10T10:00:00Z = 1_794_304_800_000
    let base_ts = Utc
        .with_ymd_and_hms(2026, 11, 10, 10, 0, 0)
        .single()
        .expect("valid date")
        .timestamp_millis();

    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s1", "m1", base_ts),
            device_id: dev.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s1".to_string(),
            project_label: "app".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: base_ts,
            input_tokens: 100_000,
            output_tokens: 20_000,
            cache_read_tokens: 400_000,
            cache_write_tokens: 50_000,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(4_000),
            ttft_ms: Some(300),
            output_tps: Some(80.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("codex", "s2", "m2", base_ts + 3_600_000),
            device_id: dev,
            provider_id: "codex".to_string(),
            session_id: "s2".to_string(),
            project_label: "cli".to_string(),
            model_id: "gpt-5-codex".to_string(),
            timestamp_ms: base_ts + 3_600_000,
            input_tokens: 50_000,
            output_tokens: 10_000,
            cache_read_tokens: 50_000,
            cache_write_tokens: 0,
            reasoning_tokens: 5_000,
            observable_only: false,
            duration_ms: Some(3_000),
            ttft_ms: None,
            output_tps: Some(50.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];

    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");
    base_ts
}

/// File-backed storage routes analytics through `SQLITE_OPEN_READ_ONLY`
/// pooled connections; any accidental write in a query path would fail here.
#[test]
fn file_backed_analytics_run_on_read_only_pool() {
    let dir = tempfile::tempdir().expect("tempdir");
    let storage = Storage::open_file(&dir.path().join("pool.db")).expect("open db");
    let base_ts = seed_sample_events(&storage);
    let now_ms = base_ts + 2 * HOUR_MS;
    let filter = AnalyticsFilter {
        start_ms: base_ts - HOUR_MS,
        end_ms: base_ts + 4 * HOUR_MS,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };

    // Writes through the read path must be rejected.
    let write_attempt = storage.with_read_conn(|conn| {
        conn.execute("DELETE FROM usage_events", [])?;
        Ok(())
    });
    assert!(write_attempt.is_err());

    let ov = storage.query_overview(&filter, now_ms).expect("overview");
    assert_eq!(ov.total_requests, 2);
    storage
        .query_trends(&TrendsQuery {
            filter: filter.clone(),
            granularity: TrendGranularity::Auto,
            dimension: StackDimension::Provider,
        })
        .expect("trends");
    storage
        .query_monthly(&MonthlyQuery {
            year: 2026,
            month: 11,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: 480,
            start_ms: None,
            end_ms: None,
        })
        .expect("monthly");
    storage.query_models_pricing(&filter).expect("models");
    storage.query_speed_latency(&filter).expect("speed");
    storage.query_subscriptions_with_tz(now_ms, 480).expect("subs");
    storage.query_subscription_templates(now_ms).expect("templates");

    // Event count is seeded from COUNT(*) once, then advanced by ingests.
    let tray = storage.query_tray_summary(now_ms, 480).expect("tray");
    assert_eq!(tray.total_ingested_events, 2);
    let dev = storage.local_device().expect("device").device_id;
    let extra = NormalizedUsageEvent {
        event_id: compute_event_id("codex", "s3", "m3", base_ts + 2 * HOUR_MS),
        device_id: dev,
        provider_id: "codex".to_string(),
        session_id: "s3".to_string(),
        project_label: "cli".to_string(),
        model_id: "gpt-5-codex".to_string(),
        timestamp_ms: base_ts + 2 * HOUR_MS,
        input_tokens: 1_000,
        output_tokens: 100,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: None,
        ttft_ms: None,
        output_tps: None,
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    let outcome = storage
        .ingest_events_with_cursor(&[extra.clone(), extra], None, &[])
        .expect("ingest extra");
    assert_eq!(outcome.inserted, 1);
    let tray = storage.query_tray_summary(now_ms, 480).expect("tray");
    assert_eq!(tray.total_ingested_events, 3);
    let actual: i64 = storage
        .with_read_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM usage_events", [], |r| r.get(0))?))
        .expect("count");
    assert_eq!(actual, 3);
}

#[test]
fn tray_includes_only_fresh_unbound_quotas_without_repeating_or_reviving_plans() {
    let storage = Storage::open_in_memory().expect("db");
    let now = Utc::now().timestamp_millis();
    let window = |provider: &str, name: &str, minutes: i64| ObservedRateLimitWindow {
        provider_id: provider.to_string(),
        window_name: name.to_string(),
        window_minutes: Some(minutes),
        used_percent: 24.5,
        resets_at_ms: Some(now + minutes * 60_000),
        observed_at_ms: now,
        source: Some("official_api".to_string()),
        plan_hint: None,
        account_key: None,
    };
    let mut expired = window("codex", "24h", 1440);
    expired.resets_at_ms = Some(now - 1);
    storage.upsert_observed_rate_limits(&[
        window("codex", "5h", 300),
        window("codex", "7d", 10080),
        window("codex", "tier_hint", 300),
        expired,
        window("claude_code", "5h", 300),
        window("kimi_code", "5h", 300),
        window("antigravity", "5h", 300),
    ]).unwrap();
    // Simulate a provider that has observations but no associated plan row.
    storage.with_conn(|conn| {
        conn.execute("DELETE FROM subscription_plans WHERE provider_id = 'codex'", [])?;
        Ok(())
    }).unwrap();
    storage.set_subscription_plan_enabled("auto_kimi_code", false).unwrap();
    storage.delete_subscription_plan("auto_antigravity").unwrap();

    let tray = storage.query_tray_summary(now, 0).unwrap();
    assert_eq!(tray.subscriptions.len(), 1);
    assert_eq!(tray.subscriptions[0].plan.provider_id, "claude_code");
    assert_eq!(tray.unbound_quota_windows.len(), 1);
    let windows = &tray.unbound_quota_windows["codex"];
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].window_id, "5h");
    assert_eq!(windows[1].window_id, "7d");
    assert_eq!(windows[0].used_percent, 24.5);
}

#[test]
fn overview_monthly_models_and_speed_queries_align() {
    let storage = Storage::open_in_memory().expect("db");
    let base_ts = seed_sample_events(&storage);

    let filter = AnalyticsFilter {
        start_ms: base_ts - HOUR_MS,
        end_ms: base_ts + 4 * HOUR_MS,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let ov = storage
        .query_overview(&filter, base_ts + 2 * HOUR_MS)
        .expect("overview");
    assert_eq!(ov.total_requests, 2);
    assert_eq!(ov.total_tokens, 685_000);
    assert!(ov.total_cost_micro_usd > 0);
    assert_eq!(ov.provider_series.len(), 2);
    assert_eq!(
        ov.provider_series[0].points.len(),
        ov.series.len()
    );

    let monthly = storage
        .query_monthly(&MonthlyQuery {
            year: 2026,
            month: 11,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: 480,
            start_ms: None,
            end_ms: None,
        })
        .expect("monthly");
    assert_eq!(monthly.month_total_tokens, 685_000);
    assert_eq!(monthly.api_equivalent_cost_micro_usd, ov.total_cost_micro_usd);
    // Zero user-configured plans => zero fee & None ROI
    assert_eq!(monthly.subscription_monthly_fee_micro_usd, 0);
    assert!(monthly.roi_multiplier.is_none());
    let csv = export_monthly_csv(&monthly);
    assert!(csv.contains("2026-11-10"));

    let models = storage.query_models_pricing(&filter).expect("models");
    assert_eq!(models.rows.len(), 2);
    assert_eq!(models.total_cost_micro_usd, ov.total_cost_micro_usd);

    let speed = storage.query_speed_latency(&filter).expect("speed");
    assert_eq!(speed.providers.len(), 2);
    assert_eq!(speed.models.len(), 2);
}

#[test]
fn all_time_trends_auto_observed_fallback_and_speed_outliers() {
    let storage = Storage::open_in_memory().expect("db");
    let base_ts = seed_sample_events(&storage);
    let dev = storage.local_device().expect("device").device_id;

    // Add an unphysical TPS outlier (> 800) and a short-duration step (< 300ms) + a valid observed limit
    let outliers = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s-out", "m-fast", base_ts + 120_000),
            device_id: dev.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s-out".to_string(),
            project_label: "app".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: base_ts + 120_000,
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(150),
            ttft_ms: None,
            output_tps: Some(3_333.3),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("codex", "s-old", "m-old", base_ts - 5 * DAY_MS),
            device_id: dev,
            provider_id: "codex".to_string(),
            session_id: "s-old".to_string(),
            project_label: "cli".to_string(),
            model_id: "gpt-5-codex".to_string(),
            timestamp_ms: base_ts - 5 * DAY_MS,
            input_tokens: 10_000,
            output_tokens: 5_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(2_000),
            ttft_ms: Some(200),
            output_tps: Some(60.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];
    let observed = vec![ObservedRateLimitWindow {
        provider_id: "codex".to_string(),
        window_name: "primary".to_string(),
        used_percent: 42.5,
        window_minutes: Some(300),
        resets_at_ms: Some(base_ts + 4 * HOUR_MS),
        observed_at_ms: base_ts,
        source: Some("local_log".to_string()),
        plan_hint: Some("plus".to_string()),
        account_key: None,
    }];
    storage
        .ingest_events_with_cursor(&outliers, None, &observed)
        .expect("ingest outliers");

    let all_time_filter = AnalyticsFilter {
        start_ms: base_ts,
        end_ms: base_ts + 2 * HOUR_MS,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: true,
    };
    let ov = storage
        .query_overview(&all_time_filter, base_ts + HOUR_MS)
        .expect("all_time overview");
    assert!(ov.tokens_delta_pct.is_none());
    assert!(ov.cost_delta_pct.is_none());
    assert!(ov.cache_delta_pct.is_none());
    assert!(ov.tps_delta_pct.is_none());
    let codex_row = ov
        .providers
        .iter()
        .find(|p| p.provider_id == "codex")
        .expect("codex row");
    assert_eq!(codex_row.active_window_label.as_deref(), Some("5h 滚动窗口"));
    assert_eq!(codex_row.active_window_used_percent, Some(42.5));

    let trends = storage
        .query_trends(&TrendsQuery {
            filter: all_time_filter.clone(),
            granularity: TrendGranularity::Auto,
            dimension: StackDimension::Provider,
        })
        .expect("all_time trends");
    assert_eq!(trends.effective_granularity, TrendGranularity::Daily);
    assert!(trends.buckets.len() >= 5);
    assert!(trends.comparisons.iter().all(|c| c.delta_pct.is_none() && c.previous_tokens == 0));

    let speed = storage
        .query_speed_latency(&all_time_filter)
        .expect("speed filtered");
    assert!(speed.providers.iter().all(|p| p.max_tps <= 450.0));
    assert!(speed.models.iter().all(|m| m.max_tps <= 450.0));
}

#[test]
fn heatmap_365d_aligns_with_daily_ledger_and_includes_observable_only() {
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("device").device_id;

    // 2026-11-15T23:30:00Z:
    //   - UTC+8 (+480): 2026-11-16 07:30 (+8) -> must appear in 2026-11-16
    //   - UTC-5 (-300): 2026-11-15 18:30 (-5) -> must appear in 2026-11-15
    let cross_boundary_ts = Utc
        .with_ymd_and_hms(2026, 11, 15, 23, 30, 0)
        .single()
        .expect("ts")
        .timestamp_millis();

    // Observable-only Antigravity event on 2026-11-12T10:00:00Z with 0 tokens
    let obs_ts = Utc
        .with_ymd_and_hms(2026, 11, 12, 10, 0, 0)
        .single()
        .expect("ts")
        .timestamp_millis();

    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s-tz", "m1", cross_boundary_ts),
            device_id: dev.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s-tz".to_string(),
            project_label: "app".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: cross_boundary_ts,
            input_tokens: 12_000,
            output_tokens: 3_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(30.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("antigravity", "s-obs", "m2", obs_ts),
            device_id: dev,
            provider_id: "antigravity".to_string(),
            session_id: "s-obs".to_string(),
            project_label: "agt".to_string(),
            model_id: "antigravity-default".to_string(),
            timestamp_ms: obs_ts,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: true,
            duration_ms: None,
            ttft_ms: None,
            output_tps: None,
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];
    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");

    // Verify UTC+8
    let m_plus8 = storage
        .query_monthly(&MonthlyQuery {
            year: 2026,
            month: 11,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: 480,
            start_ms: None,
            end_ms: None,
        })
        .expect("monthly +8");
    assert_eq!(m_plus8.daily_ledger.len(), 2);
    assert_eq!(m_plus8.heatmap_365d.len(), 2);
    for ledger in &m_plus8.daily_ledger {
        let cell = m_plus8
            .heatmap_365d
            .iter()
            .find(|c| c.date == ledger.date)
            .expect("matching heatmap date");
        assert_eq!(cell.total_tokens, ledger.total_tokens);
        assert_eq!(cell.requests, ledger.requests);
    }
    assert!(m_plus8.heatmap_365d.iter().any(|c| c.date == "2026-11-16"));
    let obs_cell = m_plus8
        .heatmap_365d
        .iter()
        .find(|c| c.date == "2026-11-12")
        .expect("observable-only day present in heatmap");
    assert_eq!(obs_cell.total_tokens, 0);
    assert_eq!(obs_cell.requests, 1);

    // Verify UTC-5
    let m_minus5 = storage
        .query_monthly(&MonthlyQuery {
            year: 2026,
            month: 11,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: -300,
            start_ms: None,
            end_ms: None,
        })
        .expect("monthly -5");
    assert!(m_minus5
        .heatmap_365d
        .iter()
        .any(|c| c.date == "2026-11-15" && c.total_tokens == 15_000));
}

#[test]
fn overview_and_trends_exclude_zero_token_series() {
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("device").device_id;
    let ts = Utc
        .with_ymd_and_hms(2026, 11, 10, 12, 0, 0)
        .single()
        .expect("ts")
        .timestamp_millis();

    // Ingest claude_code with real tokens (0 reasoning, 0 cache_write) + antigravity observable_only (0 tokens)
    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s1", "m1", ts),
            device_id: dev.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s1".to_string(),
            project_label: "app".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: ts,
            input_tokens: 1_000,
            output_tokens: 200,
            cache_read_tokens: 500,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(20.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("antigravity", "s2", "m2", ts + 1_000),
            device_id: dev,
            provider_id: "antigravity".to_string(),
            session_id: "s2".to_string(),
            project_label: "agt".to_string(),
            model_id: "antigravity-default".to_string(),
            timestamp_ms: ts + 1_000,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: true,
            duration_ms: None,
            ttft_ms: None,
            output_tps: None,
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];
    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");

    let filter = AnalyticsFilter {
        start_ms: ts - HOUR_MS,
        end_ms: ts + HOUR_MS,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let ov = storage.query_overview(&filter, ts + HOUR_MS).expect("overview");
    assert_eq!(ov.provider_series.len(), 1);
    assert_eq!(ov.provider_series[0].key, "claude_code");

    let prov_trends = storage
        .query_trends(&TrendsQuery {
            filter: filter.clone(),
            granularity: TrendGranularity::Hourly,
            dimension: StackDimension::Provider,
        })
        .expect("provider trends");
    assert_eq!(prov_trends.series.len(), 1);
    assert_eq!(prov_trends.series[0].key, "claude_code");

    let tok_trends = storage
        .query_trends(&TrendsQuery {
            filter,
            granularity: TrendGranularity::Hourly,
            dimension: StackDimension::TokenType,
        })
        .expect("token type trends");
    assert!(tok_trends.series.iter().all(|s| s.total_tokens > 0));
    assert!(tok_trends.series.iter().all(|s| s.key != "reasoning"));
}

#[test]
fn active_sessions_and_shares_classify_active_vs_recent_and_sanitize_labels() {
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("device").device_id;
    let now_ms = Utc
        .with_ymd_and_hms(2026, 11, 16, 12, 0, 0)
        .single()
        .expect("now")
        .timestamp_millis();

    let events = vec![
        // Active (45s ago) + earlier step 2h ago in same session
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "sess-alpha", "m1", now_ms - 7_200_000),
            device_id: dev.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "sess-alpha".to_string(),
            project_label: "C:\\Users\\alice\\repos\\my-secret-app".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: now_ms - 7_200_000,
            input_tokens: 1_000,
            output_tokens: 200,
            cache_read_tokens: 400,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_500),
            ttft_ms: None,
            output_tps: Some(45.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "sess-alpha", "m2", now_ms - 45_000),
            device_id: dev.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "sess-alpha".to_string(),
            project_label: "C:\\Users\\alice\\repos\\my-secret-app\\".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: now_ms - 45_000,
            input_tokens: 2_000,
            output_tokens: 300,
            cache_read_tokens: 600,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(82.5),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        // Recent (10 min ago)
        NormalizedUsageEvent {
            event_id: compute_event_id("kimi_code", "sess-beta", "m1", now_ms - 600_000),
            device_id: dev.clone(),
            provider_id: "kimi_code".to_string(),
            session_id: "sess-beta".to_string(),
            project_label: "/home/dev/worktree/backend-api".to_string(),
            model_id: "kimi-k2-0905-preview".to_string(),
            timestamp_ms: now_ms - 600_000,
            input_tokens: 500,
            output_tokens: 150,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(2_000),
            ttft_ms: None,
            output_tps: Some(55.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        // Too old (20 min ago) -> excluded from active_sessions
        NormalizedUsageEvent {
            event_id: compute_event_id("codex", "sess-gamma", "m1", now_ms - 1_200_000),
            device_id: dev,
            provider_id: "codex".to_string(),
            session_id: "sess-gamma".to_string(),
            project_label: "old-project".to_string(),
            model_id: "gpt-5-codex".to_string(),
            timestamp_ms: now_ms - 1_200_000,
            input_tokens: 300,
            output_tokens: 100,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(60.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];
    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");

    let ov = storage
        .query_overview(
            &AnalyticsFilter {
                start_ms: now_ms - 6 * HOUR_MS,
                end_ms: now_ms,
                provider_id: None,
                device_id: None,
                tz_offset_minutes: 480,
                all_time: false,
            },
            now_ms,
        )
        .expect("overview");

    assert_eq!(ov.active_sessions.len(), 2);
    let s0 = &ov.active_sessions[0];
    assert_eq!(s0.provider_id, "claude_code");
    assert_eq!(s0.activity_state, "active");
    assert_eq!(s0.project_label, "my-secret-app");
    assert!(s0.session_key.starts_with('#') && s0.session_key.len() == 7);
    assert_ne!(s0.session_key, "sess-alpha");
    assert_eq!(s0.request_count, 2);
    assert_eq!(s0.total_tokens, 4_500);
    assert_eq!(s0.latest_output_tps, Some(82.5));

    let s1 = &ov.active_sessions[1];
    assert_eq!(s1.provider_id, "kimi_code");
    assert_eq!(s1.activity_state, "recent");
    assert_eq!(s1.project_label, "backend-api");

    assert_eq!(ov.provider_shares.len(), 3);
    let pct_sum: f64 = ov
        .provider_shares
        .iter()
        .map(|p| p.token_share_percent)
        .sum();
    assert!((pct_sum - 100.0).abs() < 1e-6);
    assert_eq!(ov.top_model_shares.len(), 3);

    let tray = storage.query_tray_summary(now_ms, 480).expect("tray");
    assert_eq!(tray.active_sessions.len(), 2);
    assert_eq!(tray.provider_shares.len(), 3);
}

#[test]
fn multi_device_filter_isolates_overview_trends_monthly_and_models() {
    use crate::domain::{SyncEnvelopeV1, SyncHourlyDelta};

    let storage = Storage::open_in_memory().expect("db");
    let base_ts = seed_sample_events(&storage);
    let bucket = base_ts.div_euclid(HOUR_MS) * HOUR_MS;
    let remote_envelope = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "remote-mbp".to_string(),
        device_display_name: "MacBook Pro".to_string(),
        generated_at_ms: base_ts + 5_000,
        since_watermark_ms: 0,
        hourly_deltas: vec![SyncHourlyDelta {
            provider_id: "deepseek_harness".to_string(),
            model_id: "deepseek-reasoner".to_string(),
            bucket_start_ms: bucket,
            request_count: 3,
            observable_step_count: 0,
            input_tokens: 20_000,
            output_tokens: 10_000,
            cache_read_tokens: 5_000,
            cache_write_tokens: 0,
            reasoning_tokens: 15_000,
            estimated_cost_micro_usd: 420_000,
            cache_saved_micro_usd: 10_000,
            total_duration_ms: 9_000,
            tps_sample_count: 3,
            tps_sum: 150.0,
            max_output_tps: 60.0,
            updated_at_ms: base_ts + 5_000,
        }],
        subscription_snapshots: Vec::new(),
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_envelope_v1(&remote_envelope, base_ts + 6_000)
        .expect("apply remote");

    // All devices = local (685k) + remote (50k) = 735k
    let all_filter = AnalyticsFilter {
        start_ms: base_ts - HOUR_MS,
        end_ms: base_ts + 4 * HOUR_MS,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let all_ov = storage
        .query_overview(&all_filter, base_ts + 2 * HOUR_MS)
        .expect("all overview");
    assert_eq!(all_ov.total_tokens, 735_000);

    // Single remote device = 50k tokens
    let remote_filter = AnalyticsFilter {
        device_id: Some("remote-mbp".to_string()),
        ..all_filter.clone()
    };
    let remote_ov = storage
        .query_overview(&remote_filter, base_ts + 2 * HOUR_MS)
        .expect("remote overview");
    assert_eq!(remote_ov.total_tokens, 50_000);
    assert_eq!(remote_ov.total_cost_micro_usd, 420_000);
    assert_eq!(remote_ov.active_sessions.len(), 0);

    let remote_trends = storage
        .query_trends(&TrendsQuery {
            filter: remote_filter.clone(),
            granularity: TrendGranularity::Hourly,
            dimension: StackDimension::Provider,
        })
        .expect("remote trends");
    assert_eq!(remote_trends.series.len(), 1);
    assert_eq!(remote_trends.series[0].key, "deepseek_harness");

    let remote_monthly = storage
        .query_monthly(&MonthlyQuery {
            year: 2026,
            month: 11,
            provider_id: None,
            device_id: Some("remote-mbp".to_string()),
            tz_offset_minutes: 480,
            start_ms: None,
            end_ms: None,
        })
        .expect("remote monthly");
    assert_eq!(remote_monthly.month_total_tokens, 50_000);

    let remote_models = storage
        .query_models_pricing(&remote_filter)
        .expect("remote models");
    assert_eq!(remote_models.rows.len(), 1);
    assert_eq!(remote_models.rows[0].model_id, "deepseek-reasoner");

    // Pure-rollup remote device must also support speed latency, latest TPS, and 15m trend fallback.
    let remote_speed = storage
        .query_speed_latency(&remote_filter)
        .expect("remote speed latency");
    assert!(remote_speed.from_hourly_rollups);
    assert_eq!(remote_speed.providers.len(), 1);
    assert_eq!(remote_speed.providers[0].sample_count, 3);
    assert!((remote_speed.providers[0].mean_tps - 50.0).abs() < 1e-6);
    assert!((remote_speed.providers[0].max_tps - 60.0).abs() < 1e-6);
    assert_eq!(remote_speed.providers[0].avg_ttft_ms, None);
    assert_eq!(remote_speed.models.len(), 1);
    assert_eq!(remote_speed.models[0].model_id, "deepseek-reasoner");

    assert!(remote_ov.latest_output_tps.is_some());
    assert!((remote_ov.latest_output_tps.expect("latest tps") - 50.0).abs() < 1e-6);

    let remote_15m_trends = storage
        .query_trends(&TrendsQuery {
            filter: remote_filter,
            granularity: TrendGranularity::FifteenMinutes,
            dimension: StackDimension::Provider,
        })
        .expect("remote 15m fallback trends");
    assert_eq!(remote_15m_trends.series.len(), 1);
    assert_eq!(remote_15m_trends.series[0].key, "deepseek_harness");

    // Empty query should report from_hourly_rollups = false cleanly.
    let empty_speed = storage
        .query_speed_latency(&AnalyticsFilter {
            device_id: Some("non-existent-device".to_string()),
            ..all_filter
        })
        .expect("empty speed latency");
    assert!(!empty_speed.from_hourly_rollups);
    assert!(empty_speed.providers.is_empty());
    assert!(empty_speed.models.is_empty());
}

#[test]
fn overview_today_shares_remain_fixed_across_time_ranges() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let dev_id = storage.local_device().expect("local device").device_id;
    let now_ms = 1_794_800_000_000i64; // 2026-11-15 in UTC+8
    let (today_start_ms, _) = local_day_bounds_ms(now_ms, 480);
    let today_ts = today_start_ms + HOUR_MS;
    let yesterday_ts = today_start_ms - 4 * HOUR_MS;

    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s-today", "m-today", today_ts),
            device_id: dev_id.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s-today".to_string(),
            project_label: "proj".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: today_ts,
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(50.0),
            estimated_cost_micro_usd: 15_000,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("codex", "s-yesterday", "m-yday", yesterday_ts),
            device_id: dev_id,
            provider_id: "codex".to_string(),
            session_id: "s-yesterday".to_string(),
            project_label: "proj".to_string(),
            model_id: "gpt-5.3-codex".to_string(),
            timestamp_ms: yesterday_ts,
            input_tokens: 9_000,
            output_tokens: 1_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(2_000),
            ttft_ms: None,
            output_tps: Some(50.0),
            estimated_cost_micro_usd: 90_000,
            cache_saved_micro_usd: 0,
        },
    ];
    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");

    let today_filter = AnalyticsFilter {
        start_ms: today_start_ms,
        end_ms: now_ms,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let range_30d_filter = AnalyticsFilter {
        start_ms: now_ms - 30 * 24 * HOUR_MS,
        end_ms: now_ms,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };

    let ov_today = storage.query_overview(&today_filter, now_ms).expect("today");
    let ov_30d = storage.query_overview(&range_30d_filter, now_ms).expect("30d");

    // Trend totals change between today vs 30d
    assert_eq!(ov_today.total_tokens, 1_500);
    assert_eq!(ov_30d.total_tokens, 11_500);

    // Today live pulse share cards stay pinned to today regardless of filter range
    assert_eq!(ov_today.provider_shares.len(), 1);
    assert_eq!(ov_today.provider_shares[0].key, "claude_code");
    assert_eq!(ov_today.provider_shares[0].tokens, 1_500);
    assert_eq!(ov_30d.provider_shares, ov_today.provider_shares);
    assert_eq!(ov_30d.top_model_shares, ov_today.top_model_shares);
    assert_eq!(ov_30d.top_model_shares.len(), 1);
    assert_eq!(ov_30d.top_model_shares[0].key, "claude-sonnet-4-5");
}

#[test]
fn overview_today_delta_compares_with_yesterday_up_to_the_same_time() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let local_dev = storage.local_device().expect("local device").device_id;
    let (today_start_ms, _) = local_day_bounds_ms(1_794_800_000_000, 480);
    let now_ms = today_start_ms + 2 * HOUR_MS + HOUR_MS / 4; // 02:15
    let yesterday = today_start_ms - DAY_MS;
    let minute = HOUR_MS / 60;

    let event = |id: &str, timestamp_ms: i64, tokens: i64| NormalizedUsageEvent {
        event_id: compute_event_id("codex", "s", id, timestamp_ms),
        device_id: local_dev.clone(),
        provider_id: "codex".to_string(),
        session_id: "s".to_string(),
        project_label: "proj".to_string(),
        model_id: "gpt-5.3-codex".to_string(),
        timestamp_ms,
        input_tokens: tokens,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: None,
        ttft_ms: None,
        output_tps: None,
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(
            &[
                event("day-before", yesterday - minute, 50_000),
                event("whole-hour", yesterday + HOUR_MS, 600),
                event("before-cutoff", yesterday + 2 * HOUR_MS + 10 * minute, 400),
                event("after-cutoff", yesterday + 2 * HOUR_MS + 20 * minute, 7_000),
                event("evening", yesterday + 20 * HOUR_MS, 90_000),
                event("today", today_start_ms + HOUR_MS, 1_500),
            ],
            None,
            &[],
        )
        .expect("ingest");

    let filter = |device_id: Option<&str>| AnalyticsFilter {
        start_ms: today_start_ms,
        end_ms: now_ms,
        provider_id: None,
        device_id: device_id.map(str::to_string),
        tz_offset_minutes: 480,
        all_time: false,
    };
    // Raw events put the cutoff at the minute: 1,500 today against 600 + 400.
    let local = storage.query_overview(&filter(None), now_ms).expect("local");
    assert!((local.today_tokens_delta_pct.expect("delta") - 50.0).abs() < 1e-6);

    // A device with hourly totals only: a quarter of the 02:00 hour has passed.
    storage
        .with_conn(|conn| {
            for (bucket, tokens) in [
                (yesterday + HOUR_MS, 500),
                (yesterday + 2 * HOUR_MS, 2_000),
                (yesterday + 20 * HOUR_MS, 90_000),
                (today_start_ms + HOUR_MS, 2_000),
            ] {
                conn.execute(
                    "INSERT INTO usage_hourly_rollups (
                        device_id, provider_id, model_id, bucket_start_ms, request_count,
                        observable_step_count, input_tokens, output_tokens, cache_read_tokens,
                        cache_write_tokens, reasoning_tokens, estimated_cost_micro_usd,
                        cache_saved_micro_usd, total_duration_ms, tps_sample_count, tps_sum,
                        max_output_tps, updated_at_ms
                    ) VALUES ('remote', 'codex', 'm', ?1, 1, 0, ?2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)",
                    rusqlite::params![bucket, tokens],
                )?;
            }
            Ok(())
        })
        .expect("remote rollups");
    let remote = storage.query_overview(&filter(Some("remote")), now_ms).expect("remote");
    assert!((remote.today_tokens_delta_pct.expect("delta") - 100.0).abs() < 1e-6);

    // Both together: 3,500 today against 1,000 + 1,000.
    let all = storage.query_overview(&filter(None), now_ms).expect("all");
    assert!((all.today_tokens_delta_pct.expect("delta") - 75.0).abs() < 1e-6);
}

#[test]
fn overview_today_delta_covers_equal_windows_in_half_hour_time_zones() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let device_id = storage.local_device().expect("local device").device_id;
    let tz_offset_minutes = 330; // UTC+05:30: midnight falls inside an hourly bucket
    let (today_start_ms, _) = local_day_bounds_ms(1_794_800_000_000, tz_offset_minutes);
    let minute = HOUR_MS / 60;

    // The same usage on both days, around midnight and before the cutoff, must read as no change.
    let mut events = Vec::new();
    for day_start in [today_start_ms - DAY_MS, today_start_ms] {
        for (offset_min, tokens) in [(-10, 900), (5, 100), (45, 300)] {
            let timestamp_ms = day_start + offset_min * minute;
            events.push(NormalizedUsageEvent {
                event_id: compute_event_id("codex", "s", "m", timestamp_ms),
                device_id: device_id.clone(),
                provider_id: "codex".to_string(),
                session_id: "s".to_string(),
                project_label: "proj".to_string(),
                model_id: "gpt-5.3-codex".to_string(),
                timestamp_ms,
                input_tokens: tokens,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                observable_only: false,
                duration_ms: None,
                ttft_ms: None,
                output_tps: None,
                estimated_cost_micro_usd: tokens * 10,
                cache_saved_micro_usd: 0,
            });
        }
    }
    let ingest = |events: &[NormalizedUsageEvent]| {
        storage.ingest_events_with_cursor(events, None, &[]).expect("ingest");
    };
    let overview = |now_ms: i64| {
        let filter = AnalyticsFilter {
            start_ms: today_start_ms,
            end_ms: now_ms,
            provider_id: None,
            device_id: None,
            tz_offset_minutes,
            all_time: false,
        };
        storage.query_overview(&filter, now_ms).expect("overview")
    };

    // 00:10, in the bucket that holds midnight, then 00:50, one bucket later.
    ingest(&events[..5]);
    let first_bucket = overview(today_start_ms + 10 * minute);
    assert!(first_bucket.today_tokens_delta_pct.expect("tokens").abs() < 1e-6);
    ingest(&events[5..]);
    let next_bucket = overview(today_start_ms + 50 * minute);
    assert!(next_bucket.today_tokens_delta_pct.expect("tokens").abs() < 1e-6);
    assert!(next_bucket.today_cost_delta_pct.expect("cost").abs() < 1e-6);
}

#[test]
fn overview_series_zero_fills_gaps_and_active_sessions_resolve_titles() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let dev_id = storage.local_device().expect("device").device_id;
    let now_ms = 1_794_830_400_000i64; // aligned hour boundary in Nov 2026
    let h0 = now_ms - 3 * HOUR_MS;
    let h3 = now_ms - 10_000;

    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "sess-uuid-1", "m1", h0),
            device_id: dev_id.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "sess-uuid-1".to_string(),
            project_label: "TokenVane".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: h0,
            input_tokens: 1_000,
            output_tokens: 120,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(2_000),
            ttft_ms: None,
            output_tps: Some(60.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "sess-uuid-1", "m2", h3),
            device_id: dev_id,
            provider_id: "claude_code".to_string(),
            session_id: "sess-uuid-1".to_string(),
            project_label: "TokenVane".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: h3,
            input_tokens: 2_000,
            output_tokens: 200,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(2_500),
            ttft_ms: None,
            output_tps: Some(80.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];
    let titles = vec![crate::domain::SessionTitleRecord {
        session_key: "claude_code:sess-uuid-1".to_string(),
        provider_id: "claude_code".to_string(),
        title: "Refactor Chart Stacking".to_string(),
        source: "explicit".to_string(),
        updated_at_ms: h3,
    }];
    storage
        .ingest_events_with_cursor_and_titles(&events, None, &[], &titles)
        .expect("ingest");

    let filter = AnalyticsFilter {
        start_ms: h0,
        end_ms: now_ms,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let ov = storage.query_overview(&filter, now_ms).expect("overview");
    // Continuous hourly buckets from h0 through now_ms: 4 buckets with zeros in middle gaps
    assert_eq!(ov.series.len(), 4);
    assert_eq!(ov.series[1].input_tokens, 0);
    assert_eq!(ov.series[1].output_tokens, 0);
    assert_eq!(ov.provider_series[0].points.len(), ov.series.len());
    assert_eq!(ov.active_sessions.len(), 1);
    assert_eq!(
        ov.active_sessions[0].session_title.as_deref(),
        Some("Refactor Chart Stacking")
    );
}

#[test]
fn active_sessions_and_live_tps_exclude_background_guardian_review_sessions() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let dev_id = storage.local_device().expect("device").device_id;
    let now_ms = 1_794_830_400_000i64;

    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("codex", "sess-user-real", "step-1", now_ms - 15_000),
            device_id: dev_id.clone(),
            provider_id: "codex".to_string(),
            session_id: "sess-user-real".to_string(),
            project_label: "TokenVane".to_string(),
            model_id: "gpt-5.4".to_string(),
            timestamp_ms: now_ms - 15_000,
            input_tokens: 2_000,
            output_tokens: 300,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(3_000),
            ttft_ms: None,
            output_tps: Some(100.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        // Background Guardian auto-review event (newer timestamp, high token rate)
        NormalizedUsageEvent {
            event_id: compute_event_id("codex", "sess-guardian-bg", "step-bg", now_ms - 2_000),
            device_id: dev_id,
            provider_id: "codex".to_string(),
            session_id: "sess-guardian-bg".to_string(),
            project_label: "TokenVane".to_string(),
            model_id: "codex-auto-review".to_string(),
            timestamp_ms: now_ms - 2_000,
            input_tokens: 1_500,
            output_tokens: 250,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(250.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];
    let titles = vec![
        crate::domain::SessionTitleRecord {
            session_key: "codex:sess-user-real".to_string(),
            provider_id: "codex".to_string(),
            title: "Implement v0.2.6 features".to_string(),
            source: "user_prompt".to_string(),
            updated_at_ms: now_ms - 15_000,
        },
        crate::domain::SessionTitleRecord {
            session_key: "codex:sess-guardian-bg".to_string(),
            provider_id: "codex".to_string(),
            title: "Guardian review".to_string(),
            source: "background".to_string(),
            updated_at_ms: now_ms - 2_000,
        },
    ];
    storage
        .ingest_events_with_cursor_and_titles(&events, None, &[], &titles)
        .expect("ingest");

    let ov = storage
        .query_overview(
            &AnalyticsFilter {
                start_ms: now_ms - HOUR_MS,
                end_ms: now_ms,
                provider_id: None,
                device_id: None,
                tz_offset_minutes: 480,
                all_time: false,
            },
            now_ms,
        )
        .expect("overview");

    assert_eq!(ov.active_sessions.len(), 1);
    assert_eq!(
        ov.active_sessions[0].session_title.as_deref(),
        Some("Implement v0.2.6 features")
    );
    assert_eq!(ov.active_sessions[0].model_id, "gpt-5.4");
    // Live TPS fallback & active speed must reflect user session (100 tok/s), NOT 250 tok/s auto-review.
    assert_eq!(ov.latest_output_tps, Some(100.0));
    assert!(!ov.live_model_speeds.iter().any(|s| s.model_id == "codex-auto-review"));
}

#[test]
fn trends_daily_buckets_and_comparisons_align_to_local_timezone() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let dev_id = storage.local_device().expect("device").device_id;
    let offset_plus8 = local_offset(480);

    // Window: 2026-11-11 00:00:00.000 +08:00 through 2026-11-17 23:59:59.999 +08:00 (7 calendar days)
    let start_ms = NaiveDate::from_ymd_opt(2026, 11, 11)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .and_then(|ndt| offset_plus8.from_local_datetime(&ndt).single())
        .unwrap()
        .timestamp_millis();
    let end_ms = NaiveDate::from_ymd_opt(2026, 11, 17)
        .unwrap()
        .and_hms_milli_opt(23, 59, 59, 999)
        .and_then(|ndt| offset_plus8.from_local_datetime(&ndt).single())
        .unwrap()
        .timestamp_millis();

    // Event 1: 2026-11-11 01:00 +08:00 (= 2026-11-10 17:00 UTC) -> MUST land in 2026-11-11 +08:00
    let ts_nov11_early = start_ms + HOUR_MS;
    // Event 2: 2026-11-17 03:36 +08:00 -> MUST land in 2026-11-17 +08:00
    let ts_nov17 = start_ms + 6 * DAY_MS + 3 * HOUR_MS + 36 * 60_000;
    // Event 3: 2026-11-10 23:30 +08:00 -> MUST belong ONLY to previous 7-day period (2026-11-04..2026-11-10)
    let ts_nov10_late = start_ms - 30 * 60_000;

    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s-11", "m1", ts_nov11_early),
            device_id: dev_id.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s-11".to_string(),
            project_label: "proj".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: ts_nov11_early,
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 3_000,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(50.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s-17", "m2", ts_nov17),
            device_id: dev_id.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s-17".to_string(),
            project_label: "proj".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: ts_nov17,
            input_tokens: 2_000,
            output_tokens: 1_000,
            cache_read_tokens: 2_000,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_500),
            ttft_ms: None,
            output_tps: Some(60.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s-10", "m3", ts_nov10_late),
            device_id: dev_id,
            provider_id: "claude_code".to_string(),
            session_id: "s-10".to_string(),
            project_label: "proj".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: ts_nov10_late,
            input_tokens: 1_500,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(40.0),
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];
    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");

    let filter = AnalyticsFilter {
        start_ms,
        end_ms,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };

    let trends = storage
        .query_trends(&TrendsQuery {
            filter: filter.clone(),
            granularity: TrendGranularity::Auto,
            dimension: StackDimension::Provider,
        })
        .expect("trends");

    assert_eq!(trends.effective_granularity, TrendGranularity::Daily);
    assert_eq!(trends.buckets.len(), 7);
    assert_eq!(trends.buckets[0], start_ms);
    assert_eq!(trends.buckets[6], start_ms + 6 * DAY_MS);

    let claude = &trends.series[0];
    assert_eq!(claude.points[0].tokens, 4_500);
    // 3000 / (1000 + 3000) = 0.75
    assert!((claude.points[0].cache_hit_ratio - 0.75).abs() < 1e-6);
    assert_eq!(claude.points[6].tokens, 5_000);
    // 2000 / (2000 + 2000) = 0.50
    assert!((claude.points[6].cache_hit_ratio - 0.50).abs() < 1e-6);

    let cmp = &trends.comparisons[0];
    assert_eq!(cmp.current_tokens, 9_500);
    assert_eq!(cmp.previous_tokens, 2_000);
    // Overall cache hit ratio: 5000 / (3000 + 5000) = 0.625
    assert!((cmp.cache_hit_ratio - 0.625).abs() < 1e-6);
    assert!(cmp.cost_delta_pct.is_some());

    let ov = storage.query_overview(&filter, ts_nov17).expect("overview");
    assert_eq!(ov.today_hourly_pulse.len(), 24);
    assert_eq!(ov.today_requests, 1);
    assert_eq!(ov.today_tokens, 5_000);
    assert!((ov.today_cache_hit_ratio - 0.50).abs() < 1e-6);
    assert_eq!(ov.today_hourly_pulse[3].input_tokens, 2_000);

    let monthly = storage
        .query_monthly(&MonthlyQuery {
            year: 2026,
            month: 11,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: 480,
            start_ms: None,
            end_ms: None,
        })
        .expect("monthly");
    assert_eq!(monthly.provider_shares.len(), 1);
    assert_eq!(monthly.provider_shares[0].key, "claude_code");
    assert_eq!(monthly.model_shares.len(), 1);
    assert_eq!(monthly.model_shares[0].key, "claude-sonnet-4-5");
}

#[test]
fn auto_granularity_uses_fifteen_minute_buckets_for_short_drag_ranges() {
    assert_eq!(
        resolve_trend_granularity(TrendGranularity::Auto, 90 * 60_000),
        TrendGranularity::FifteenMinutes
    );
    assert_eq!(
        resolve_trend_granularity(TrendGranularity::Auto, 6 * HOUR_MS),
        TrendGranularity::FifteenMinutes
    );
    assert_eq!(
        resolve_trend_granularity(TrendGranularity::Auto, 6 * HOUR_MS + 1),
        TrendGranularity::Hourly
    );
    assert_eq!(
        resolve_trend_granularity(TrendGranularity::Auto, 30 * DAY_MS),
        TrendGranularity::Daily
    );
    assert_eq!(
        resolve_trend_granularity(TrendGranularity::Hourly, 60_000),
        TrendGranularity::Hourly
    );
}

#[test]
fn monthly_custom_range_overrides_calendar_month_and_prorates_fee() {
    let storage = Storage::open_in_memory().expect("db");
    let base_ts = seed_sample_events(&storage);
    let base = MonthlyQuery {
        year: 2026,
        month: 11,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        start_ms: None,
        end_ms: None,
    };
    let month = storage.query_monthly(&base).expect("month");

    let covering = storage
        .query_monthly(&MonthlyQuery {
            start_ms: Some(base_ts - HOUR_MS),
            end_ms: Some(base_ts + 4 * HOUR_MS),
            ..base.clone()
        })
        .expect("covering range");
    assert_eq!(covering.month_total_tokens, month.month_total_tokens);
    assert_eq!(covering.range_start_ms, base_ts - HOUR_MS);
    assert_eq!(covering.range_end_ms, base_ts + 4 * HOUR_MS);

    let before = storage
        .query_monthly(&MonthlyQuery {
            start_ms: Some(base_ts - 3 * DAY_MS),
            end_ms: Some(base_ts - 2 * DAY_MS),
            ..base.clone()
        })
        .expect("empty range");
    assert_eq!(before.month_total_tokens, 0);
    assert!(before.daily_ledger.is_empty());

    let inverted = storage.query_monthly(&MonthlyQuery {
        start_ms: Some(base_ts),
        end_ms: Some(base_ts - 1),
        ..base
    });
    assert!(inverted.is_err());

    // 30 USD/month prorated to one day ≈ 0.9857 USD.
    let one_day = super::monthly::prorate_monthly_fee(30_000_000, 0, DAY_MS - 1);
    assert!((one_day - 985_647).abs() <= 1, "prorated {one_day}");
    assert_eq!(super::monthly::prorate_monthly_fee(0, 0, DAY_MS), 0);
}

#[test]
fn all_history_without_usage_has_no_subscription_fee() {
    let storage = Storage::open_in_memory().expect("db");
    storage
        .upsert_subscription_plan(&SubscriptionPlan {
            plan_id: "claude-pro".to_string(),
            provider_id: "claude_code".to_string(),
            plan_name: "Claude Pro".to_string(),
            enabled: true,
            monthly_fee_micro_usd: 20_000_000,
            windows: Vec::new(),
            is_user_configured: true,
            auto_source: None,
            updated_at_ms: 1,
        })
        .expect("plan");
    let query = |start_ms, end_ms| MonthlyQuery {
        year: 2026,
        month: 11,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        start_ms: Some(start_ms),
        end_ms: Some(end_ms),
    };
    let end_ms = 1_794_000_000_000;
    // Nothing says when it began, so it must not be charged since 1970.
    let all = storage.query_monthly(&query(0, end_ms)).expect("all history");
    assert_eq!(all.subscription_monthly_fee_micro_usd, 20_000_000);
    assert_eq!(all.subscription_period_fee_micro_usd, 0);
    assert_eq!(all.roi_multiplier, None);
    // A range with a start still costs money when nobody used the plan.
    let week = storage
        .query_monthly(&query(end_ms - 7 * DAY_MS, end_ms))
        .expect("week");
    assert!(week.subscription_period_fee_micro_usd > 0);
}

#[test]
fn live_model_speeds_only_include_currently_active_sessions() {
    let mk = |state: &str, tps: f64| ActiveSessionSummary {
        session_key: format!("k-{state}"),
        device_name: None,
        session_title: None,
        provider_id: "codex".to_string(),
        model_id: format!("m-{state}"),
        project_label: "p".to_string(),
        activity_state: state.to_string(),
        started_at_ms: 0,
        last_active_at_ms: 0,
        request_count: 1,
        total_tokens: 1,
        input_tokens: 1,
        output_tokens: 1,
        cache_read_tokens: 0,
        estimated_cost_micro_usd: 0,
        latest_output_tps: Some(tps),
    };

    // Only recent (idle) sessions: no live readout, latest keeps history.
    let (latest, live) = super::overview::compute_live_model_speeds_and_tps(
        &[mk("recent", 70.0)],
        Some((55.0, "m".to_string(), "codex".to_string())),
    );
    assert!(live.is_empty());
    assert_eq!(latest, Some(55.0));

    let (latest, live) = super::overview::compute_live_model_speeds_and_tps(
        &[mk("active", 90.0), mk("recent", 30.0)],
        None,
    );
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].model_id, "m-active");
    assert_eq!(latest, Some(90.0));
}

#[test]
fn models_report_includes_list_price_and_subscription_amortization() {
    let storage = Storage::open_in_memory().expect("db");
    let base_ts = seed_sample_events(&storage);
    let dev = storage.local_device().expect("device").device_id;
    // Second Claude model so the provider fee is split across two rows.
    storage
        .ingest_events_with_cursor(
            &[NormalizedUsageEvent {
                event_id: compute_event_id("claude_code", "s9", "m9", base_ts + 600_000),
                device_id: dev,
                provider_id: "claude_code".to_string(),
                session_id: "s9".to_string(),
                project_label: "app".to_string(),
                model_id: "claude-opus-4-1".to_string(),
                timestamp_ms: base_ts + 600_000,
                input_tokens: 10_000,
                output_tokens: 5_000,
                cache_read_tokens: 90_000,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                observable_only: false,
                duration_ms: None,
                ttft_ms: None,
                output_tps: None,
                estimated_cost_micro_usd: 0,
                cache_saved_micro_usd: 0,
            }],
            None,
            &[],
        )
        .expect("ingest");
    storage
        .upsert_subscription_plan(&SubscriptionPlan {
            plan_id: "claude-pro".to_string(),
            provider_id: "claude_code".to_string(),
            plan_name: "Claude Pro".to_string(),
            enabled: true,
            monthly_fee_micro_usd: 20_000_000,
            windows: Vec::new(),
            is_user_configured: true,
            auto_source: None,
            updated_at_ms: base_ts,
        })
        .expect("plan");

    let filter = AnalyticsFilter {
        start_ms: base_ts - HOUR_MS,
        end_ms: base_ts + 4 * HOUR_MS,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let report = storage.query_models_pricing(&filter).expect("models");

    // List price bills every prompt token at the input rate, so it is never below actual.
    for row in &report.rows {
        let Some(rule) = row.effective_pricing.as_ref() else {
            assert_eq!(row.list_cost_micro_usd, 0);
            continue;
        };
        let prompt = row.input_tokens + row.cache_read_tokens + row.cache_write_tokens;
        let expected = (prompt as i128 * rule.input_per_m_micro_usd as i128
            + row.output_tokens as i128 * rule.output_per_m_micro_usd as i128
            + row.reasoning_tokens as i128 * rule.reasoning_per_m_micro_usd as i128
            + 500_000)
            / 1_000_000;
        assert_eq!(row.list_cost_micro_usd as i128, expected, "{}", row.model_id);
        if row.cache_read_tokens > 0 && rule.cache_read_per_m_micro_usd < rule.input_per_m_micro_usd {
            assert!(row.list_cost_micro_usd > row.estimated_cost_micro_usd, "{}", row.model_id);
        }
    }

    // Only claude_code has a paid plan.
    assert_eq!(report.subscription_allocations.len(), 1);
    let alloc = &report.subscription_allocations[0];
    assert_eq!(alloc.provider_id, "claude_code");
    assert_eq!(alloc.monthly_fee_micro_usd, 20_000_000);
    assert_eq!(
        alloc.period_fee_micro_usd,
        super::monthly::prorate_monthly_fee(20_000_000, filter.start_ms, filter.end_ms)
    );

    let claude: Vec<&ModelStatRow> =
        report.rows.iter().filter(|r| r.provider_id == "claude_code").collect();
    assert_eq!(claude.len(), 2);
    let allocated: i64 = claude
        .iter()
        .map(|r| r.subscription_cost_micro_usd.expect("allocated"))
        .sum();
    assert_eq!(allocated, alloc.period_fee_micro_usd);
    let cost_total: i64 = claude.iter().map(|r| r.estimated_cost_micro_usd).sum();
    for r in &claude {
        let expected = alloc.period_fee_micro_usd as f64 * r.estimated_cost_micro_usd as f64
            / cost_total as f64;
        let got = r.subscription_cost_micro_usd.expect("allocated") as f64;
        assert!((got - expected).abs() <= 2.0, "{}: {got} vs {expected}", r.model_id);
    }
    assert!(report
        .rows
        .iter()
        .filter(|r| r.provider_id == "codex")
        .all(|r| r.subscription_cost_micro_usd.is_none()));
}

#[test]
fn mobile_pure_rollup_auto_trends_live_speed_decay_and_remote_roi() {
    use crate::domain::{
        ObservedRateLimitWindow, PaygAccount, SyncEnvelopeV1, SyncHourlyDelta, SyncPaygSnapshot,
        SyncSubscriptionSnapshot,
    };

    let storage = Storage::open_in_memory().expect("db");
    let bucket = chrono::Utc
        .with_ymd_and_hms(2026, 11, 16, 4, 0, 0)
        .single()
        .expect("ts")
        .timestamp_millis();

    let remote_env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "pc-host".to_string(),
        device_display_name: "PC-Host".to_string(),
        generated_at_ms: bucket + 60_000,
        since_watermark_ms: 0,
        hourly_deltas: vec![SyncHourlyDelta {
            provider_id: "claude_code".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            bucket_start_ms: bucket,
            request_count: 10,
            observable_step_count: 0,
            input_tokens: 100_000,
            output_tokens: 20_000,
            cache_read_tokens: 50_000,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            estimated_cost_micro_usd: 200_000_000,
            cache_saved_micro_usd: 135_000,
            total_duration_ms: 25_000,
            tps_sample_count: 10,
            tps_sum: 650.0,
            max_output_tps: 80.0,
            updated_at_ms: bucket + 50_000,
        }],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        subscription_snapshots: vec![SyncSubscriptionSnapshot {
            plan_id: "claude_max_5x".to_string(),
            provider_id: "claude_code".to_string(),
            plan_name: "Claude Max 5x".to_string(),
            window_id: "5h".to_string(),
            window_label: "5h 滚动窗口".to_string(),
            used_percent: 42.0,
            resets_at_ms: Some(bucket + 4 * HOUR_MS),
            source: "official_api".to_string(),
            monthly_fee_micro_usd: 100_000_000,
            account_key: None,
            observed_at_ms: None,
            changed_at_ms: None,
        }],
        payg_snapshots: vec![SyncPaygSnapshot {
            account_id: "auto_deepseek_harness".to_string(),
            provider_id: "deepseek_harness".to_string(),
            account_name: "DeepSeek 官方账户余额".to_string(),
            enabled: true,
            currency: Some("CNY".to_string()),
            total_balance_micro: Some(60_000_000),
            granted_balance_micro: Some(10_000_000),
            topped_up_balance_micro: Some(50_000_000),
            remaining_manual_balance_micro_usd: None,
            monthly_budget_micro_usd: Some(20_000_000),
            today_cost_micro_usd: 100_000,
            month_cost_micro_usd: 500_000,
            fetched_at_ms: Some(bucket + 45_000),
            updated_at_ms: bucket + 45_000,
            account_key: None,
            device_scoped_spend: false,
            cycle_reset_ms: None,
        }],
    };
    storage
        .apply_remote_sync_envelope_v1(&remote_env, bucket + 60_000)
        .expect("apply");

    // 1. Short <= 6h Auto trends on pure-rollup mobile DB must step cleanly to Hourly buckets.
    let trends = storage
        .query_trends(&TrendsQuery {
            filter: AnalyticsFilter {
                start_ms: bucket,
                end_ms: bucket + 3 * HOUR_MS,
                provider_id: None,
                device_id: None,
                tz_offset_minutes: 480,
                all_time: false,
            },
            granularity: TrendGranularity::Auto,
            dimension: StackDimension::Provider,
        })
        .expect("trends");
    assert_eq!(trends.effective_granularity, TrendGranularity::Hourly);

    // 2. Live speed active within 3m of rollup update, then decays cleanly to empty after 3m.
    let ov_active = storage
        .query_mobile_overview(
            &AnalyticsFilter {
                start_ms: bucket,
                end_ms: bucket + 120_000,
                provider_id: None,
                device_id: None,
                tz_offset_minutes: 480,
                all_time: false,
            },
            bucket + 120_000,
        )
        .expect("ov active");
    assert_eq!(ov_active.live_model_speeds.len(), 1);
    let claude_prov = ov_active
        .providers
        .iter()
        .find(|p| p.provider_id == "claude_code")
        .expect("claude row");
    assert_eq!(claude_prov.active_window_label.as_deref(), Some("5h 滚动窗口"));

    let ov_idle = storage
        .query_mobile_overview(
            &AnalyticsFilter {
                start_ms: bucket,
                end_ms: bucket + 600_000,
                provider_id: None,
                device_id: None,
                tz_offset_minutes: 480,
                all_time: false,
            },
            bucket + 600_000,
        )
        .expect("ov idle");
    assert!(ov_idle.live_model_speeds.is_empty());

    // 3. Monthly / Statistics query includes remote subscription monthly fee & computes ROI.
    let monthly = storage
        .query_monthly(&MonthlyQuery {
            year: 2026,
            month: 11,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: 480,
            start_ms: None,
            end_ms: None,
        })
        .expect("monthly");
    assert_eq!(monthly.subscription_monthly_fee_micro_usd, 100_000_000);
    let roi = monthly.roi_multiplier.expect("roi present");
    assert!((roi - 2.0).abs() < 0.01);

    // 4. Official balance ingest + manual PAYG rollup deduction + envelope export round-trip.
    let ds_applied = storage
        .apply_official_balance_payload(
            "deepseek_harness",
            "https://api.deepseek.com/user/balance",
            r#"{"balance_infos":[{"currency":"CNY","total_balance":"42.50","granted_balance":"2.50","topped_up_balance":"40.00"}]}"#,
            None,
            bucket + 65_000,
        )
        .expect("ds balance");
    assert_eq!(ds_applied.balance.total_balance_micro, Some(42_500_000));

    storage
        .upsert_payg_account(&PaygAccount {
            account_id: "manual_claude".to_string(),
            provider_id: "claude_code".to_string(),
            account_name: "Manual Prepaid".to_string(),
            enabled: true,
            manual_balance_micro_usd: Some(300_000_000),
            balance_anchor_ms: Some(bucket),
            monthly_budget_micro_usd: None,
            is_auto: false,
            updated_at_ms: bucket + 70_000,
        })
        .expect("upsert payg");
    let payg_list = storage
        .query_payg_accounts(bucket + 120_000, 480)
        .expect("query payg");
    let manual = payg_list
        .iter()
        .find(|p| p.account.account_id == "manual_claude")
        .expect("manual payg");
    assert_eq!(manual.remaining_manual_balance_micro_usd, Some(100_000_000));

    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "minimax_code".to_string(),
            window_name: "5h".to_string(),
            used_percent: 30.0,
            window_minutes: Some(300),
            resets_at_ms: Some(bucket + 5 * HOUR_MS),
            observed_at_ms: bucket + 65_000,
            source: Some("official_api".to_string()),
            plan_hint: Some("MiniMax Coding Plan".to_string()),
            account_key: None,
        }])
        .expect("obs");
    let env_out = storage
        .build_sync_envelope_v1(0, bucket + 120_000)
        .expect("build env");
    assert!(!env_out.payg_snapshots.is_empty());
}

#[test]
fn synced_payg_spending_follows_beijing_days_and_months() {
    use crate::domain::PaygAccount;

    let storage = Storage::open_in_memory().expect("db");
    let device_id = storage.local_device().expect("device").device_id;
    // 2026-12-01 00:00 in Beijing is still November 30 in UTC.
    let midnight = Utc
        .with_ymd_and_hms(2026, 11, 30, 16, 0, 0)
        .single()
        .expect("ts")
        .timestamp_millis();
    let event = |session: &str, timestamp_ms: i64| NormalizedUsageEvent {
        event_id: compute_event_id("claude_code", session, "m", timestamp_ms),
        device_id: device_id.clone(),
        provider_id: "claude_code".to_string(),
        session_id: session.to_string(),
        project_label: "app".to_string(),
        model_id: "claude-sonnet-4-5".to_string(),
        timestamp_ms,
        input_tokens: 100_000,
        output_tokens: 20_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: None,
        ttft_ms: None,
        output_tps: None,
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    storage
        .upsert_payg_account(&PaygAccount {
            account_id: "claude".to_string(),
            provider_id: "claude_code".to_string(),
            account_name: "Claude API".to_string(),
            enabled: true,
            manual_balance_micro_usd: None,
            balance_anchor_ms: None,
            monthly_budget_micro_usd: None,
            is_auto: false,
            updated_at_ms: midnight,
        })
        .expect("account");
    let spending = |now_ms: i64| {
        let sent = storage
            .build_sync_envelope_v1(0, now_ms)
            .expect("envelope")
            .payg_snapshots;
        let account = sent
            .iter()
            .find(|p| p.account_id == "claude")
            .expect("account");
        (account.today_cost_micro_usd, account.month_cost_micro_usd)
    };

    storage
        .ingest_events_with_cursor(&[event("before", midnight - HOUR_MS / 2)], None, &[])
        .expect("ingest");
    let (one, month) = spending(midnight - 1);
    assert!(one > 0);
    assert_eq!(month, one);
    // At midnight both start over, not at eight in the morning.
    assert_eq!(spending(midnight), (0, 0));

    storage
        .ingest_events_with_cursor(&[event("after", midnight + HOUR_MS / 2)], None, &[])
        .expect("ingest");
    assert_eq!(spending(midnight + 7 * HOUR_MS), (one, one));
    assert_eq!(spending(midnight + 9 * HOUR_MS), (one, one));
    assert_eq!(spending(midnight + 25 * HOUR_MS), (0, one));
}

#[test]
fn models_report_allocates_remote_synced_subscription_fees_on_mobile() {
    use crate::domain::{SyncEnvelopeV1, SyncHourlyDelta, SyncSubscriptionSnapshot};

    let storage = Storage::open_in_memory().expect("db");
    let bucket = chrono::Utc
        .with_ymd_and_hms(2026, 11, 16, 4, 0, 0)
        .single()
        .expect("ts")
        .timestamp_millis();

    let env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "pc-workstation".to_string(),
        device_display_name: "Workstation".to_string(),
        generated_at_ms: bucket + 60_000,
        since_watermark_ms: 0,
        hourly_deltas: vec![
            SyncHourlyDelta {
                provider_id: "claude_code".to_string(),
                model_id: "claude-sonnet-4-5".to_string(),
                bucket_start_ms: bucket,
                request_count: 8,
                observable_step_count: 0,
                input_tokens: 80_000,
                output_tokens: 15_000,
                cache_read_tokens: 20_000,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 30_000_000,
                cache_saved_micro_usd: 10_000,
                total_duration_ms: 12_000,
                tps_sample_count: 8,
                tps_sum: 560.0,
                max_output_tps: 80.0,
                updated_at_ms: bucket + 50_000,
            },
            SyncHourlyDelta {
                provider_id: "claude_code".to_string(),
                model_id: "claude-opus-4-1".to_string(),
                bucket_start_ms: bucket,
                request_count: 4,
                observable_step_count: 0,
                input_tokens: 20_000,
                output_tokens: 5_000,
                cache_read_tokens: 10_000,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 70_000_000,
                cache_saved_micro_usd: 5_000,
                total_duration_ms: 8_000,
                tps_sample_count: 4,
                tps_sum: 200.0,
                max_output_tps: 60.0,
                updated_at_ms: bucket + 50_000,
            },
        ],
        // Two windows belonging to the same synced (device_id, plan_id) must dedupe rather than double-count.
        subscription_snapshots: vec![
            SyncSubscriptionSnapshot {
                plan_id: "claude_max_5x".to_string(),
                provider_id: "claude_code".to_string(),
                plan_name: "Claude Max 5x".to_string(),
                window_id: "5h".to_string(),
                window_label: "5h 滚动窗口".to_string(),
                used_percent: 42.0,
                resets_at_ms: Some(bucket + 4 * HOUR_MS),
                source: "official_api".to_string(),
                monthly_fee_micro_usd: 100_000_000,
                account_key: None,
                observed_at_ms: None,
                changed_at_ms: None,
            },
            SyncSubscriptionSnapshot {
                plan_id: "claude_max_5x".to_string(),
                provider_id: "claude_code".to_string(),
                plan_name: "Claude Max 5x".to_string(),
                window_id: "7d".to_string(),
                window_label: "7d 周额度".to_string(),
                used_percent: 18.0,
                resets_at_ms: Some(bucket + 5 * DAY_MS),
                source: "official_api".to_string(),
                monthly_fee_micro_usd: 100_000_000,
                account_key: None,
                observed_at_ms: None,
                changed_at_ms: None,
            },
        ],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_envelope_v1(&env, bucket + 60_000)
        .expect("apply");

    let filter = AnalyticsFilter {
        start_ms: bucket,
        end_ms: bucket + 2 * HOUR_MS,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let report = storage.query_models_pricing(&filter).expect("models");
    assert_eq!(report.subscription_allocations.len(), 1);
    let alloc = &report.subscription_allocations[0];
    assert_eq!(alloc.provider_id, "claude_code");
    assert_eq!(alloc.monthly_fee_micro_usd, 100_000_000);
    assert_eq!(alloc.plan_names, vec!["Claude Max 5x".to_string()]);
    assert_eq!(
        alloc.period_fee_micro_usd,
        super::monthly::prorate_monthly_fee(100_000_000, filter.start_ms, filter.end_ms)
    );
    let sum_allocated: i64 = report
        .rows
        .iter()
        .map(|r| r.subscription_cost_micro_usd.expect("allocated"))
        .sum();
    assert_eq!(sum_allocated, alloc.period_fee_micro_usd);
}

#[test]
fn query_active_sessions_idle_fast_path_and_active_accuracy() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let dev_id = storage.local_device().expect("device").device_id;
    let now_ms = 1_800_000_000_000i64;

    // Historical event > 15m ago: active_sessions fast probe returns empty cleanly.
    let stale_ev = NormalizedUsageEvent {
        event_id: compute_event_id("claude_code", "sess-stale", "m1", now_ms - 3_600_000),
        device_id: dev_id.clone(),
        provider_id: "claude_code".to_string(),
        session_id: "sess-stale".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "claude-sonnet-4-5".to_string(),
        timestamp_ms: now_ms - 3_600_000,
        input_tokens: 1_000,
        output_tokens: 200,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_500),
        ttft_ms: None,
        output_tps: Some(80.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[stale_ev], None, &[])
        .expect("ingest stale");
    let idle_tray = storage.query_tray_summary(now_ms, 480).expect("idle tray");
    assert!(idle_tray.active_sessions.is_empty());
    assert_eq!(idle_tray.latest_output_tps, Some(80.0));
    assert!(idle_tray.live_model_speeds.is_empty());

    // Add a live session with an earlier turn 2 hours ago + fresh turn 10s ago.
    let active_early = NormalizedUsageEvent {
        event_id: compute_event_id("codex", "sess-live", "m1", now_ms - 7_200_000),
        device_id: dev_id.clone(),
        provider_id: "codex".to_string(),
        session_id: "sess-live".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "gpt-5.4".to_string(),
        timestamp_ms: now_ms - 7_200_000,
        input_tokens: 500,
        output_tokens: 100,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_000),
        ttft_ms: None,
        output_tps: Some(50.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    let active_recent = NormalizedUsageEvent {
        event_id: compute_event_id("codex", "sess-live", "m2", now_ms - 10_000),
        device_id: dev_id,
        provider_id: "codex".to_string(),
        session_id: "sess-live".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "gpt-5.4".to_string(),
        timestamp_ms: now_ms - 10_000,
        input_tokens: 1_500,
        output_tokens: 300,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(2_000),
        ttft_ms: None,
        output_tps: Some(120.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[active_early, active_recent], None, &[])
        .expect("ingest active");

    let live_tray = storage.query_tray_summary(now_ms, 480).expect("live tray");
    assert_eq!(live_tray.active_sessions.len(), 1);
    let sess = &live_tray.active_sessions[0];
    assert_eq!(sess.activity_state, "active");
    assert_eq!(sess.request_count, 2);
    assert_eq!(sess.total_tokens, 2_400);
    assert_eq!(sess.started_at_ms, now_ms - 7_200_000);
    assert_eq!(live_tray.live_model_speeds.len(), 1);
}

#[test]
fn today_hourly_pulse_breaks_down_by_provider_and_model_with_24_aligned_hours() {
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("device").device_id;
    let tz_offset_minutes = 480;
    // 2026-11-17 local (+8):
    //   02:15 local -> 2026-11-16T18:15:00Z
    //   05:30 local -> 2026-11-16T21:30:00Z
    //   09:00 local -> 2026-11-17T01:00:00Z (now_ms)
    let ts_h2 = Utc
        .with_ymd_and_hms(2026, 11, 16, 18, 15, 0)
        .single()
        .expect("valid date")
        .timestamp_millis();
    let ts_h5 = Utc
        .with_ymd_and_hms(2026, 11, 16, 21, 30, 0)
        .single()
        .expect("valid date")
        .timestamp_millis();
    let now_ms = Utc
        .with_ymd_and_hms(2026, 11, 17, 1, 0, 0)
        .single()
        .expect("valid date")
        .timestamp_millis();

    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s1", "m1", ts_h2),
            device_id: dev.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s1".to_string(),
            project_label: "app".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: ts_h2,
            input_tokens: 1_000,
            output_tokens: 500,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(50.0),
            estimated_cost_micro_usd: 1_200,
            cache_saved_micro_usd: 0,
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("codex", "s2", "m2", ts_h5),
            device_id: dev.clone(),
            provider_id: "codex".to_string(),
            session_id: "s2".to_string(),
            project_label: "cli".to_string(),
            model_id: "gpt-5.3-codex".to_string(),
            timestamp_ms: ts_h5,
            input_tokens: 4_000,
            output_tokens: 1_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: false,
            duration_ms: Some(1_000),
            ttft_ms: None,
            output_tps: Some(80.0),
            estimated_cost_micro_usd: 3_400,
            cache_saved_micro_usd: 0,
        },
        // Observable-only event with 0 tokens must be excluded from token series
        NormalizedUsageEvent {
            event_id: compute_event_id("antigravity", "s3", "m3", ts_h5 + 60_000),
            device_id: dev,
            provider_id: "antigravity".to_string(),
            session_id: "s3".to_string(),
            project_label: "agt".to_string(),
            model_id: "antigravity-default".to_string(),
            timestamp_ms: ts_h5 + 60_000,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            observable_only: true,
            duration_ms: None,
            ttft_ms: None,
            output_tps: None,
            estimated_cost_micro_usd: 0,
            cache_saved_micro_usd: 0,
        },
    ];
    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");

    let filter = AnalyticsFilter {
        start_ms: now_ms - 9 * HOUR_MS,
        end_ms: now_ms,
        provider_id: None,
        device_id: None,
        tz_offset_minutes,
        all_time: false,
    };
    let ov = storage.query_overview(&filter, now_ms).expect("overview");

    assert_eq!(ov.today_hourly_provider_series.len(), 2);
    assert_eq!(ov.today_hourly_provider_series[0].key, "codex");
    assert_eq!(
        ov.today_hourly_provider_series[0].provider_id.as_deref(),
        Some("codex")
    );
    assert_eq!(ov.today_hourly_provider_series[0].total_tokens, 5_000);
    assert_eq!(ov.today_hourly_provider_series[1].key, "claude_code");
    assert_eq!(
        ov.today_hourly_provider_series[1].provider_id.as_deref(),
        Some("claude_code")
    );
    assert_eq!(ov.today_hourly_provider_series[1].total_tokens, 1_500);

    assert_eq!(ov.today_hourly_model_series.len(), 2);
    assert_eq!(ov.today_hourly_model_series[0].key, "gpt-5.3-codex");
    assert_eq!(
        ov.today_hourly_model_series[0].provider_id.as_deref(),
        Some("codex")
    );
    assert_eq!(ov.today_hourly_model_series[0].points.len(), 24);
    assert_eq!(ov.today_hourly_model_series[0].points[5].tokens, 5_000);
    assert_eq!(ov.today_hourly_model_series[0].points[5].cost_micro_usd, 3_400);
    assert_eq!(ov.today_hourly_model_series[0].points[5].requests, 1);

    assert_eq!(ov.today_hourly_model_series[1].key, "claude-sonnet-4-5");
    assert_eq!(
        ov.today_hourly_model_series[1].provider_id.as_deref(),
        Some("claude_code")
    );
    assert_eq!(ov.today_hourly_model_series[1].points.len(), 24);
    assert_eq!(ov.today_hourly_model_series[1].points[2].tokens, 1_500);

    let model_trends = storage
        .query_trends(&TrendsQuery {
            filter: filter.clone(),
            granularity: TrendGranularity::Hourly,
            dimension: StackDimension::Model,
        })
        .expect("model trends");
    assert_eq!(model_trends.series.len(), 2);
    assert_eq!(model_trends.series[0].key, "gpt-5.3-codex");
    assert_eq!(
        model_trends.series[0].provider_id.as_deref(),
        Some("codex")
    );
    assert_eq!(model_trends.series[1].key, "claude-sonnet-4-5");
    assert_eq!(
        model_trends.series[1].provider_id.as_deref(),
        Some("claude_code")
    );

    for s in ov
        .today_hourly_provider_series
        .iter()
        .chain(ov.today_hourly_model_series.iter())
    {
        for (idx, pt) in s.points.iter().enumerate() {
            assert_eq!(pt.bucket_start_ms, ov.today_hourly_pulse[idx].bucket_start_ms);
        }
    }
}

fn remote_bucket(bucket_start_ms: i64, updated_at_ms: i64) -> crate::domain::SyncHourlyDelta {
    crate::domain::SyncHourlyDelta {
        provider_id: "codex".to_string(),
        model_id: "gpt-6.3-astra".to_string(),
        bucket_start_ms,
        request_count: 2,
        observable_step_count: 0,
        input_tokens: 1_000,
        output_tokens: 200,
        cache_read_tokens: 300,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        estimated_cost_micro_usd: 5_000,
        cache_saved_micro_usd: 0,
        total_duration_ms: 4_000,
        tps_sample_count: 2,
        tps_sum: 100.0,
        max_output_tps: 60.0,
        updated_at_ms,
    }
}

fn receive_remote_buckets(
    storage: &Storage,
    hourly_deltas: Vec<crate::domain::SyncHourlyDelta>,
    replace_all_rollups: bool,
    now_ms: i64,
) {
    storage
        .apply_remote_sync_envelope_v1(
            &crate::domain::SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "remote-mbp".to_string(),
                device_display_name: "MacBook Pro".to_string(),
                generated_at_ms: now_ms,
                since_watermark_ms: 0,
                hourly_deltas,
                subscription_snapshots: Vec::new(),
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups,
                payg_snapshots: Vec::new(),
            },
            now_ms,
        )
        .expect("apply remote");
}

#[test]
fn work_on_another_device_is_listed_with_its_usage_today() {
    // 10:20 in UTC+8.
    let now_ms = 1_798_509_600_000_i64 + 20 * 60_000;
    let hour = now_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let mut older_model = remote_bucket(hour - 3 * HOUR_MS, now_ms - 3 * HOUR_MS);
    older_model.model_id = "gpt-6".to_string();
    let storage = Storage::open_in_memory().expect("db");
    receive_remote_buckets(
        &storage,
        vec![
            remote_bucket(hour, now_ms - 30_000),
            remote_bucket(hour - 2 * HOUR_MS, now_ms - 2 * HOUR_MS),
            older_model,
        ],
        false,
        now_ms,
    );
    let own = NormalizedUsageEvent {
        event_id: "own".to_string(),
        device_id: storage.local_device().expect("device").device_id,
        provider_id: "claude_code".to_string(),
        session_id: "s1".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "claude-opus-5-5".to_string(),
        timestamp_ms: now_ms - 60_000,
        input_tokens: 100,
        output_tokens: 10,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        duration_ms: None,
        ttft_ms: None,
        output_tps: None,
        estimated_cost_micro_usd: 100,
        cache_saved_micro_usd: 0,
        observable_only: false,
    };
    storage.ingest_events_with_cursor(&[own], None, &[]).expect("ingest");

    let tray = storage.query_tray_summary(now_ms, 480).expect("tray");
    assert_eq!(tray.active_sessions.len(), 2);
    let remote = &tray.active_sessions[0];
    assert_eq!(remote.device_name.as_deref(), Some("MacBook Pro"));
    assert_eq!(remote.model_id, "gpt-6.3-astra");
    assert_eq!(remote.session_title, None);
    assert_eq!(remote.activity_state, "active");
    assert_eq!(remote.last_active_at_ms, now_ms - 30_000);
    assert_eq!(remote.request_count, 4);
    assert_eq!(remote.total_tokens, 3_000);
    assert_eq!(remote.latest_output_tps, Some(50.0));
    assert_eq!(tray.active_sessions[1].device_name, None);

    let on_device = |device_id: String| {
        let filter = AnalyticsFilter {
            start_ms: now_ms - 12 * HOUR_MS,
            end_ms: now_ms,
            provider_id: None,
            device_id: Some(device_id),
            tz_offset_minutes: 480,
            all_time: false,
        };
        storage.query_overview(&filter, now_ms).expect("overview").active_sessions
    };
    let local = on_device(storage.local_device().expect("device").device_id);
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].device_name, None);
    let remote = on_device("remote-mbp".to_string());
    assert_eq!(remote.len(), 1);
    assert_eq!(remote[0].model_id, "gpt-6.3-astra");
}

#[test]
fn recalculated_costs_of_another_device_are_not_activity() {
    let hour = 1_798_509_600_000_i64;
    let stopped_at = hour + 10 * 60_000;
    let storage = Storage::open_in_memory().expect("db");
    let past = remote_bucket(hour - 5 * HOUR_MS, hour - 5 * HOUR_MS);
    receive_remote_buckets(
        &storage,
        vec![past.clone(), remote_bucket(hour, stopped_at)],
        false,
        stopped_at,
    );
    let active = |now_ms: i64| {
        storage.query_tray_summary(now_ms, 480).expect("tray").active_sessions
    };
    assert_eq!(active(stopped_at + 60_000).len(), 1);

    let now_ms = hour + 40 * 60_000;
    for replace_all in [false, true] {
        let mut repriced = vec![past.clone(), remote_bucket(hour, 0)];
        for bucket in &mut repriced {
            bucket.estimated_cost_micro_usd = 9_000;
            bucket.updated_at_ms = now_ms;
        }
        receive_remote_buckets(&storage, repriced, replace_all, now_ms);
        assert!(active(now_ms).is_empty());
    }

    // A request moves to another model, then an older snapshot arrives late.
    let mut fewer = remote_bucket(hour, now_ms);
    fewer.request_count -= 1;
    receive_remote_buckets(&storage, vec![fewer], false, now_ms);
    assert!(active(now_ms).is_empty());
    receive_remote_buckets(&storage, vec![remote_bucket(hour, now_ms - 60_000)], false, now_ms);
    assert!(active(now_ms).is_empty());

    receive_remote_buckets(&storage, vec![remote_bucket(hour, now_ms)], false, now_ms);
    assert_eq!(active(now_ms).len(), 1);

    // The device no longer has this usage at all.
    receive_remote_buckets(&storage, vec![past], true, now_ms);
    assert!(active(now_ms).is_empty());
}

#[test]
fn work_synced_before_the_update_is_listed_after_it() {
    let hour = 1_798_509_600_000_i64;
    let now_ms = hour + 20 * 60_000;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("v22.sqlite");
    let storage = Storage::open_file(&path).expect("db");
    receive_remote_buckets(
        &storage,
        vec![remote_bucket(hour - HOUR_MS, hour), remote_bucket(hour, now_ms)],
        false,
        now_ms,
    );
    storage
        .with_conn(|conn| {
            conn.execute_batch(
                "DROP TABLE remote_activity; DELETE FROM schema_migrations WHERE version >= 23;",
            )?;
            Ok(())
        })
        .expect("rewind to v22");
    drop(storage);

    let work = Storage::open_file(&path)
        .expect("migrate")
        .query_tray_summary(now_ms, 480)
        .expect("tray")
        .active_sessions;
    assert_eq!(work.len(), 1);
    assert_eq!((work[0].last_active_at_ms, work[0].latest_output_tps), (now_ms, Some(50.0)));
}

#[test]
fn remote_usage_and_speed_do_not_carry_over_midnight() {
    // Midnight in UTC+8.
    let midnight = 1_798_560_000_000_i64;
    let storage = Storage::open_in_memory().expect("db");
    receive_remote_buckets(
        &storage,
        vec![remote_bucket(midnight - HOUR_MS, midnight - 2 * 60_000)],
        false,
        midnight - 60_000,
    );
    let work = |now_ms: i64| {
        let mut work = storage.query_tray_summary(now_ms, 480).expect("tray").active_sessions;
        assert_eq!(work.len(), 1);
        work.remove(0)
    };
    let before = work(midnight + 60_000);
    assert_eq!((before.total_tokens, before.activity_state.as_str()), (0, "recent"));

    let now_ms = midnight + 5 * 60_000;
    let mut first = remote_bucket(midnight, now_ms);
    first.tps_sum = 20.0;
    receive_remote_buckets(&storage, vec![first], false, now_ms);
    let today = work(now_ms);
    assert_eq!((today.total_tokens, today.request_count), (1_500, 2));
    assert_eq!(today.latest_output_tps, Some(10.0));
}

#[test]
fn heatmap_keeps_recent_days_outside_an_older_range() {
    let storage = Storage::open_in_memory().expect("db");
    let device_id = storage.local_device().expect("device").device_id;
    let noon = |days_ago: i64| {
        (Utc::now() - chrono::Duration::days(days_ago))
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .expect("noon")
            .and_utc()
            .timestamp_millis()
    };
    let events: Vec<_> = [40, 10]
        .into_iter()
        .map(|days_ago| {
            let ts = noon(days_ago);
            NormalizedUsageEvent {
                event_id: compute_event_id("codex", "s", "m", ts),
                device_id: device_id.clone(),
                provider_id: "codex".to_string(),
                session_id: "s".to_string(),
                project_label: "app".to_string(),
                model_id: "m".to_string(),
                timestamp_ms: ts,
                input_tokens: 1_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                observable_only: false,
                duration_ms: None,
                ttft_ms: None,
                output_tps: None,
                estimated_cost_micro_usd: 0,
                cache_saved_micro_usd: 0,
            }
        })
        .collect();
    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");

    let report = storage
        .query_monthly(&MonthlyQuery {
            year: 2026,
            month: 1,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: 0,
            start_ms: Some(noon(45)),
            end_ms: Some(noon(35)),
        })
        .expect("monthly");
    assert_eq!(
        report.heatmap_end_date,
        Utc::now().format("%Y-%m-%d").to_string()
    );
    assert_eq!(report.heatmap_365d.len(), 2);
    // The figures still cover only the range.
    assert_eq!(report.daily_ledger.len(), 1);
    assert_eq!(report.month_total_tokens, 1_000);
}
