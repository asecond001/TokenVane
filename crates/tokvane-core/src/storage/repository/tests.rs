use super::*;
use crate::domain::compute_event_id;
use tempfile::tempdir;

#[test]
fn wal_mode_and_device_bootstrap_work_on_file_db() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("tokenvane.db");
    let storage = Storage::open_file(&db_path).expect("open db");

    let device = storage.local_device().expect("device");
    assert!(!device.device_id.is_empty());

    storage
        .with_conn(|conn| {
            let mode: String =
                conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
            assert_eq!(mode.to_ascii_lowercase(), "wal");
            Ok(())
        })
        .expect("wal check");
}

#[test]
fn ingestion_is_strictly_idempotent_across_duplicate_replays() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let device = storage.local_device().expect("device");
    let ts = 1_760_000_000_000i64;

    let ev = NormalizedUsageEvent {
        event_id: compute_event_id("claude_code", "sess-1", "msg-1", ts),
        device_id: device.device_id.clone(),
        provider_id: "claude_code".to_string(),
        session_id: "sess-1".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "claude-sonnet-4-5".to_string(),
        timestamp_ms: ts,
        input_tokens: 1_000_000,
        output_tokens: 500_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(2_000),
        ttft_ms: Some(350),
        output_tps: Some(250.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };

    let first = storage
        .ingest_events_with_cursor(std::slice::from_ref(&ev), None, &[])
        .expect("first ingest");
    assert_eq!(first.inserted, 1);
    assert_eq!(first.deduplicated, 0);

    let second = storage
        .ingest_events_with_cursor(&[ev], None, &[])
        .expect("second ingest");
    assert_eq!(second.inserted, 0);
    assert_eq!(second.deduplicated, 1);

    storage
        .with_conn(|conn| {
            let (req_count, cost): (i64, i64) = conn.query_row(
                "SELECT SUM(request_count), SUM(estimated_cost_micro_usd) FROM usage_hourly_rollups",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(req_count, 1);
            // 1M input ($3) + 0.5M output ($7.5) = $10.50 = 10_500_000 micro-USD
            assert_eq!(cost, 10_500_000);
            Ok(())
        })
        .expect("rollup counts verified");
}

#[test]
fn sync_envelope_v1_contains_only_desensitized_aggregates() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let device = storage.local_device().expect("device");
    let ts = 1_760_000_000_000i64;
    let ev = NormalizedUsageEvent {
        event_id: compute_event_id("codex", "secret-session", "step-1", ts),
        device_id: device.device_id,
        provider_id: "codex".to_string(),
        session_id: "secret-session".to_string(),
        project_label: "secret-project".to_string(),
        model_id: "gpt-5-codex".to_string(),
        timestamp_ms: ts,
        input_tokens: 2000,
        output_tokens: 500,
        cache_read_tokens: 1000,
        cache_write_tokens: 0,
        reasoning_tokens: 100,
        observable_only: false,
        duration_ms: Some(1500),
        ttft_ms: None,
        output_tps: Some(40.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[ev], None, &[])
        .expect("ingest");

    let env = storage
        .build_sync_envelope_v1(0, ts + 60_000)
        .expect("build envelope");
    assert_eq!(env.schema_version, 1);
    assert_eq!(env.hourly_deltas.len(), 1);
    let serialized = serde_json::to_string(&env).expect("serialize");
    assert!(!serialized.contains("secret-session"));
    assert!(!serialized.contains("secret-project"));
}

#[test]
fn fresh_install_has_zero_subscriptions_and_default_bg_preferences() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let plans = storage.list_subscription_plans().expect("plans");
    assert!(plans.is_empty());

    let prefs = storage.get_preferences().expect("prefs");
    assert_eq!(prefs.bg_mode, "none");
    assert_eq!(prefs.bg_image_path, None);
    assert_eq!(prefs.bg_preset_id, "aurora_slate");
    assert!((prefs.bg_opacity - 0.18).abs() < 1e-6);
    assert_eq!(prefs.bg_blur_px, 16);
}

#[test]
fn preferences_bg_roundtrip_and_subscription_delete_work() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let mut prefs = storage.get_preferences().expect("prefs");
    prefs.bg_mode = "gradient".to_string();
    prefs.bg_image_path = Some("wallpaper_123.png".to_string());
    prefs.bg_preset_id = "midnight_indigo".to_string();
    prefs.bg_opacity = 0.42;
    prefs.bg_blur_px = 24;
    storage.update_preferences(&prefs).expect("update prefs");

    let reloaded = storage.get_preferences().expect("reloaded prefs");
    assert_eq!(reloaded.bg_mode, "gradient");
    assert_eq!(
        reloaded.bg_image_path.as_deref(),
        Some("wallpaper_123.png")
    );
    assert_eq!(reloaded.bg_preset_id, "midnight_indigo");
    assert!((reloaded.bg_opacity - 0.42).abs() < 1e-6);
    assert_eq!(reloaded.bg_blur_px, 24);

    let plan = SubscriptionPlan {
        plan_id: "custom_claude".to_string(),
        provider_id: "claude_code".to_string(),
        plan_name: "My Claude Plan".to_string(),
        enabled: true,
        monthly_fee_micro_usd: 20_000_000,
        windows: vec![],
        is_user_configured: false,
        auto_source: None,
        updated_at_ms: 1_760_000_000_000,
    };
    storage.upsert_subscription_plan(&plan).expect("upsert plan");
    let list = storage.list_subscription_plans().expect("list plans");
    assert_eq!(list.len(), 1);
    assert!(list[0].is_user_configured);

    storage
        .delete_subscription_plan("custom_claude")
        .expect("delete plan");
    assert!(storage
        .list_subscription_plans()
        .expect("empty")
        .is_empty());
}

#[test]
fn v1_to_v2_migration_cleans_presets_tps_and_rebuilds_rollups() {
    use crate::domain::QuotaUnit;

    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v1.db");
    let seed_ts = 1_760_000_000_000i64;

    {
        let conn = Connection::open(&db_path).expect("open v1");
        conn.execute_batch(
            r#"
            CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL);
            CREATE TABLE devices (device_id TEXT PRIMARY KEY, device_name TEXT NOT NULL, platform TEXT NOT NULL, created_at_ms INTEGER NOT NULL);
            CREATE TABLE provider_configs (provider_id TEXT PRIMARY KEY, enabled INTEGER NOT NULL, collection_mode TEXT NOT NULL, custom_log_paths_json TEXT NOT NULL, has_credential INTEGER NOT NULL, last_sync_at_ms INTEGER, last_error TEXT, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE ingestion_cursors (source_path TEXT PRIMARY KEY, provider_id TEXT NOT NULL, file_identity TEXT NOT NULL, byte_offset INTEGER NOT NULL, last_line_hash TEXT NOT NULL, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE usage_events (event_id TEXT PRIMARY KEY, device_id TEXT NOT NULL, provider_id TEXT NOT NULL, session_id TEXT NOT NULL, project_label TEXT NOT NULL, model_id TEXT NOT NULL, timestamp_ms INTEGER NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, observable_only INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER, ttft_ms INTEGER, output_tps REAL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE usage_hourly_rollups (device_id TEXT NOT NULL, provider_id TEXT NOT NULL, model_id TEXT NOT NULL, bucket_start_ms INTEGER NOT NULL, request_count INTEGER NOT NULL, observable_step_count INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0, total_duration_ms INTEGER NOT NULL, tps_sample_count INTEGER NOT NULL, tps_sum REAL NOT NULL, max_output_tps REAL NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms));
            CREATE TABLE usage_daily_rollups (device_id TEXT NOT NULL, provider_id TEXT NOT NULL, model_id TEXT NOT NULL, bucket_start_ms INTEGER NOT NULL, request_count INTEGER NOT NULL, observable_step_count INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0, total_duration_ms INTEGER NOT NULL, tps_sample_count INTEGER NOT NULL, tps_sum REAL NOT NULL, max_output_tps REAL NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms));
            CREATE TABLE model_pricing (model_pattern TEXT PRIMARY KEY, provider_id TEXT NOT NULL, input_per_m_micro_usd INTEGER NOT NULL, output_per_m_micro_usd INTEGER NOT NULL, cache_read_per_m_micro_usd INTEGER NOT NULL, cache_write_per_m_micro_usd INTEGER NOT NULL, reasoning_per_m_micro_usd INTEGER NOT NULL, is_user_override INTEGER NOT NULL, effective_from TEXT NOT NULL);
            CREATE TABLE subscription_plans (plan_id TEXT PRIMARY KEY, provider_id TEXT NOT NULL, plan_name TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, monthly_fee_micro_usd INTEGER NOT NULL, windows_json TEXT NOT NULL, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE observed_rate_limits (provider_id TEXT NOT NULL, window_name TEXT NOT NULL, used_percent REAL NOT NULL, window_minutes INTEGER, resets_at_ms INTEGER, observed_at_ms INTEGER NOT NULL, PRIMARY KEY (provider_id, window_name));
            CREATE TABLE app_preferences (id INTEGER PRIMARY KEY CHECK (id = 1), currency TEXT NOT NULL, usd_to_cny_rate TEXT NOT NULL, theme TEXT NOT NULL, minimize_to_tray INTEGER NOT NULL, launch_at_startup INTEGER NOT NULL, otlp_enabled INTEGER NOT NULL, otlp_port INTEGER NOT NULL, device_display_name TEXT NOT NULL, updated_at_ms INTEGER NOT NULL);
            "#,
        )
        .expect("create v1 schema");

        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, ?1)",
            params![seed_ts],
        )
        .expect("v1 version");
        conn.execute(
            "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('dev-1', 'win', 'windows', ?1)",
            params![seed_ts],
        )
        .expect("device");
        conn.execute(
            "INSERT INTO app_preferences (id, currency, usd_to_cny_rate, theme, minimize_to_tray, launch_at_startup, otlp_enabled, otlp_port, device_display_name, updated_at_ms) VALUES (1, 'USD', '7.25', 'dark', 1, 0, 0, 4318, 'win', ?1)",
            params![seed_ts],
        )
        .expect("prefs");

        let default_windows = serde_json::to_string(&vec![
            SubscriptionWindowRule {
                window_id: "5h".to_string(),
                label: "5h 滚动窗口".to_string(),
                duration_hours: 5,
                rolling: true,
                unit: QuotaUnit::MicroUsd,
                limit_value: 15_000_000,
                warning_percent: 80,
                critical_percent: 95,
            },
            SubscriptionWindowRule {
                window_id: "7d".to_string(),
                label: "7d 周额度".to_string(),
                duration_hours: 168,
                rolling: true,
                unit: QuotaUnit::MicroUsd,
                limit_value: 75_000_000,
                warning_percent: 80,
                critical_percent: 95,
            },
        ])
        .expect("windows json");

        // Untouched v0.1.0 preset within 5_000 ms of device seed -> must be deleted
        conn.execute(
            "INSERT INTO subscription_plans (plan_id, provider_id, plan_name, enabled, monthly_fee_micro_usd, windows_json, updated_at_ms) VALUES ('claude_pro', 'claude_code', 'Claude Pro ($20/mo)', 1, 20000000, ?1, ?2)",
            params![default_windows, seed_ts + 200],
        )
        .expect("untouched preset");

        // Customized v0.1.0 manual preset (fee altered) -> preserved at v2, then purged at v11 with all manual plans
        conn.execute(
            "INSERT INTO subscription_plans (plan_id, provider_id, plan_name, enabled, monthly_fee_micro_usd, windows_json, updated_at_ms) VALUES ('codex_plus', 'codex', 'ChatGPT Plus / Codex ($20/mo)', 1, 25000000, ?1, ?2)",
            params![default_windows, seed_ts + 200],
        )
        .expect("customized preset");

        // Valid event + fast distorted event + tiny output event
        conn.execute(
            "INSERT INTO usage_events VALUES ('ev-ok', 'dev-1', 'claude_code', 's1', 'proj', 'claude-sonnet-4-5', ?1, 100, 100, 0, 0, 0, 0, 2000, NULL, 50.0, 1000, 0)",
            params![seed_ts],
        )
        .expect("ev-ok");
        conn.execute(
            "INSERT INTO usage_events VALUES ('ev-fast', 'dev-1', 'claude_code', 's1', 'proj', 'claude-sonnet-4-5', ?1, 100, 500, 0, 0, 0, 0, 10, NULL, 50000.0, 2000, 0)",
            params![seed_ts + 1_000],
        )
        .expect("ev-fast");
        conn.execute(
            "INSERT INTO usage_events VALUES ('ev-tiny', 'dev-1', 'claude_code', 's1', 'proj', 'claude-sonnet-4-5', ?1, 100, 4, 0, 0, 0, 0, 500, NULL, 8.0, 500, 0)",
            params![seed_ts + 2_000],
        )
        .expect("ev-tiny");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v1 -> v2");
    let plans = storage.list_subscription_plans().expect("plans");
    assert!(
        plans.is_empty(),
        "v1 -> current schema migration must purge untouched v0.1.0 presets at v2 and manual plans at v11"
    );

    let prefs = storage.get_preferences().expect("prefs");
    assert_eq!(prefs.bg_mode, "none");
    assert_eq!(prefs.theme, "dark");
    assert!(prefs.auto_sync_pricing);
    assert!(prefs.exchange_rate_auto);

    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);

            let ok_tps: Option<f64> = conn.query_row(
                "SELECT output_tps FROM usage_events WHERE event_id = 'ev-ok'",
                [],
                |r| r.get(0),
            )?;
            let fast_tps: Option<f64> = conn.query_row(
                "SELECT output_tps FROM usage_events WHERE event_id = 'ev-fast'",
                [],
                |r| r.get(0),
            )?;
            let tiny_tps: Option<f64> = conn.query_row(
                "SELECT output_tps FROM usage_events WHERE event_id = 'ev-tiny'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(ok_tps, Some(50.0));
            assert_eq!(fast_tps, None);
            assert_eq!(tiny_tps, None);

            let (h_cnt, h_sum, h_max): (i64, f64, f64) = conn.query_row(
                "SELECT SUM(tps_sample_count), SUM(tps_sum), MAX(max_output_tps) FROM usage_hourly_rollups",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(h_cnt, 1);
            assert!((h_sum - 50.0).abs() < 1e-6);
            assert!((h_max - 50.0).abs() < 1e-6);

            let (d_cnt, d_sum, d_max): (i64, f64, f64) = conn.query_row(
                "SELECT SUM(tps_sample_count), SUM(tps_sum), MAX(max_output_tps) FROM usage_daily_rollups",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(d_cnt, 1);
            assert!((d_sum - 50.0).abs() < 1e-6);
            assert!((d_max - 50.0).abs() < 1e-6);
            Ok(())
        })
        .expect("verify migrated state");
}

#[test]
fn v2_to_v3_migration_preserves_settings_and_adds_sync_columns() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v2.db");
    let seed_ts = 1_760_000_000_000i64;

    {
        let conn = Connection::open(&db_path).expect("open v2");
        conn.execute_batch(
            r#"
            CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL);
            CREATE TABLE devices (device_id TEXT PRIMARY KEY, device_name TEXT NOT NULL, platform TEXT NOT NULL, created_at_ms INTEGER NOT NULL);
            CREATE TABLE provider_configs (provider_id TEXT PRIMARY KEY, enabled INTEGER NOT NULL, collection_mode TEXT NOT NULL, custom_log_paths_json TEXT NOT NULL, has_credential INTEGER NOT NULL, last_sync_at_ms INTEGER, last_error TEXT, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE ingestion_cursors (source_path TEXT PRIMARY KEY, provider_id TEXT NOT NULL, file_identity TEXT NOT NULL, byte_offset INTEGER NOT NULL, last_line_hash TEXT NOT NULL, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE usage_events (event_id TEXT PRIMARY KEY, device_id TEXT NOT NULL, provider_id TEXT NOT NULL, session_id TEXT NOT NULL, project_label TEXT NOT NULL, model_id TEXT NOT NULL, timestamp_ms INTEGER NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, observable_only INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER, ttft_ms INTEGER, output_tps REAL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE usage_hourly_rollups (device_id TEXT NOT NULL, provider_id TEXT NOT NULL, model_id TEXT NOT NULL, bucket_start_ms INTEGER NOT NULL, request_count INTEGER NOT NULL, observable_step_count INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0, total_duration_ms INTEGER NOT NULL, tps_sample_count INTEGER NOT NULL, tps_sum REAL NOT NULL, max_output_tps REAL NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms));
            CREATE TABLE usage_daily_rollups (device_id TEXT NOT NULL, provider_id TEXT NOT NULL, model_id TEXT NOT NULL, bucket_start_ms INTEGER NOT NULL, request_count INTEGER NOT NULL, observable_step_count INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0, total_duration_ms INTEGER NOT NULL, tps_sample_count INTEGER NOT NULL, tps_sum REAL NOT NULL, max_output_tps REAL NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms));
            CREATE TABLE model_pricing (model_pattern TEXT PRIMARY KEY, provider_id TEXT NOT NULL, input_per_m_micro_usd INTEGER NOT NULL, output_per_m_micro_usd INTEGER NOT NULL, cache_read_per_m_micro_usd INTEGER NOT NULL, cache_write_per_m_micro_usd INTEGER NOT NULL, reasoning_per_m_micro_usd INTEGER NOT NULL, is_user_override INTEGER NOT NULL, effective_from TEXT NOT NULL);
            CREATE TABLE subscription_plans (plan_id TEXT PRIMARY KEY, provider_id TEXT NOT NULL, plan_name TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, monthly_fee_micro_usd INTEGER NOT NULL, windows_json TEXT NOT NULL, is_user_configured INTEGER NOT NULL DEFAULT 0, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE observed_rate_limits (provider_id TEXT NOT NULL, window_name TEXT NOT NULL, used_percent REAL NOT NULL, window_minutes INTEGER, resets_at_ms INTEGER, observed_at_ms INTEGER NOT NULL, PRIMARY KEY (provider_id, window_name));
            CREATE TABLE app_preferences (id INTEGER PRIMARY KEY CHECK (id = 1), currency TEXT NOT NULL, usd_to_cny_rate TEXT NOT NULL, theme TEXT NOT NULL, minimize_to_tray INTEGER NOT NULL, launch_at_startup INTEGER NOT NULL, otlp_enabled INTEGER NOT NULL, otlp_port INTEGER NOT NULL, device_display_name TEXT NOT NULL, bg_mode TEXT NOT NULL DEFAULT 'none', bg_image_path TEXT, bg_preset_id TEXT NOT NULL DEFAULT 'aurora_slate', bg_opacity REAL NOT NULL DEFAULT 0.18, bg_blur_px INTEGER NOT NULL DEFAULT 16, updated_at_ms INTEGER NOT NULL);
            "#,
        )
        .expect("create v2 schema");
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, ?1), (2, ?1)",
            params![seed_ts],
        )
        .expect("versions");
        conn.execute(
            "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('dev-2', 'win', 'windows', ?1)",
            params![seed_ts],
        )
        .expect("device");
        conn.execute(
            "INSERT INTO app_preferences (id, currency, usd_to_cny_rate, theme, minimize_to_tray, launch_at_startup, otlp_enabled, otlp_port, device_display_name, bg_mode, bg_preset_id, bg_opacity, bg_blur_px, updated_at_ms) VALUES (1, 'CNY', '7.31', 'light', 1, 0, 0, 4318, 'win', 'gradient', 'ocean', 0.22, 12, ?1)",
            params![seed_ts],
        )
        .expect("prefs");
        conn.execute(
            "INSERT INTO model_pricing VALUES ('claude-sonnet-4-5', 'claude_code', 999, 999, 0, 0, 999, 1, '2026-10-01')",
            [],
        )
        .expect("override pricing");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v2 -> v3");
    let prefs = storage.get_preferences().expect("prefs");
    assert_eq!(prefs.currency, CurrencyCode::Cny);
    assert_eq!(prefs.usd_to_cny_rate, "7.31");
    assert!(prefs.auto_sync_pricing);
    assert!(prefs.exchange_rate_auto);
    assert_eq!(prefs.last_rate_sync_at_ms, None);
    assert_eq!(prefs.last_pricing_sync_at_ms, None);

    let catalog = storage.list_model_pricing().expect("catalog");
    let sonnet = catalog
        .iter()
        .find(|p| p.model_pattern == "claude-sonnet-4-5")
        .expect("sonnet");
    assert!(sonnet.is_user_override);
    assert_eq!(sonnet.input_per_m_micro_usd, 999);
}

#[test]
fn synced_rate_respects_manual_lock_and_preserves_timestamps_across_pref_saves() {
    let storage = Storage::open_in_memory().expect("db");

    // Auto mode updates rate & timestamp
    let changed = storage
        .apply_synced_exchange_rate("7.1852", 1_760_100_000_000)
        .expect("apply rate");
    assert!(changed);
    let mut prefs = storage.get_preferences().expect("prefs");
    assert_eq!(prefs.usd_to_cny_rate, "7.1852");
    assert_eq!(prefs.last_rate_sync_at_ms, Some(1_760_100_000_000));

    // Lock manual rate -> saving UI preferences must not wipe sync timestamp
    prefs.exchange_rate_auto = false;
    prefs.usd_to_cny_rate = "7.35".to_string();
    prefs.last_rate_sync_at_ms = None;
    storage.update_preferences(&prefs).expect("save manual prefs");

    let reloaded = storage.get_preferences().expect("reloaded");
    assert!(!reloaded.exchange_rate_auto);
    assert_eq!(reloaded.usd_to_cny_rate, "7.35");
    assert_eq!(reloaded.last_rate_sync_at_ms, Some(1_760_100_000_000));

    // Subsequent synced rate must be ignored when locked
    let locked_changed = storage
        .apply_synced_exchange_rate("7.10", 1_760_200_000_000)
        .expect("locked noop");
    assert!(!locked_changed);
    let final_prefs = storage.get_preferences().expect("final prefs");
    assert_eq!(final_prefs.usd_to_cny_rate, "7.35");
    assert_eq!(final_prefs.last_rate_sync_at_ms, Some(1_760_100_000_000));
}

#[test]
fn synced_pricing_preserves_user_overrides_and_conditionally_recomputes() {
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("device").device_id;
    let ts = 1_760_000_000_000i64;

    // Add user override on claude-sonnet-4-5 ($2 / $10) and ingest two events:
    // one on overridden claude-sonnet-4-5, one on built-in gpt-5-codex
    storage
        .upsert_model_pricing(&ModelPricingEntry {
            model_pattern: "claude-sonnet-4-5".to_string(),
            provider_id: "claude_code".to_string(),
            input_per_m_micro_usd: 2_000_000,
            output_per_m_micro_usd: 10_000_000,
            cache_read_per_m_micro_usd: 200_000,
            cache_write_per_m_micro_usd: 2_500_000,
            reasoning_per_m_micro_usd: 10_000_000,
            is_user_override: true,
            effective_from: "2026-11-01".to_string(),
        })
        .expect("override");

    let events = vec![
        NormalizedUsageEvent {
            event_id: compute_event_id("claude_code", "s1", "m1", ts),
            device_id: dev.clone(),
            provider_id: "claude_code".to_string(),
            session_id: "s1".to_string(),
            project_label: "app".to_string(),
            model_id: "claude-sonnet-4-5".to_string(),
            timestamp_ms: ts,
            input_tokens: 1_000_000,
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
        },
        NormalizedUsageEvent {
            event_id: compute_event_id("codex", "s2", "m2", ts),
            device_id: dev,
            provider_id: "codex".to_string(),
            session_id: "s2".to_string(),
            project_label: "cli".to_string(),
            model_id: "gpt-5-codex".to_string(),
            timestamp_ms: ts,
            input_tokens: 1_000_000,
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
        },
    ];
    storage
        .ingest_events_with_cursor(&events, None, &[])
        .expect("ingest");

    // Sync catalog changing ONLY unused gemini-3-flash & trying to change overridden sonnet
    let first_remote = vec![
        ModelPricingEntry {
            model_pattern: "claude-sonnet-4-5".to_string(),
            provider_id: "claude_code".to_string(),
            input_per_m_micro_usd: 99_000_000,
            output_per_m_micro_usd: 99_000_000,
            cache_read_per_m_micro_usd: 0,
            cache_write_per_m_micro_usd: 0,
            reasoning_per_m_micro_usd: 99_000_000,
            is_user_override: false,
            effective_from: "2026-11-16".to_string(),
        },
        ModelPricingEntry {
            model_pattern: "gemini-3-flash".to_string(),
            provider_id: "antigravity".to_string(),
            input_per_m_micro_usd: 450_000,
            output_per_m_micro_usd: 2_800_000,
            cache_read_per_m_micro_usd: 45_000,
            cache_write_per_m_micro_usd: 0,
            reasoning_per_m_micro_usd: 2_800_000,
            is_user_override: false,
            effective_from: "2026-11-16".to_string(),
        },
    ];

    let (updated_1, _, recomputed_1) = storage
        .apply_synced_pricing_catalog(&first_remote, ts + 10_000)
        .expect("first sync");
    assert!(updated_1);
    assert_eq!(recomputed_1, 0); // Neither active model's effective pricing changed!

    // Identical second sync short-circuits via hash without updating catalog
    let (updated_2, _, recomputed_2) = storage
        .apply_synced_pricing_catalog(&first_remote, ts + 20_000)
        .expect("second sync");
    assert!(!updated_2);
    assert_eq!(recomputed_2, 0);

    // Now change non-overridden active model gpt-5-codex price -> triggers recompute for 1 event!
    let second_remote = vec![ModelPricingEntry {
        model_pattern: "gpt-5-codex".to_string(),
        provider_id: "codex".to_string(),
        input_per_m_micro_usd: 2_500_000,
        output_per_m_micro_usd: 15_000_000,
        cache_read_per_m_micro_usd: 250_000,
        cache_write_per_m_micro_usd: 0,
        reasoning_per_m_micro_usd: 15_000_000,
        is_user_override: false,
        effective_from: "2026-11-16".to_string(),
    }];
    let (updated_3, _, recomputed_3) = storage
        .apply_synced_pricing_catalog(&second_remote, ts + 30_000)
        .expect("third sync");
    assert!(updated_3);
    assert_eq!(recomputed_3, 1);

    let catalog = storage.list_model_pricing().expect("catalog");
    let sonnet = catalog
        .iter()
        .find(|p| p.model_pattern == "claude-sonnet-4-5")
        .expect("sonnet");
    assert!(sonnet.is_user_override);
    assert_eq!(sonnet.input_per_m_micro_usd, 2_000_000);
}

#[test]
fn v3_to_v4_migration_preserves_data_and_adds_new_tables() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy_v3.db");
    let seed_ts = 1_760_000_000_000i64;

    {
        let conn = Connection::open(&db_path).expect("open v3");
        conn.execute_batch(
            r#"
            CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL);
            CREATE TABLE devices (device_id TEXT PRIMARY KEY, device_name TEXT NOT NULL, platform TEXT NOT NULL, created_at_ms INTEGER NOT NULL);
            CREATE TABLE provider_configs (provider_id TEXT PRIMARY KEY, enabled INTEGER NOT NULL, collection_mode TEXT NOT NULL, custom_log_paths_json TEXT NOT NULL, has_credential INTEGER NOT NULL, last_sync_at_ms INTEGER, last_error TEXT, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE ingestion_cursors (source_path TEXT PRIMARY KEY, provider_id TEXT NOT NULL, file_identity TEXT NOT NULL, byte_offset INTEGER NOT NULL, last_line_hash TEXT NOT NULL, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE usage_events (event_id TEXT PRIMARY KEY, device_id TEXT NOT NULL, provider_id TEXT NOT NULL, session_id TEXT NOT NULL, project_label TEXT NOT NULL, model_id TEXT NOT NULL, timestamp_ms INTEGER NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, observable_only INTEGER NOT NULL DEFAULT 0, duration_ms INTEGER, ttft_ms INTEGER, output_tps REAL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE usage_hourly_rollups (device_id TEXT NOT NULL, provider_id TEXT NOT NULL, model_id TEXT NOT NULL, bucket_start_ms INTEGER NOT NULL, request_count INTEGER NOT NULL, observable_step_count INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0, total_duration_ms INTEGER NOT NULL, tps_sample_count INTEGER NOT NULL, tps_sum REAL NOT NULL, max_output_tps REAL NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms));
            CREATE TABLE usage_daily_rollups (device_id TEXT NOT NULL, provider_id TEXT NOT NULL, model_id TEXT NOT NULL, bucket_start_ms INTEGER NOT NULL, request_count INTEGER NOT NULL, observable_step_count INTEGER NOT NULL DEFAULT 0, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL, cache_write_tokens INTEGER NOT NULL, reasoning_tokens INTEGER NOT NULL, estimated_cost_micro_usd INTEGER NOT NULL, cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0, total_duration_ms INTEGER NOT NULL, tps_sample_count INTEGER NOT NULL, tps_sum REAL NOT NULL, max_output_tps REAL NOT NULL, updated_at_ms INTEGER NOT NULL, PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms));
            CREATE TABLE model_pricing (model_pattern TEXT PRIMARY KEY, provider_id TEXT NOT NULL, input_per_m_micro_usd INTEGER NOT NULL, output_per_m_micro_usd INTEGER NOT NULL, cache_read_per_m_micro_usd INTEGER NOT NULL, cache_write_per_m_micro_usd INTEGER NOT NULL, reasoning_per_m_micro_usd INTEGER NOT NULL, is_user_override INTEGER NOT NULL, effective_from TEXT NOT NULL);
            CREATE TABLE subscription_plans (plan_id TEXT PRIMARY KEY, provider_id TEXT NOT NULL, plan_name TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, monthly_fee_micro_usd INTEGER NOT NULL, windows_json TEXT NOT NULL, is_user_configured INTEGER NOT NULL DEFAULT 0, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE observed_rate_limits (provider_id TEXT PRIMARY KEY, window_name TEXT NOT NULL, used_percent REAL NOT NULL, window_minutes INTEGER, resets_at_ms INTEGER, observed_at_ms INTEGER NOT NULL);
            DROP TABLE IF EXISTS observed_rate_limits;
            CREATE TABLE observed_rate_limits (provider_id TEXT NOT NULL, window_name TEXT NOT NULL, used_percent REAL NOT NULL, window_minutes INTEGER, resets_at_ms INTEGER, observed_at_ms INTEGER NOT NULL, PRIMARY KEY (provider_id, window_name));
            CREATE TABLE app_preferences (id INTEGER PRIMARY KEY CHECK (id = 1), currency TEXT NOT NULL, usd_to_cny_rate TEXT NOT NULL, theme TEXT NOT NULL, minimize_to_tray INTEGER NOT NULL, launch_at_startup INTEGER NOT NULL, otlp_enabled INTEGER NOT NULL, otlp_port INTEGER NOT NULL, device_display_name TEXT NOT NULL, bg_mode TEXT NOT NULL DEFAULT 'none', bg_image_path TEXT, bg_preset_id TEXT NOT NULL DEFAULT 'aurora_slate', bg_opacity REAL NOT NULL DEFAULT 0.18, bg_blur_px INTEGER NOT NULL DEFAULT 16, auto_sync_pricing INTEGER NOT NULL DEFAULT 1, exchange_rate_auto INTEGER NOT NULL DEFAULT 1, last_rate_sync_at_ms INTEGER, last_pricing_sync_at_ms INTEGER, pricing_catalog_hash TEXT, updated_at_ms INTEGER NOT NULL);
            CREATE TABLE remote_sync_meta (meta_key TEXT PRIMARY KEY, meta_value TEXT NOT NULL, updated_at_ms INTEGER NOT NULL);
            "#,
        )
        .expect("v3 schema");

        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (3, ?1)",
            params![seed_ts],
        )
        .expect("v3 version");
        conn.execute(
            "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('dev-v3', 'ws-v3', 'windows', ?1)",
            params![seed_ts],
        )
        .expect("dev");
        conn.execute(
            "INSERT INTO app_preferences (id, currency, usd_to_cny_rate, theme, minimize_to_tray, launch_at_startup, otlp_enabled, otlp_port, device_display_name, updated_at_ms) VALUES (1, 'CNY', '7.20', 'light', 1, 1, 1, 4318, 'ws-v3', ?1)",
            params![seed_ts],
        )
        .expect("prefs");
        conn.execute(
            "INSERT INTO model_pricing VALUES ('deepseek-chat', 'deepseek', 270000, 1100000, 70000, 0, 1100000, 0, '2026-01-01')",
            [],
        )
        .expect("ds pricing");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v3 -> v4");
    let prefs = storage.get_preferences().expect("prefs");
    assert!(prefs.auto_check_updates);
    assert_eq!(prefs.device_display_name, "ws-v3");

    let configs = storage.list_provider_configs().expect("providers");
    assert_eq!(configs.len(), 8);

    let pricing = storage.list_model_pricing().expect("pricing");
    let ds = pricing
        .iter()
        .find(|p| p.model_pattern == "deepseek-chat")
        .expect("ds migrated");
    assert_eq!(ds.provider_id, "deepseek_harness");

    let sync_cfg = storage.get_sync_config_state().expect("sync state");
    assert!(!sync_cfg.enabled);
    assert!(storage
        .list_provider_balances()
        .expect("balances")
        .is_empty());
    assert!(storage
        .list_custom_provider_rules()
        .expect("custom rules")
        .is_empty());
}

#[test]
fn apply_remote_sync_envelope_is_idempotent_and_multi_device_safe() {
    use crate::domain::{SyncEnvelopeV1, SyncHourlyDelta, SyncSubscriptionSnapshot};

    let storage = Storage::open_in_memory().expect("db");
    let ts = 1_760_000_000_000i64;
    let hour = ts.div_euclid(HOUR_MS) * HOUR_MS;
    let env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "macbook-air".to_string(),
        device_display_name: "MacBook Air".to_string(),
        generated_at_ms: ts + 10_000,
        since_watermark_ms: 0,
        hourly_deltas: vec![SyncHourlyDelta {
            provider_id: "kimi_code".to_string(),
            model_id: "kimi-k2-0905-preview".to_string(),
            bucket_start_ms: hour,
            request_count: 4,
            observable_step_count: 0,
            input_tokens: 10_000,
            output_tokens: 2_000,
            cache_read_tokens: 3_000,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            estimated_cost_micro_usd: 150_000,
            cache_saved_micro_usd: 5_000,
            total_duration_ms: 4_000,
            tps_sample_count: 4,
            tps_sum: 200.0,
            max_output_tps: 65.0,
            updated_at_ms: ts + 10_000,
        }],
        subscription_snapshots: vec![SyncSubscriptionSnapshot {
            plan_id: "kimi-pro".to_string(),
            provider_id: "kimi_code".to_string(),
            plan_name: "Kimi Pro".to_string(),
            window_id: "5h".to_string(),
            window_label: "5h 窗口".to_string(),
            used_percent: 33.5,
            resets_at_ms: Some(ts + 3_600_000),
            source: "estimated".to_string(),
            monthly_fee_micro_usd: 0,
            account_key: None,
            observed_at_ms: None,
            changed_at_ms: None,
        }],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        payg_snapshots: Vec::new(),
    };

    let r1 = storage
        .apply_remote_sync_envelope_v1(&env, ts + 11_000)
        .expect("first apply");
    assert_eq!(r1.hourly_buckets_applied, 1);
    assert_eq!(r1.subscription_snapshots_applied, 1);

    // Replay identical envelope must stay idempotent and never double-count daily rollups
    let r2 = storage
        .apply_remote_sync_envelope_v1(&env, ts + 12_000)
        .expect("replay apply");
    assert_eq!(r2.hourly_buckets_applied, 0);

    storage
        .with_conn(|conn| {
            let (h_tok, h_req): (i64, i64) = conn.query_row(
                "SELECT SUM(input_tokens + output_tokens + cache_read_tokens), SUM(request_count) FROM usage_hourly_rollups WHERE device_id = 'macbook-air'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let (d_tok, d_req): (i64, i64) = conn.query_row(
                "SELECT SUM(input_tokens + output_tokens + cache_read_tokens), SUM(request_count) FROM usage_daily_rollups WHERE device_id = 'macbook-air'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!((h_tok, h_req), (15_000, 4));
            assert_eq!((d_tok, d_req), (15_000, 4));
            Ok(())
        })
        .expect("verify rollup totals");

    let devices = storage.list_devices().expect("devices");
    assert!(devices.iter().any(|d| d.device_id == "macbook-air"));
    let remote_snaps = storage
        .list_remote_subscription_snapshots()
        .expect("remote snaps");
    assert_eq!(remote_snaps.len(), 1);
    assert_eq!(remote_snaps[0].device_display_name, "MacBook Air");
}

#[test]
fn auto_subscription_discovery_respects_user_edits_dismissal_and_resets() {
    let storage = Storage::open_in_memory().expect("db");
    let now_ms = Utc::now().timestamp_millis();

    // 1. Fresh DB starts with zero subscriptions (Bug 4 preserves zero-assumption for non-observable providers).
    assert!(storage
        .query_subscriptions(now_ms)
        .expect("initial subs")
        .is_empty());

    // 2. Observed rate-limit from official API creates auto_kimi_code in "我的订阅配置".
    storage
        .upsert_observed_rate_limits(&[
            ObservedRateLimitWindow {
                provider_id: provider_ids::KIMI_CODE.to_string(),
                window_name: "5h".to_string(),
                used_percent: 25.0,
                window_minutes: Some(300),
                resets_at_ms: Some(now_ms + 3_600_000),
                observed_at_ms: now_ms,
                source: Some("official_api".to_string()),
                plan_hint: Some("LEVEL_INTERMEDIATE".to_string()),
                account_key: None,
            },
            ObservedRateLimitWindow {
                provider_id: provider_ids::KIMI_CODE.to_string(),
                window_name: "7d".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(now_ms + 3 * DAY_MS),
                observed_at_ms: now_ms,
                source: Some("official_api".to_string()),
                plan_hint: Some("LEVEL_INTERMEDIATE".to_string()),
                account_key: None,
            },
        ])
        .expect("upsert kimi observed");

    let subs = storage.query_subscriptions(now_ms).expect("subs after api");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].plan.plan_id, "auto_kimi_code");
    assert_eq!(subs[0].plan.auto_source.as_deref(), Some("official_api"));
    // The membership level maps onto the catalog tier, so the name and monthly fee both come
    // from the catalog instead of a hardcoded zero fee.
    assert_eq!(subs[0].plan.plan_name, "Kimi Pro (Allegretto)");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 39_000_000);
    // Only the 2 API-returned windows (5h, 7d) are shown; no fake local 30d estimate is synthesized.
    assert_eq!(subs[0].windows.len(), 2);
    assert_eq!(subs[0].windows[0].source, "official_api");
    assert!((subs[0].windows[0].used_percent - 25.0).abs() < 0.01);
    assert_eq!(subs[0].windows[1].window_id, "7d");
    assert_eq!(subs[0].windows[1].source, "official_api");

    // 3. Deleting an auto-discovered plan soft-dismisses it so future polls do not resurrect it.
    storage
        .delete_subscription_plan("auto_kimi_code")
        .expect("dismiss auto");
    assert!(storage
        .query_subscriptions(now_ms)
        .expect("after dismiss")
        .is_empty());

    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: provider_ids::KIMI_CODE.to_string(),
            window_name: "5h".to_string(),
            used_percent: 30.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms + 5_000,
            source: Some("official_api".to_string()),
            plan_hint: Some("LEVEL_INTERMEDIATE".to_string()),
            account_key: None,
        }])
        .expect("poll while dismissed");
    assert!(storage
        .query_subscriptions(now_ms + 5_000)
        .expect("remains dismissed")
        .is_empty());

    // 4. Re-configuring API key resets dismissal and re-discovers on next fetch.
    storage
        .reset_auto_subscription_dismissal(provider_ids::KIMI_CODE)
        .expect("reset dismissal");
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: provider_ids::KIMI_CODE.to_string(),
            window_name: "5h".to_string(),
            used_percent: 35.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms + 10_000,
            source: Some("official_api".to_string()),
            plan_hint: Some("LEVEL_MAX".to_string()),
            account_key: None,
        }])
        .expect("poll after reset");
    let revived = storage
        .query_subscriptions(now_ms + 10_000)
        .expect("revived");
    assert_eq!(revived.len(), 1);
    assert_eq!(revived[0].plan.plan_name, "Kimi Ultra (Vivace)");
    assert_eq!(revived[0].plan.monthly_fee_micro_usd, 199_000_000);

    // 5. User customization preserves custom plan_name while windows keep refreshing from API.
    let mut custom = revived[0].plan.clone();
    custom.plan_name = "我的 Kimi 专享套餐".to_string();
    custom.monthly_fee_micro_usd = 7_000_000;
    storage
        .upsert_subscription_plan(&custom)
        .expect("customize auto");
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: provider_ids::KIMI_CODE.to_string(),
            window_name: "5h".to_string(),
            used_percent: 50.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms + 20_000,
            source: Some("official_api".to_string()),
            plan_hint: Some("LEVEL_MAX".to_string()),
            account_key: None,
        }])
        .expect("poll after customize");
    let after_edit = storage
        .query_subscriptions(now_ms + 20_000)
        .expect("after edit");
    assert_eq!(after_edit[0].plan.plan_name, "我的 Kimi 专享套餐");
    assert_eq!(after_edit[0].plan.monthly_fee_micro_usd, 7_000_000);
    assert!((after_edit[0].windows[0].used_percent - 50.0).abs() < 0.01);
}

#[test]
fn kimi_auto_plan_without_level_keeps_zero_fee_and_toggle_keeps_it_auto() {
    let storage = Storage::open_in_memory().expect("db");
    let now_ms = Utc::now().timestamp_millis();
    let window = |name: &str, minutes: i64, pct: f64, observed_at_ms: i64, hint: Option<&str>| {
        ObservedRateLimitWindow {
            provider_id: provider_ids::KIMI_CODE.to_string(),
            window_name: name.to_string(),
            used_percent: pct,
            window_minutes: Some(minutes),
            resets_at_ms: Some(observed_at_ms + 3_600_000),
            observed_at_ms,
            source: Some("official_api".to_string()),
            plan_hint: hint.map(ToString::to_string),
            account_key: None,
        }
    };

    // The usages response carries no membership level: never guess a tier price.
    storage
        .upsert_observed_rate_limits(&[
            window("5h", 300, 10.0, now_ms, None),
            window("30d", 43_200, 79.0, now_ms, None),
        ])
        .expect("observe without level");
    let subs = storage.query_subscriptions(now_ms).expect("subs");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].plan.plan_name, "Kimi Code 会员订阅");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 0);

    // Pausing the plan must not freeze it as user-customized, and polling must not resume it.
    storage
        .set_subscription_plan_enabled("auto_kimi_code", false)
        .expect("pause");
    storage
        .upsert_observed_rate_limits(&[window(
            "5h",
            300,
            20.0,
            now_ms + 1_000,
            Some("LEVEL_ADVANCED"),
        )])
        .expect("poll while paused");
    let plans = storage.list_subscription_plans().expect("plans");
    let kimi = plans
        .iter()
        .find(|p| p.plan_id == "auto_kimi_code")
        .expect("kimi plan");
    assert!(!kimi.enabled);
    assert_eq!(kimi.plan_name, "Kimi Max (Allegro)");
    assert_eq!(kimi.monthly_fee_micro_usd, 99_000_000);

    // Resuming keeps following official observations as well.
    storage
        .set_subscription_plan_enabled("auto_kimi_code", true)
        .expect("resume");
    storage
        .upsert_observed_rate_limits(&[window(
            "5h",
            300,
            30.0,
            now_ms + 2_000,
            Some("LEVEL_BASIC"),
        )])
        .expect("poll after resume");
    let subs = storage.query_subscriptions(now_ms + 2_000).expect("subs");
    assert!(subs[0].plan.enabled);
    assert_eq!(subs[0].plan.plan_name, "Kimi Plus (Moderato)");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 19_000_000);

    assert!(storage
        .set_subscription_plan_enabled("missing_plan", true)
        .is_err());
}

#[test]
fn lapsed_kimi_plan_drops_stale_windows_and_shows_free_tier() {
    let storage = Storage::open_in_memory().expect("db");
    let now_ms = Utc::now().timestamp_millis();
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: provider_ids::KIMI_CODE.to_string(),
            window_name: "30d".to_string(),
            used_percent: 79.0,
            window_minutes: Some(43_200),
            resets_at_ms: Some(now_ms - 1_000),
            observed_at_ms: now_ms - 10_000,
            source: Some("official_api".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("paid window");

    // The plan lapsed: the profile reports Free and the usages endpoint returns no windows.
    storage
        .upsert_observed_rate_limits(&[crate::pricing::kimi_profile_tier_hint(
            provider_ids::KIMI_CODE,
            "Free",
            now_ms,
        )])
        .expect("free level");
    storage
        .replace_provider_source_rate_limits(provider_ids::KIMI_CODE, "official_api", &[])
        .expect("empty usages");

    let subs = storage.query_subscriptions(now_ms).expect("subs");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].plan.plan_name, "Kimi Code Free");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 0);
    assert!(subs[0].windows.is_empty());
    assert!(storage
        .list_observed_rate_limits()
        .expect("observed")
        .is_empty());
}

#[test]
fn removing_an_observed_only_provider_hides_its_windows() {
    let storage = Storage::open_in_memory().expect("db");
    let now_ms = Utc::now().timestamp_millis();
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "minimax_code".to_string(),
            window_name: "5h".to_string(),
            used_percent: 20.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms,
            source: Some("official_api".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("observe");
    storage
        .delete_subscription_plan("auto_minimax_code")
        .expect("remove provider row");
    assert!(storage
        .list_observed_rate_limits()
        .expect("observed")
        .iter()
        .all(|o| o.provider_id != "minimax_code"));
    // New observations do not bring the removed row back.
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "minimax_code".to_string(),
            window_name: "5h".to_string(),
            used_percent: 30.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms + 1_000,
            source: Some("official_api".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("observe again");
    assert!(storage
        .query_subscriptions(now_ms + 1_000)
        .expect("subs")
        .iter()
        .all(|s| s.plan.provider_id != "minimax_code" || !s.plan.is_user_configured));
    assert!(storage
        .list_observed_rate_limits()
        .expect("observed")
        .is_empty());
}

#[test]
fn kimi_profile_level_overrides_manual_tier_and_detects_free_accounts() {
    let storage = Storage::open_in_memory().expect("db");
    let now_ms = Utc::now().timestamp_millis();
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: provider_ids::KIMI_CODE.to_string(),
            window_name: "5h".to_string(),
            used_percent: 10.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms,
            source: Some("official_api".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("observe window");

    // The user picks a tier by hand while the level is unknown.
    let mut picked = storage
        .query_subscriptions(now_ms)
        .expect("subs")
        .remove(0)
        .plan;
    picked.plan_name = "Kimi Plus (Moderato)".to_string();
    picked.monthly_fee_micro_usd = 19_000_000;
    storage.upsert_subscription_plan(&picked).expect("manual pick");

    // The profile endpoint reports the real plan: it replaces the manual pick and the plan
    // follows official data again.
    storage
        .upsert_observed_rate_limits(&[crate::pricing::kimi_profile_tier_hint(
            provider_ids::KIMI_CODE,
            "Allegretto",
            now_ms + 1_000,
        )])
        .expect("profile level");
    let subs = storage.query_subscriptions(now_ms + 1_000).expect("subs");
    assert_eq!(subs[0].plan.plan_name, "Kimi Pro (Allegretto)");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 39_000_000);
    // The hint row is never rendered as a quota window.
    assert!(subs[0].windows.iter().all(|w| w.window_id != "tier_hint"));
    assert!(storage
        .list_observed_rate_limits()
        .expect("observed")
        .iter()
        .all(|o| o.window_name != "tier_hint"));

    // A free account carries no coding plan and no fee.
    storage
        .upsert_observed_rate_limits(&[crate::pricing::kimi_profile_tier_hint(
            provider_ids::KIMI_CODE,
            "Free",
            now_ms + 2_000,
        )])
        .expect("free level");
    let subs = storage.query_subscriptions(now_ms + 2_000).expect("subs");
    assert_eq!(subs[0].plan.plan_name, "Kimi Code Free");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 0);
}

#[test]
fn v6_migration_cleans_tps_preserves_remote_rollups_and_handles_stream_upgrades() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("v6.sqlite");
    let storage = Storage::open_file(&db_path).expect("open v6");
    let dev = storage.local_device().expect("device").device_id;

    // Preferences persist floating_window_enabled
    let mut prefs = storage.get_preferences().expect("prefs");
    assert!(!prefs.floating_window_enabled);
    prefs.floating_window_enabled = true;
    storage.update_preferences(&prefs).expect("save prefs");
    assert!(storage.get_preferences().expect("reloaded").floating_window_enabled);

    // Insert a remote pure-rollup device that has no rows in usage_events
    let bucket = 1_794_816_000_000i64;
    storage
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-mac', 'Mac', 'macos', 100)",
                [],
            )?;
            conn.execute(
                r#"
                INSERT INTO usage_hourly_rollups (
                    device_id, provider_id, model_id, bucket_start_ms,
                    request_count, observable_step_count, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, reasoning_tokens,
                    estimated_cost_micro_usd, cache_saved_micro_usd,
                    total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                ) VALUES ('remote-mac', 'claude_code', 'claude-sonnet-4-5', ?1, 2, 0, 1000, 200, 0, 0, 0, 5000, 0, 4000, 2, 100.0, 55.0, 100)
                "#,
                params![bucket],
            )?;
            Ok(())
        })
        .expect("seed remote");

    // Ingest a partial streaming chunk, then an upgraded final chunk + session title
    let partial = NormalizedUsageEvent {
        event_id: "claude_code:s1:msg1".to_string(),
        device_id: dev.clone(),
        provider_id: "claude_code".to_string(),
        session_id: "s1".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "claude-sonnet-4-5".to_string(),
        timestamp_ms: bucket + 1_000,
        input_tokens: 500,
        output_tokens: 20,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(400),
        ttft_ms: None,
        output_tps: Some(600.0), // invalid outlier (>450 + <500ms), must be dropped
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    let title_derived = SessionTitleRecord {
        session_key: "claude_code:s1".to_string(),
        provider_id: "claude_code".to_string(),
        title: "<environment_context><cwd>/tmp</cwd></environment_context>Fix TPS spike"
            .to_string(),
        source: "derived".to_string(),
        updated_at_ms: bucket + 1_000,
    };
    storage
        .ingest_events_with_cursor_and_titles(&[partial], None, &[], &[title_derived])
        .expect("partial");

    let final_chunk = NormalizedUsageEvent {
        event_id: "claude_code:s1:msg1".to_string(),
        device_id: dev.clone(),
        provider_id: "claude_code".to_string(),
        session_id: "s1".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "claude-sonnet-4-5".to_string(),
        timestamp_ms: bucket + 3_000,
        input_tokens: 500,
        output_tokens: 180,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(3_000),
        ttft_ms: None,
        output_tps: Some(60.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    let title_explicit = SessionTitleRecord {
        session_key: "claude_code:s1".to_string(),
        provider_id: "claude_code".to_string(),
        title: "Final Explicit Session Title".to_string(),
        source: "explicit".to_string(),
        updated_at_ms: bucket + 3_000,
    };
    storage
        .ingest_events_with_cursor_and_titles(&[final_chunk], None, &[], &[title_explicit])
        .expect("final");

    storage.recompute_all_costs_and_rollups().expect("recompute");

    storage
        .with_conn(|conn| {
            let (out_tok, tps): (i64, Option<f64>) = conn.query_row(
                "SELECT output_tokens, output_tps FROM usage_events WHERE event_id = 'claude_code:s1:msg1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(out_tok, 180);
            assert_eq!(tps, Some(60.0));

            let local_reqs: i64 = conn.query_row(
                "SELECT request_count FROM usage_hourly_rollups WHERE device_id = ?1",
                params![dev],
                |r| r.get(0),
            )?;
            assert_eq!(local_reqs, 1);

            // Remote rollup must still exist intact!
            let remote_reqs: i64 = conn.query_row(
                "SELECT request_count FROM usage_hourly_rollups WHERE device_id = 'remote-mac'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(remote_reqs, 2);

            let stored_title: String = conn.query_row(
                "SELECT title FROM session_titles WHERE session_key = 'claude_code:s1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(stored_title, "Final Explicit Session Title");
            Ok(())
        })
        .expect("verify");
}

#[test]
fn antigravity_auto_subscription_monitors_5h_and_7d_rolling_windows() {
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("device").device_id;
    let now_ms = 1_794_820_000_000i64;

    let ev = NormalizedUsageEvent {
        event_id: "antigravity:conv-1:step-1".to_string(),
        device_id: dev,
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        session_id: "conv-1".to_string(),
        project_label: "antigravity".to_string(),
        model_id: "Orchestrator (Carbon)".to_string(),
        timestamp_ms: now_ms - 60_000,
        input_tokens: 1_000_000,
        output_tokens: 100_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(4_000),
        ttft_ms: Some(600),
        output_tps: Some(25.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    let hint_obs = ObservedRateLimitWindow {
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        window_name: "tier_hint".to_string(),
        used_percent: 0.0,
        window_minutes: None,
        resets_at_ms: None,
        observed_at_ms: now_ms - 60_000,
        source: Some("local_log_hint".to_string()),
        plan_hint: Some("ultra_5x".to_string()),
        account_key: None,
    };

    storage
        .ingest_events_with_cursor(&[ev], None, &[hint_obs])
        .expect("ingest antigravity");

    // Internal tier_hint rows must NOT leak into list_observed_rate_limits()
    assert!(storage
        .list_observed_rate_limits()
        .expect("observed")
        .is_empty());

    let subs = storage.query_subscriptions(now_ms).expect("subs");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].plan.plan_id, "auto_antigravity");
    assert_eq!(subs[0].plan.plan_name, "Google AI Ultra 5x");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 99_990_000);
    assert_eq!(subs[0].plan.auto_source.as_deref(), Some("local_log"));
    // Antigravity has no official quota API, so misleading local_estimation windows must be empty.
    // Instead, factual API-equivalent spend ($6.00 at Gemini 4 Carbon rate) is reported accurately.
    assert!(subs[0].windows.is_empty());
    assert_eq!(subs[0].today_cost_micro_usd, 6_000_000);
    assert_eq!(subs[0].month_cost_micro_usd, 6_000_000);
    assert_eq!(subs[0].month_tokens, 1_100_000);
}

#[test]
fn v9_fixes_session_title_lock_antigravity_false_pro_and_payg_accounts() {
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("device").device_id;
    let now_ms = 1_795_000_000_000i64;

    // 1. Antigravity event with Gemini Pro model (WITHOUT Carbon/Ultra or explicit tier hint)
    //    MUST NOT fabricate "Google AI Pro".
    let pro_ev = NormalizedUsageEvent {
        event_id: "ag-pro-model-only".to_string(),
        device_id: dev.clone(),
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        session_id: "conv-gemini".to_string(),
        project_label: "antigravity".to_string(),
        model_id: "Gemini 3.1 Pro (High)".to_string(),
        timestamp_ms: now_ms - 120_000,
        input_tokens: 100_000,
        output_tokens: 20_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(3_000),
        ttft_ms: None,
        output_tps: Some(25.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    let first_prompt = SessionTitleRecord {
        session_key: "antigravity:conv-gemini".to_string(),
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        title: "First user prompt for this session".to_string(),
        source: "user_prompt".to_string(),
        updated_at_ms: now_ms - 120_000,
    };
    let later_prompt = SessionTitleRecord {
        session_key: "antigravity:conv-gemini".to_string(),
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        title: "Second user prompt much later".to_string(),
        source: "user_prompt".to_string(),
        updated_at_ms: now_ms - 10_000,
    };
    storage
        .ingest_events_with_cursor_and_titles(&[pro_ev], None, &[], &[first_prompt, later_prompt])
        .expect("ingest gemini pro");

    assert!(
        storage
            .query_subscriptions(now_ms)
            .expect("subs")
            .is_empty(),
        "Gemini Pro model alone must not fabricate Google AI Pro auto subscription"
    );

    let stored_title: String = storage
        .with_conn(|conn| {
            conn.query_row(
                "SELECT title FROM session_titles WHERE session_key = 'antigravity:conv-gemini'",
                [],
                |r| r.get(0),
            )
            .map_err(CoreError::from)
        })
        .expect("title query");
    assert_eq!(stored_title, "First user prompt for this session");

    // Explicit rename (e.g. session_index.jsonl) overrides user_prompt, and newer explicit rename wins
    storage
        .upsert_session_titles(&[SessionTitleRecord {
            session_key: "antigravity:conv-gemini".to_string(),
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            title: "Explicit Thread Name v1".to_string(),
            source: "explicit".to_string(),
            updated_at_ms: now_ms - 5_000,
        }])
        .expect("explicit v1");
    storage
        .upsert_session_titles(&[SessionTitleRecord {
            session_key: "antigravity:conv-gemini".to_string(),
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            title: "Explicit Thread Name v2".to_string(),
            source: "explicit".to_string(),
            updated_at_ms: now_ms,
        }])
        .expect("explicit v2");
    let renamed: String = storage
        .with_conn(|conn| {
            conn.query_row(
                "SELECT title FROM session_titles WHERE session_key = 'antigravity:conv-gemini'",
                [],
                |r| r.get(0),
            )
            .map_err(CoreError::from)
        })
        .expect("renamed query");
    assert_eq!(renamed, "Explicit Thread Name v2");

    // 2. Orchestrator (Carbon) infers Google AI Ultra (without any hint_obs)
    let carbon_ev = NormalizedUsageEvent {
        event_id: "ag-carbon-model".to_string(),
        device_id: dev.clone(),
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        session_id: "conv-carbon".to_string(),
        project_label: "antigravity".to_string(),
        model_id: "Orchestrator (Carbon)".to_string(),
        timestamp_ms: now_ms - 30_000,
        input_tokens: 100_000,
        output_tokens: 20_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(3_000),
        ttft_ms: None,
        output_tps: Some(25.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[carbon_ev], None, &[])
        .expect("ingest carbon");
    let subs = storage.query_subscriptions(now_ms).expect("ultra sub");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].plan.plan_name, "Google AI Ultra");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 199_990_000);

    // 3. PAYG auto-discovery from Codex Credits + DeepSeek CNY + manual budget spend tracking
    let codex_ev = NormalizedUsageEvent {
        event_id: "codex-payg-ev".to_string(),
        device_id: dev,
        provider_id: provider_ids::CODEX.to_string(),
        session_id: "s-payg".to_string(),
        project_label: "app".to_string(),
        model_id: "gpt-5-codex".to_string(),
        timestamp_ms: now_ms - 5_000,
        input_tokens: 1_000_000,
        output_tokens: 100_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: None,
        ttft_ms: None,
        output_tps: None,
        estimated_cost_micro_usd: 2_500_000,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[codex_ev], None, &[])
        .expect("codex ev");

    storage
        .upsert_provider_balance_if_newer(&ProviderBalanceSnapshot {
            provider_id: provider_ids::CODEX.to_string(),
            currency: "CREDITS".to_string(),
            total_balance_micro: Some(766_760_000),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: now_ms - 2_000,
        })
        .expect("codex credits");
    storage
        .upsert_provider_balance(&ProviderBalanceSnapshot {
            provider_id: provider_ids::DEEPSEEK_HARNESS.to_string(),
            currency: "CNY".to_string(),
            total_balance_micro: Some(45_200_000),
            granted_balance_micro: Some(10_000_000),
            topped_up_balance_micro: Some(35_200_000),
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: now_ms - 1_000,
        })
        .expect("deepseek balance");
    storage
        .upsert_payg_account(&PaygAccount {
            account_id: "payg_claude_manual".to_string(),
            provider_id: provider_ids::CLAUDE_CODE.to_string(),
            account_name: "Anthropic Console".to_string(),
            enabled: true,
            manual_balance_micro_usd: Some(50_000_000),
            balance_anchor_ms: Some(now_ms - 60_000),
            monthly_budget_micro_usd: Some(100_000_000),
            is_auto: false,
            updated_at_ms: now_ms,
        })
        .expect("manual payg");

    let payg_list = storage.query_payg_accounts(now_ms, 480).expect("query payg");
    assert_eq!(payg_list.len(), 3);
    let codex_payg = payg_list
        .iter()
        .find(|p| p.account.provider_id == provider_ids::CODEX)
        .expect("codex payg");
    assert_eq!(codex_payg.account.account_name, "Codex Credits");
    assert_eq!(codex_payg.month_cost_micro_usd, 2_500_000);
    assert_eq!(
        codex_payg
            .official_balance
            .as_ref()
            .and_then(|b| b.total_balance_micro),
        Some(766_760_000)
    );
}

/// Older migrations read quota rows with today's code, which expects the columns added in v22.
#[test]
fn account_merge_columns_are_added_from_every_older_version() {
    let dir = tempdir().expect("tempdir");
    for version in 4..=21i64 {
        let db_path = dir.path().join(format!("v{version}.sqlite"));
        let storage = Storage::open_file(&db_path).expect("seed");
        storage
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: provider_ids::ANTIGRAVITY.to_string(),
                window_name: "gemini-weekly".to_string(),
                used_percent: 12.0,
                window_minutes: Some(10_080),
                resets_at_ms: None,
                observed_at_ms: chrono::Utc::now().timestamp_millis(),
                source: Some("official_cli".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("reading");
        storage
            .with_conn(|conn| {
                conn.execute_batch(
                    "ALTER TABLE observed_rate_limits DROP COLUMN account_key;
                     ALTER TABLE remote_subscription_snapshots DROP COLUMN account_key;
                     ALTER TABLE remote_subscription_snapshots DROP COLUMN observed_at_ms;
                     DROP TABLE inferred_account_links;",
                )?;
                conn.execute("DELETE FROM schema_migrations WHERE version > ?1", params![version])?;
                Ok(())
            })
            .expect("downgrade");
        drop(storage);
        for pass in ["upgrade", "reopen"] {
            let storage = Storage::open_file(&db_path)
                .unwrap_or_else(|e| panic!("{pass} from v{version}: {e}"));
            storage
                .list_merged_remote_subscriptions(0)
                .unwrap_or_else(|e| panic!("{pass} from v{version}: {e}"));
        }
    }
}

#[test]
fn v10_migration_and_subscription_catalog_sync_work_end_to_end() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v9_to_v10.sqlite");
    let now_ms = 1_795_000_000_000i64;

    let storage = Storage::open_file(&db_path).expect("seed base db");
    let dev = storage.local_device().expect("device").device_id;
    storage
        .with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO usage_events (
                    event_id, device_id, provider_id, session_id, project_label,
                    model_id, timestamp_ms, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, reasoning_tokens,
                    observable_only, duration_ms, ttft_ms, output_tps,
                    estimated_cost_micro_usd, cache_saved_micro_usd
                ) VALUES (
                    'stale-codex-ev', ?1, 'codex', 's-real', 'proj',
                    'gpt-5-codex', ?2, 1000, 100, 0, 0, 0, 0, NULL, NULL, NULL, 5000, 0
                )
                "#,
                params![dev, now_ms],
            )?;
            conn.execute(
                r#"
                INSERT INTO ingestion_cursors (
                    source_path, provider_id, file_identity, byte_offset, last_line_hash, updated_at_ms
                ) VALUES ('C:/tmp/rollout-1.jsonl', 'codex', 'id-1', 1234, 'abc', ?1)
                "#,
                params![now_ms],
            )?;
            conn.execute(
                r#"
                INSERT INTO session_titles (session_key, provider_id, title, source, updated_at_ms)
                VALUES ('codex:s-bg', 'codex', 'Guardian review', 'explicit', ?1)
                "#,
                params![now_ms],
            )?;
            conn.execute("DELETE FROM schema_migrations WHERE version >= 10", [])?;
            Ok(())
        })
        .expect("inject pre-v10 data");
    drop(storage);

    let reopened = Storage::open_file(&db_path).expect("run v10 migration");
    reopened
        .with_conn(|conn| {
            let stale_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM usage_events WHERE event_id = 'stale-codex-ev'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(stale_count, 0);

            let cursor_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM ingestion_cursors WHERE provider_id = 'codex'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(cursor_count, 0);

            let bg_source: String = conn.query_row(
                "SELECT source FROM session_titles WHERE session_key = 'codex:s-bg'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(bg_source, "background");
            Ok(())
        })
        .expect("verify v10 migration");

    let mut synced = subscription_plan_templates();
    synced.push(SubscriptionPlanTemplate {
        template_id: "cursor_pro_plus".to_string(),
        provider_id: provider_ids::CURSOR.to_string(),
        plan_name: "Cursor Pro+".to_string(),
        monthly_fee_micro_usd: 60_000_000,
        windows: Vec::new(),
        description: "Cursor Pro+ 60 USD".to_string(),
        live_windows: Vec::new(),
    });
    let (changed, count) = reopened
        .apply_synced_subscription_catalog(&synced, now_ms + 1_000)
        .expect("sync sub catalog");
    assert!(changed);
    assert_eq!(count, synced.len());

    // Second identical catalog sync short-circuits with changed = false
    let (changed_again, _) = reopened
        .apply_synced_subscription_catalog(&synced, now_ms + 2_000)
        .expect("idempotent sub catalog");
    assert!(!changed_again);

    let templates = reopened
        .query_subscription_templates(now_ms + 3_000)
        .expect("templates include synced cursor_pro_plus");
    assert!(templates.iter().any(|t| t.template_id == "cursor_pro_plus"));
    assert_eq!(
        reopened
            .get_preferences()
            .expect("prefs")
            .last_subscription_sync_at_ms,
        Some(now_ms + 2_000)
    );
}

#[test]
fn claude_code_official_cli_usage_auto_seeds_pro_plan_with_live_windows() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let now_ms = 1_794_840_000_000i64;
    let cli_window = |name: &str, pct: f64, mins: i64, reset_in: i64| ObservedRateLimitWindow {
        provider_id: provider_ids::CLAUDE_CODE.to_string(),
        window_name: name.to_string(),
        used_percent: pct,
        window_minutes: Some(mins),
        resets_at_ms: Some(now_ms + reset_in),
        observed_at_ms: now_ms,
        source: Some("official_cli".to_string()),
        plan_hint: Some("pro".to_string()),
        account_key: None,
    };

    storage
        .replace_provider_source_rate_limits(
            provider_ids::CLAUDE_CODE,
            "official_cli",
            &[
                cli_window("5h", 49.0, 300, 3_600_000),
                cli_window("7d", 7.0, 10_080, 5 * 86_400_000),
            ],
        )
        .expect("replace official_cli windows");

    let subs = storage.query_subscriptions(now_ms).expect("subs");
    let claude: Vec<_> = subs
        .iter()
        .filter(|s| s.plan.provider_id == provider_ids::CLAUDE_CODE)
        .collect();
    assert_eq!(claude.len(), 1);
    let plan = &claude[0].plan;
    assert_eq!(plan.plan_id, "auto_claude_code");
    assert_eq!(plan.plan_name, "Claude Pro");
    assert_eq!(plan.monthly_fee_micro_usd, 20_000_000);
    assert_eq!(plan.auto_source.as_deref(), Some("official_cli"));
    assert_eq!(claude[0].windows.len(), 2);
    assert_eq!(claude[0].windows[0].window_id, "5h");
    assert_eq!(claude[0].windows[0].source, "official_cli");
    assert!((claude[0].windows[0].used_percent - 49.0).abs() < 1e-9);
    assert_eq!(claude[0].windows[1].window_id, "7d");
    assert!((claude[0].windows[1].used_percent - 7.0).abs() < 1e-9);
}

#[test]
fn antigravity_official_cli_rate_limits_auto_seed_and_upgrade_with_carbon_usage() {
    let storage = Storage::open_in_memory().expect("in-memory");
    let dev = storage.local_device().expect("device").device_id;
    let now_ms = 1_794_840_000_000i64;

    let cli_windows = vec![
        ObservedRateLimitWindow {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            window_name: "gemini-5h".to_string(),
            used_percent: 36.5,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms,
            source: Some("official_cli".to_string()),
            plan_hint: None,
            account_key: None,
        },
        ObservedRateLimitWindow {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            window_name: "gemini-weekly".to_string(),
            used_percent: 63.9,
            window_minutes: Some(10_080),
            resets_at_ms: Some(now_ms + 86_400_000),
            observed_at_ms: now_ms,
            source: Some("official_cli".to_string()),
            plan_hint: None,
            account_key: None,
        },
        ObservedRateLimitWindow {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            window_name: "3p-5h".to_string(),
            used_percent: 0.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 7_200_000),
            observed_at_ms: now_ms,
            source: Some("official_cli".to_string()),
            plan_hint: None,
            account_key: None,
        },
        ObservedRateLimitWindow {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            window_name: "3p-weekly".to_string(),
            used_percent: 0.45,
            window_minutes: Some(10_080),
            resets_at_ms: Some(now_ms + 90_000_000),
            observed_at_ms: now_ms,
            source: Some("official_cli".to_string()),
            plan_hint: None,
            account_key: None,
        },
    ];

    storage
        .replace_provider_source_rate_limits(
            provider_ids::ANTIGRAVITY,
            "official_cli",
            &cli_windows,
        )
        .expect("replace official_cli windows");

    let subs = storage.query_subscriptions(now_ms).expect("subs");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].plan.plan_id, "auto_antigravity");
    assert_eq!(subs[0].plan.auto_source.as_deref(), Some("official_cli"));
    // Must not falsely assume Pro tier when no tier hint is present
    assert_eq!(subs[0].plan.plan_name, "Antigravity 官方配额");
    assert_eq!(subs[0].plan.monthly_fee_micro_usd, 0);
    assert_eq!(subs[0].windows.len(), 4);
    assert_eq!(subs[0].windows[0].window_id, "gemini-5h");
    assert_eq!(subs[0].windows[0].source, "official_cli");
    assert_eq!(subs[0].windows[3].window_id, "3p-weekly");

    // Record Carbon model usage and verify next CLI sync promotes auto plan to Google AI Ultra
    storage
        .ingest_events_with_cursor(
            &[NormalizedUsageEvent {
                event_id: "agy-carbon-1".to_string(),
                device_id: dev,
                provider_id: provider_ids::ANTIGRAVITY.to_string(),
                session_id: "s-carbon".to_string(),
                project_label: "TokenVane".to_string(),
                model_id: "Gemini 4 Carbon (High)".to_string(),
                timestamp_ms: now_ms,
                input_tokens: 1_000,
                output_tokens: 500,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                observable_only: false,
                duration_ms: Some(1_000),
                ttft_ms: None,
                output_tps: Some(50.0),
                estimated_cost_micro_usd: 0,
                cache_saved_micro_usd: 0,
            }],
            None,
            &[],
        )
        .expect("ingest carbon event");

    storage
        .replace_provider_source_rate_limits(
            provider_ids::ANTIGRAVITY,
            "official_cli",
            &cli_windows[..2],
        )
        .expect("replace with 2 buckets");
    let updated_subs = storage.query_subscriptions(now_ms).expect("updated subs");
    assert_eq!(updated_subs[0].plan.plan_name, "Google AI Ultra");
    // Previously removed 3p buckets must no longer linger after replace_provider_source_rate_limits
    assert_eq!(updated_subs[0].windows.len(), 2);
}

#[test]
fn v11_migration_purges_manual_subscriptions_and_keeps_authoritative_auto_plans() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v10_to_v11.sqlite");
    let now_ms = 1_795_100_000_000i64;

    let storage = Storage::open_file(&db_path).expect("seed base db");
    storage
        .upsert_subscription_plan(&SubscriptionPlan {
            plan_id: "manual_claude_max".to_string(),
            provider_id: provider_ids::CLAUDE_CODE.to_string(),
            plan_name: "Claude Max 5x".to_string(),
            enabled: true,
            monthly_fee_micro_usd: 100_000_000,
            windows: Vec::new(),
            is_user_configured: true,
            auto_source: None,
            updated_at_ms: now_ms,
        })
        .expect("insert manual plan");
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: provider_ids::KIMI_CODE.to_string(),
            window_name: "5h".to_string(),
            used_percent: 20.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms,
            source: Some("official_api".to_string()),
            plan_hint: Some("LEVEL_MAX".to_string()),
            account_key: None,
        }])
        .expect("seed auto kimi plan");
    storage
        .with_conn(|conn| {
            conn.execute("DELETE FROM schema_migrations WHERE version >= 11", [])?;
            Ok(())
        })
        .expect("rewind to v10");
    drop(storage);

    let migrated = Storage::open_file(&db_path).expect("run v11 migration");
    let subs = migrated.query_subscriptions(now_ms).expect("query subs");
    assert!(!subs.iter().any(|s| s.plan.plan_id == "manual_claude_max"));
    assert!(subs.iter().any(|s| s.plan.plan_id == "auto_kimi_code"));
}

#[test]
fn v12_migration_heals_poisoned_antigravity_gemini_3_1_models_and_resets_cursor() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v11_to_v12.sqlite");
    let now_ms = 1_795_200_000_000i64;

    let storage = Storage::open_file(&db_path).expect("seed base db");
    let dev = storage.local_device().expect("device").device_id;
    let poisoned_ev = NormalizedUsageEvent {
        event_id: "agy-poison-31".to_string(),
        device_id: dev.clone(),
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        session_id: "conv-poison".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "Gemini 3.1 Pro (High)".to_string(),
        timestamp_ms: now_ms - 60_000,
        input_tokens: 4_000,
        output_tokens: 1_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_200),
        ttft_ms: None,
        output_tps: Some(40.0),
        estimated_cost_micro_usd: 15_000,
        cache_saved_micro_usd: 0,
    };
    let cursor = IngestionCursor {
        source_path: "/tmp/conv-poison/transcript.jsonl".to_string(),
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        file_identity: "inode-31".to_string(),
        byte_offset: 1024,
        last_line_hash: "hash-31".to_string(),
        updated_at_ms: now_ms - 60_000,
    };
    storage
        .ingest_events_with_cursor(std::slice::from_ref(&poisoned_ev), Some(&cursor), &[])
        .expect("seed poisoned event and cursor");

    storage
        .with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO model_pricing (
                    model_pattern, provider_id, input_per_m_micro_usd, output_per_m_micro_usd,
                    cache_read_per_m_micro_usd, cache_write_per_m_micro_usd, reasoning_per_m_micro_usd,
                    is_user_override, effective_from
                ) VALUES ('gemini-3.1-pro', 'antigravity', 2000000, 12000000, 200000, 0, 12000000, 0, '2026-01-01')",
                [],
            )?;
            conn.execute("DELETE FROM schema_migrations WHERE version >= 12", [])?;
            Ok(())
        })
        .expect("rewind to v11");
    drop(storage);

    let migrated = Storage::open_file(&db_path).expect("run v12 migration");
    migrated
        .with_conn(|conn| {
            let healed_model: String = conn.query_row(
                "SELECT model_id FROM usage_events WHERE event_id = 'agy-poison-31'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(healed_model, "antigravity-default");

            let poisoned_rollups: i64 = conn.query_row(
                "SELECT COUNT(*) FROM usage_daily_rollups WHERE provider_id = 'antigravity' AND LOWER(model_id) LIKE '%gemini 3.1%'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(poisoned_rollups, 0);

            let agy_cursors: i64 = conn.query_row(
                "SELECT COUNT(*) FROM ingestion_cursors WHERE provider_id = 'antigravity'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(agy_cursors, 0);

            let obsolete_pricing: i64 = conn.query_row(
                "SELECT COUNT(*) FROM model_pricing WHERE model_pattern = 'gemini-3.1-pro'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(obsolete_pricing, 0);
            Ok(())
        })
        .expect("verify v12 cleanup");

    // Re-ingesting the same event with its corrected real model upgrades both the event and rollups.
    let mut repaired_ev = poisoned_ev;
    repaired_ev.model_id = "Gemini 4 Carbon (High)".to_string();
    migrated
        .ingest_events_with_cursor(&[repaired_ev], None, &[])
        .expect("re-ingest repaired model");
    migrated
        .with_conn(|conn| {
            let updated_model: String = conn.query_row(
                "SELECT model_id FROM usage_events WHERE event_id = 'agy-poison-31'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(updated_model, "gemini-4-carbon");

            let carbon_rollup: i64 = conn.query_row(
                "SELECT COUNT(*) FROM usage_daily_rollups WHERE provider_id = 'antigravity' AND model_id = 'gemini-4-carbon'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(carbon_rollup, 1);
            Ok(())
        })
        .expect("verify re-ingest upgrade");
}

#[test]
fn v12_to_v13_migration_clears_local_codex_end_to_end_speed_and_resets_cursors() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v12.db");
    let ts = 1_793_178_458_000i64;
    {
        let storage = Storage::open_file(&db_path).expect("open current");
        let local = storage.local_device().expect("device").device_id;
        storage
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-dev', 'mac', 'macos', ?1)",
                    params![ts + 10_000_000_000],
                )?;
                for (id, dev, pid) in [
                    ("ev-codex-local", local.as_str(), "codex"),
                    ("ev-codex-remote", "remote-dev", "codex"),
                    ("ev-claude-local", local.as_str(), "claude_code"),
                ] {
                    conn.execute(
                        "INSERT INTO usage_events (event_id, device_id, provider_id, session_id, project_label, model_id, timestamp_ms, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, observable_only, duration_ms, ttft_ms, output_tps, estimated_cost_micro_usd, cache_saved_micro_usd) VALUES (?1, ?2, ?3, 's', 'p', 'gpt-6-astra', ?4, 1000, 370, 0, 0, 0, 0, 20000, 3000, 18.5, 0, 0)",
                        params![id, dev, pid, ts],
                    )?;
                }
                for (path, pid) in [("C:/codex/rollout-1.jsonl", "codex"), ("C:/claude/a.jsonl", "claude_code")] {
                    conn.execute(
                        "INSERT INTO ingestion_cursors (source_path, provider_id, file_identity, byte_offset, last_line_hash, updated_at_ms) VALUES (?1, ?2, 'id', 4096, 'h', ?3)",
                        params![path, pid, ts],
                    )?;
                }
                conn.execute("DELETE FROM schema_migrations WHERE version >= 13", [])?;
                Ok(())
            })
            .expect("seed v12 state");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v12 -> v14");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);
            let has_v13: i64 = conn.query_row(
                "SELECT COUNT(*) FROM schema_migrations WHERE version = 13",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_v13, 1);
            let timing = |id: &str| -> rusqlite::Result<(Option<i64>, Option<i64>, Option<f64>)> {
                conn.query_row(
                    "SELECT duration_ms, ttft_ms, output_tps FROM usage_events WHERE event_id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            };
            assert_eq!(timing("ev-codex-local")?, (None, None, None));
            assert_eq!(timing("ev-codex-remote")?, (Some(20_000), Some(3_000), Some(18.5)));
            assert_eq!(timing("ev-claude-local")?, (Some(20_000), Some(3_000), Some(18.5)));
            let cursors: Vec<String> = conn
                .prepare("SELECT provider_id FROM ingestion_cursors ORDER BY provider_id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(cursors, vec!["claude_code".to_string()]);
            Ok(())
        })
        .expect("verify v13");
}

#[test]
fn v13_to_v14_migration_adds_remote_subscription_fee_and_payg_snapshots() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v13.db");
    {
        let storage = Storage::open_file(&db_path).expect("open current");
        storage
            .with_conn(|conn| {
                conn.execute("DROP TABLE IF EXISTS remote_payg_snapshots", [])?;
                conn.execute("DELETE FROM schema_migrations WHERE version >= 14", [])?;
                Ok(())
            })
            .expect("rewind to v13");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v13 -> v14");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);
            let has_fee_col: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('remote_subscription_snapshots') WHERE name = 'monthly_fee_micro_usd'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_fee_col, 1);
            let has_payg_table: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'remote_payg_snapshots'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_payg_table, 1);
            Ok(())
        })
        .expect("verify v14");
}

#[test]
fn v14_to_v15_migration_adds_background_cli_quota_poll_and_cli_auth_pause() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v14.db");
    {
        let storage = Storage::open_file(&db_path).expect("open current");
        storage
            .with_conn(|conn| {
                conn.execute(
                    "ALTER TABLE app_preferences DROP COLUMN background_cli_quota_poll",
                    [],
                )?;
                conn.execute(
                    "ALTER TABLE provider_configs DROP COLUMN cli_auth_paused_reason",
                    [],
                )?;
                conn.execute("DELETE FROM schema_migrations WHERE version >= 15", [])?;
                Ok(())
            })
            .expect("rewind to v14");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v14 -> v15");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);
            let has_col: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('app_preferences') WHERE name = 'background_cli_quota_poll'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_col, 1);
            let has_pause_col: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('provider_configs') WHERE name = 'cli_auth_paused_reason'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_pause_col, 1);
            Ok(())
        })
        .expect("verify v15 schema");

    let mut prefs = storage.get_preferences().expect("prefs");
    assert!(prefs.background_cli_quota_poll);
    prefs.background_cli_quota_poll = false;
    storage.update_preferences(&prefs).expect("disable cli poll");
    assert!(!storage
        .get_preferences()
        .expect("reload disabled")
        .background_cli_quota_poll);
    prefs.background_cli_quota_poll = true;
    storage.update_preferences(&prefs).expect("enable cli poll");
    assert!(storage
        .get_preferences()
        .expect("reload enabled")
        .background_cli_quota_poll);

    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("initial auth pause"),
        None
    );
    storage
        .set_cli_auth_paused_reason(provider_ids::ANTIGRAVITY, Some("  agy CLI Not signed in  "))
        .expect("set auth pause");
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("persisted auth pause")
            .as_deref(),
        Some("agy CLI Not signed in")
    );
    // Regular sync status updates and config upserts must not clear cli_auth_paused_reason,
    // and list_provider_configs must surface it cleanly.
    storage
        .set_provider_sync_status(provider_ids::ANTIGRAVITY, Some(12345), None)
        .expect("set sync status");
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("retained auth pause")
            .as_deref(),
        Some("agy CLI Not signed in")
    );
    let listed = storage.list_provider_configs().expect("list provider configs");
    let mut ag_cfg = listed
        .into_iter()
        .find(|c| c.provider_id == provider_ids::ANTIGRAVITY)
        .expect("antigravity config exists");
    assert_eq!(
        ag_cfg.cli_auth_paused_reason.as_deref(),
        Some("agy CLI Not signed in")
    );
    ag_cfg.cli_auth_paused_reason = None;
    storage
        .upsert_provider_config(&ag_cfg)
        .expect("upsert config must preserve cli_auth_paused_reason");
    let listed_after = storage.list_provider_configs().expect("list after upsert");
    let ag_after = listed_after
        .into_iter()
        .find(|c| c.provider_id == provider_ids::ANTIGRAVITY)
        .expect("antigravity after upsert");
    assert_eq!(
        ag_after.cli_auth_paused_reason.as_deref(),
        Some("agy CLI Not signed in")
    );
    storage
        .set_cli_auth_paused_reason(provider_ids::ANTIGRAVITY, Some("   "))
        .expect("blank clears auth pause");
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("cleared auth pause"),
        None
    );
}

#[test]
fn v15_to_v16_migration_canonicalizes_model_ids_and_merges_rollups() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v15.db");
    let ts = 1_790_000_000_000i64;
    let bucket = ts.div_euclid(HOUR_MS) * HOUR_MS;
    {
        let storage = Storage::open_file(&db_path).expect("open current");
        storage
            .with_conn(|conn| {
                let local: String =
                    conn.query_row("SELECT device_id FROM devices LIMIT 1", [], |r| r.get(0))?;
                for (id, model) in [
                    ("ev-display", "Gemini 4 Neon (XHigh)"),
                    ("ev-slug", "gemini-4-neon-xhigh"),
                    ("ev-kimi", "kimi-code/k3.1-pro"),
                ] {
                    conn.execute(
                        "INSERT INTO usage_events (event_id, device_id, provider_id, session_id, project_label, model_id, timestamp_ms, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, observable_only, duration_ms, ttft_ms, output_tps, estimated_cost_micro_usd, cache_saved_micro_usd) VALUES (?1, ?2, 'antigravity', 's', 'p', ?3, ?4, 100, 10, 0, 0, 0, 0, NULL, NULL, NULL, 0, 0)",
                        params![id, local, model, ts],
                    )?;
                }
                conn.execute(
                    "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-1', 'remote', 'remote', 0)",
                    [],
                )?;
                for model in ["Gemini 4 Neon (High)", "gemini-4-neon-high"] {
                    conn.execute(
                        "INSERT INTO usage_hourly_rollups (device_id, provider_id, model_id, bucket_start_ms, request_count, observable_step_count, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, estimated_cost_micro_usd, cache_saved_micro_usd, total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms) VALUES ('remote-1', 'antigravity', ?1, ?2, 2, 0, 100, 10, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0)",
                        params![model, bucket],
                    )?;
                }
                conn.execute("DELETE FROM schema_migrations WHERE version >= 16", [])?;
                Ok(())
            })
            .expect("rewind to v15");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v15 -> v16");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);
            let models: Vec<String> = conn
                .prepare("SELECT DISTINCT model_id FROM usage_events ORDER BY model_id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(models, vec!["gemini-4-neon".to_string(), "k3.1-pro".to_string()]);
            let local_requests: i64 = conn.query_row(
                "SELECT SUM(request_count) FROM usage_hourly_rollups WHERE device_id != 'remote-1' AND model_id = 'gemini-4-neon'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(local_requests, 2);
            let remote: (i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), SUM(request_count), SUM(input_tokens) FROM usage_hourly_rollups WHERE device_id = 'remote-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(remote, (1, 4, 200));
            Ok(())
        })
        .expect("verify v16");
}

#[test]
fn schema_v16_migrates_to_v17_clearing_stale_cli_pauses_and_zero_resets() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v16.db");
    let now_ms = 1_796_000_000_000i64;
    {
        let storage = Storage::open_file(&db_path).expect("open current");
        storage
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE provider_configs SET cli_auth_paused_reason = 'Compliance or configuration error: agy CLI /usage 待返回有效 JSON（请确认已在本机登录 Antigravity CLI）' WHERE provider_id = 'antigravity'",
                    [],
                )?;
                conn.execute(
                    "UPDATE provider_configs SET cli_auth_paused_reason = '调用 Claude Code CLI 超时（>40s）' WHERE provider_id = 'claude_code'",
                    [],
                )?;
                conn.execute(
                    "UPDATE provider_configs SET cli_auth_paused_reason = 'Not signed in' WHERE provider_id = 'codex'",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO observed_rate_limits (provider_id, window_name, used_percent, window_minutes, resets_at_ms, observed_at_ms, source, plan_hint) VALUES ('antigravity', '3p-5h', 0.0, 300, 0, ?1, 'official_cli', NULL), ('antigravity', 'gemini-5h', 12.0, 300, ?2, ?1, 'official_cli', NULL)",
                    params![now_ms, now_ms + 3_600_000],
                )?;
                conn.execute("DELETE FROM schema_migrations WHERE version >= 17", [])?;
                Ok(())
            })
            .expect("rewind to v16");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v16 -> v17");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);
            Ok(())
        })
        .expect("verify v17 version");

    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("agy pause"),
        None
    );
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::CLAUDE_CODE)
            .expect("claude pause"),
        None
    );
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::CODEX)
            .expect("genuine auth pause preserved")
            .as_deref(),
        Some("Not signed in")
    );

    let limits = storage.list_observed_rate_limits().expect("limits");
    let three_p = limits
        .iter()
        .find(|w| w.provider_id == provider_ids::ANTIGRAVITY && w.window_name == "3p-5h")
        .expect("3p-5h exists");
    assert_eq!(three_p.resets_at_ms, None);
    let gemini = limits
        .iter()
        .find(|w| w.provider_id == provider_ids::ANTIGRAVITY && w.window_name == "gemini-5h")
        .expect("gemini-5h exists");
    assert_eq!(gemini.resets_at_ms, Some(now_ms + 3_600_000));
}

#[test]
fn schema_v18_creates_composite_session_index_and_skips_unneeded_window_sample_scans() {
    use crate::domain::QuotaUnit;

    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v18_perf.db");
    let storage = Storage::open_file(&db_path).expect("open db");

    storage
        .with_read_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);
            let idx_exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_usage_events_provider_session_ts')",
                [],
                |r| r.get(0),
            )?;
            assert!(idx_exists, "v18 composite session index must exist");
            Ok(())
        })
        .expect("index verified");

    let now_ms = 1_800_000_000_000i64;
    let dev = storage.local_device().expect("device").device_id;
    let ev = NormalizedUsageEvent {
        event_id: compute_event_id("claude_code", "s-1", "m-1", now_ms - 10 * DAY_MS),
        device_id: dev.clone(),
        provider_id: "claude_code".to_string(),
        session_id: "s-1".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "claude-sonnet-4-5".to_string(),
        timestamp_ms: now_ms - 10 * DAY_MS,
        input_tokens: 1_000,
        output_tokens: 500,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_000),
        ttft_ms: None,
        output_tps: Some(50.0),
        estimated_cost_micro_usd: 100_000,
        cache_saved_micro_usd: 0,
    };
    let ev_codex = NormalizedUsageEvent {
        event_id: compute_event_id("codex", "s-2", "m-2", now_ms - 3 * DAY_MS),
        device_id: dev,
        provider_id: "codex".to_string(),
        session_id: "s-2".to_string(),
        project_label: "TokenVane".to_string(),
        model_id: "gpt-5.4".to_string(),
        timestamp_ms: now_ms - 3 * DAY_MS,
        input_tokens: 1_000,
        output_tokens: 500,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_000),
        ttft_ms: None,
        output_tps: Some(50.0),
        estimated_cost_micro_usd: 100_000,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[ev, ev_codex], None, &[])
        .expect("ingest");

    // Empty plans -> empty samples map without scanning usage_events.
    storage
        .with_read_conn(|conn| {
            let empty = load_window_samples_map_for_plans(conn, &[], &[], now_ms)?;
            assert!(empty.is_empty());

            // Authoritative CLI observed snapshot -> 10-day-old sample is outside 1h burn window and skipped.
            let plan = SubscriptionPlan {
                plan_id: "claude_pro".to_string(),
                provider_id: "claude_code".to_string(),
                plan_name: "Claude Pro".to_string(),
                enabled: true,
                monthly_fee_micro_usd: 20_000_000,
                windows: vec![SubscriptionWindowRule {
                    window_id: "7d".to_string(),
                    label: "7d 周额度".to_string(),
                    duration_hours: 168,
                    rolling: true,
                    unit: QuotaUnit::MicroUsd,
                    limit_value: 75_000_000,
                    warning_percent: 80,
                    critical_percent: 95,
                }],
                is_user_configured: true,
                auto_source: None,
                updated_at_ms: now_ms,
            };
            let obs = vec![ObservedRateLimitWindow {
                provider_id: "claude_code".to_string(),
                window_name: "7d".to_string(),
                used_percent: 22.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(now_ms + 3 * DAY_MS),
                observed_at_ms: now_ms - 1_000,
                source: Some("official_cli".to_string()),
                plan_hint: None,
                account_key: None,
            }];
            let auth_samples = load_window_samples_map_for_plans(
                conn,
                std::slice::from_ref(&plan),
                &obs,
                now_ms,
            )?;
            assert!(!auth_samples.contains_key("claude_code"));
            assert!(!auth_samples.contains_key("codex"));

            // Without authoritative snapshot -> local estimation window loads codex 7d sample only.
            let local_plan = SubscriptionPlan {
                plan_id: "codex_plus".to_string(),
                provider_id: "codex".to_string(),
                plan_name: "Codex Plus".to_string(),
                ..plan
            };
            let local_samples =
                load_window_samples_map_for_plans(conn, &[local_plan], &[], now_ms)?;
            assert_eq!(local_samples.get("codex").map(Vec::len), Some(1));
            assert!(!local_samples.contains_key("claude_code"));
            Ok(())
        })
        .expect("selective sample scan verified");
}

#[test]
fn update_preferences_syncs_local_device_name_and_ignores_blank_name() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let mut prefs = storage.get_preferences().expect("initial prefs");
    prefs.device_display_name = "  Studio-PC-Main  ".to_string();
    storage
        .update_preferences(&prefs)
        .expect("update device display name");

    assert_eq!(
        storage
            .get_preferences()
            .expect("reloaded prefs")
            .device_display_name,
        "Studio-PC-Main"
    );
    assert_eq!(
        storage
            .local_device()
            .expect("local device")
            .device_name,
        "Studio-PC-Main"
    );
    let devices = storage.list_devices().expect("list devices");
    assert_eq!(devices[0].device_name, "Studio-PC-Main");
    let envelope = storage
        .build_sync_envelope_v1(0, 1_800_000_000_000)
        .expect("sync envelope");
    assert_eq!(envelope.device_display_name, "Studio-PC-Main");

    // Whitespace-only input preserves existing non-empty device name.
    prefs.device_display_name = "   ".to_string();
    storage
        .update_preferences(&prefs)
        .expect("ignore blank device display name");
    assert_eq!(
        storage
            .get_preferences()
            .expect("prefs preserved")
            .device_display_name,
        "Studio-PC-Main"
    );
    assert_eq!(
        storage
            .local_device()
            .expect("local device preserved")
            .device_name,
        "Studio-PC-Main"
    );
}

#[test]
fn v18_to_v19_migration_merges_gemini_effort_tiered_and_orchestrator_variants() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v18_models.db");
    let ts = 1_797_300_000_000i64;
    let bucket = ts.div_euclid(HOUR_MS) * HOUR_MS;
    {
        let storage = Storage::open_file(&db_path).expect("open current");
        storage
            .with_conn(|conn| {
                let local: String =
                    conn.query_row("SELECT device_id FROM devices LIMIT 1", [], |r| r.get(0))?;
                let local_variants = [
                    ("ev-neon-low", "antigravity", "gemini-4-neon-low"),
                    ("ev-neon-med", "antigravity", "gemini-4-neon-medium"),
                    ("ev-neon-high", "antigravity", "gemini-4-neon-high"),
                    ("ev-neon-xhigh", "antigravity", "gemini-4-neon-xhigh"),
                    ("ev-hyd-high", "antigravity", "gemini-4-hydrogen-high"),
                    ("ev-hyd-tiered", "antigravity", "gemini-4-hydrogen-tiered-high"),
                    ("ev-orch-neon-1", "antigravity", "gemini-pro-orchestrator-neon"),
                    ("ev-orch-neon-2", "antigravity", "orchestrator-neon"),
                    ("ev-orch-carb-1", "antigravity", "gemini-pro-orchestrator"),
                    ("ev-orch-carb-2", "antigravity", "orchestrator-carbon"),
                    ("ev-worker", "antigravity", "gemini-flash-worker-agy"),
                    ("ev-claude", "antigravity", "claude-opus-5-5-medium"),
                ];
                for (id, pid, model) in local_variants {
                    conn.execute(
                        "INSERT INTO usage_events (event_id, device_id, provider_id, session_id, project_label, model_id, timestamp_ms, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, observable_only, duration_ms, ttft_ms, output_tps, estimated_cost_micro_usd, cache_saved_micro_usd) VALUES (?1, ?2, ?3, 's1', 'p', ?4, ?5, 1000000, 100000, 0, 0, 0, 0, 1000, NULL, NULL, 999, 0)",
                        params![id, local, pid, model, ts],
                    )?;
                }
                conn.execute(
                    "DELETE FROM model_pricing WHERE model_pattern IN ('gemini-4-neon', 'gemini-flash-worker')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-v18', 'remote', 'remote', 0)",
                    [],
                )?;
                for model in ["gemini-pro-orchestrator-neon", "orchestrator-neon"] {
                    conn.execute(
                        "INSERT INTO usage_hourly_rollups (device_id, provider_id, model_id, bucket_start_ms, request_count, observable_step_count, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, estimated_cost_micro_usd, cache_saved_micro_usd, total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms) VALUES ('remote-v18', 'antigravity', ?1, ?2, 2, 0, 500, 50, 0, 0, 0, 100, 0, 0, 0, 0, 0, 0)",
                        params![model, bucket],
                    )?;
                }
                conn.execute("DELETE FROM schema_migrations WHERE version >= 19", [])?;
                Ok(())
            })
            .expect("rewind to v18");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v18 -> v19");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);

            let local_models: Vec<String> = conn
                .prepare("SELECT DISTINCT model_id FROM usage_events ORDER BY model_id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(
                local_models,
                vec![
                    "claude-opus-5-5".to_string(),
                    "gemini-4-carbon".to_string(),
                    "gemini-4-hydrogen".to_string(),
                    "gemini-4-neon".to_string(),
                ]
            );

            let neon_reqs: i64 = conn.query_row(
                "SELECT SUM(request_count) FROM usage_hourly_rollups WHERE device_id != 'remote-v18' AND model_id = 'gemini-4-neon'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(neon_reqs, 6);

            // gemini-flash-worker folds into gemini-4-hydrogen ($1.50 in + $7.50 out = $2.25 = 2_250_000 micro-USD).
            let worker_cost: i64 = conn.query_row(
                "SELECT estimated_cost_micro_usd FROM usage_events WHERE event_id = 'ev-worker'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(worker_cost, 2_250_000);

            let remote_neon: (i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), SUM(request_count), SUM(input_tokens) FROM usage_hourly_rollups WHERE device_id = 'remote-v18' AND model_id = 'gemini-4-neon'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(remote_neon, (1, 4, 1000));
            Ok(())
        })
        .expect("verify v19->v20");
}

#[test]
fn v19_to_v20_migration_folds_worker_and_orchestrator_into_underlying_gemini_4_models() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v19_models.db");
    let ts = 1_797_300_000_000i64;
    let bucket = ts.div_euclid(HOUR_MS) * HOUR_MS;
    {
        let storage = Storage::open_file(&db_path).expect("open current");
        storage
            .with_conn(|conn| {
                let local: String =
                    conn.query_row("SELECT device_id FROM devices LIMIT 1", [], |r| r.get(0))?;
                for (id, model) in [
                    ("ev-w", "gemini-flash-worker"),
                    ("ev-on", "orchestrator-neon"),
                    ("ev-oc", "orchestrator-carbon"),
                    ("ev-oa", "orchestrator-argon"),
                ] {
                    conn.execute(
                        "INSERT INTO usage_events (event_id, device_id, provider_id, session_id, project_label, model_id, timestamp_ms, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, observable_only, duration_ms, ttft_ms, output_tps, estimated_cost_micro_usd, cache_saved_micro_usd) VALUES (?1, ?2, 'antigravity', 's1', 'p', ?3, ?4, 1000000, 100000, 0, 0, 0, 0, 1000, NULL, NULL, 999, 0)",
                        params![id, local, model, ts],
                    )?;
                }
                // Simulate stale 2026-01-01 hydrogen price, newer 2026-12-14 synced neon price, and user override on carbon.
                conn.execute(
                    "UPDATE model_pricing SET input_per_m_micro_usd = 500000, output_per_m_micro_usd = 3000000, cache_read_per_m_micro_usd = 50000, reasoning_per_m_micro_usd = 3000000, effective_from = '2026-01-01' WHERE model_pattern = 'gemini-4-hydrogen'",
                    [],
                )?;
                conn.execute(
                    "UPDATE model_pricing SET input_per_m_micro_usd = 3100000, effective_from = '2026-12-14' WHERE model_pattern = 'gemini-4-neon'",
                    [],
                )?;
                conn.execute(
                    "UPDATE model_pricing SET input_per_m_micro_usd = 9000000, is_user_override = 1, effective_from = '2026-01-01' WHERE model_pattern = 'gemini-4-carbon'",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-v19', 'remote', 'remote', 0)",
                    [],
                )?;
                for model in ["gemini-flash-worker", "gemini-4-hydrogen"] {
                    conn.execute(
                        "INSERT INTO usage_hourly_rollups (device_id, provider_id, model_id, bucket_start_ms, request_count, observable_step_count, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, estimated_cost_micro_usd, cache_saved_micro_usd, total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms) VALUES ('remote-v19', 'antigravity', ?1, ?2, 3, 0, 700, 70, 0, 0, 0, 200, 0, 0, 0, 0, 0, 0)",
                        params![model, bucket],
                    )?;
                    conn.execute(
                        "INSERT INTO usage_daily_rollups (device_id, provider_id, model_id, bucket_start_ms, request_count, observable_step_count, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, estimated_cost_micro_usd, cache_saved_micro_usd, total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms) VALUES ('remote-v19', 'antigravity', ?1, ?2, 3, 0, 700, 70, 0, 0, 0, 200, 0, 0, 0, 0, 0, 0)",
                        params![model, bucket.div_euclid(DAY_MS) * DAY_MS],
                    )?;
                }
                conn.execute("DELETE FROM schema_migrations WHERE version >= 20", [])?;
                Ok(())
            })
            .expect("rewind to v19");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v19 -> v20");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);

            let local_models: Vec<String> = conn
                .prepare("SELECT DISTINCT model_id FROM usage_events ORDER BY model_id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(
                local_models,
                vec![
                    "gemini-4-argon".to_string(),
                    "gemini-4-carbon".to_string(),
                    "gemini-4-hydrogen".to_string(),
                    "gemini-4-neon".to_string(),
                ]
            );

            // Stale 2026-01-01 hydrogen refreshed, newer 2026-12-14 neon & user override carbon preserved.
            let hyd_in: i64 = conn.query_row(
                "SELECT input_per_m_micro_usd FROM model_pricing WHERE model_pattern = 'gemini-4-hydrogen'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(hyd_in, 1_500_000);
            let neon_in: i64 = conn.query_row(
                "SELECT input_per_m_micro_usd FROM model_pricing WHERE model_pattern = 'gemini-4-neon'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(neon_in, 3_100_000);
            let carbon_in: i64 = conn.query_row(
                "SELECT input_per_m_micro_usd FROM model_pricing WHERE model_pattern = 'gemini-4-carbon'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(carbon_in, 9_000_000);

            // Repriced costs: ev-w -> hydrogen ($2.25), ev-on -> synced neon ($3.10 + $1.50 = $4.60), ev-oc -> overridden carbon ($9.00 + $2.00 = $11.00), ev-oa -> argon ($4.00 + $2.00 = $6.00).
            let cost_w: i64 = conn.query_row("SELECT estimated_cost_micro_usd FROM usage_events WHERE event_id = 'ev-w'", [], |r| r.get(0))?;
            let cost_on: i64 = conn.query_row("SELECT estimated_cost_micro_usd FROM usage_events WHERE event_id = 'ev-on'", [], |r| r.get(0))?;
            let cost_oc: i64 = conn.query_row("SELECT estimated_cost_micro_usd FROM usage_events WHERE event_id = 'ev-oc'", [], |r| r.get(0))?;
            let cost_oa: i64 = conn.query_row("SELECT estimated_cost_micro_usd FROM usage_events WHERE event_id = 'ev-oa'", [], |r| r.get(0))?;
            assert_eq!(cost_w, 2_250_000);
            assert_eq!(cost_on, 4_600_000);
            assert_eq!(cost_oc, 11_000_000);
            assert_eq!(cost_oa, 6_000_000);

            let remote_hourly: (i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), SUM(request_count), SUM(input_tokens) FROM usage_hourly_rollups WHERE device_id = 'remote-v19' AND model_id = 'gemini-4-hydrogen'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(remote_hourly, (1, 6, 1400));

            let remote_daily: (i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*), SUM(request_count), SUM(input_tokens) FROM usage_daily_rollups WHERE device_id = 'remote-v19' AND model_id = 'gemini-4-hydrogen'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(remote_daily, (1, 6, 1400));
            Ok(())
        })
        .expect("verify v20");
}

#[test]
fn v20_to_v21_migration_flags_synced_databases_and_supports_pre_v21_rollup_rebuilds() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v20_to_v21.db");

    // 1. Fresh DB starts at v21 with watermark == 0 -> full_rollup_push_state = 0.
    {
        let storage = Storage::open_file(&db_path).expect("open fresh");
        let cfg = storage.get_sync_config_state().expect("sync cfg");
        assert_eq!(cfg.full_rollup_push_state, 0);

        // Simulate a v20 DB that had previously pushed (last_push_watermark_ms > 0) and drop v21 artifacts.
        storage
            .with_conn_mut(|conn| {
                conn.execute(
                    "UPDATE sync_state SET last_push_watermark_ms = 1_790_000_000_000 WHERE id = 1",
                    [],
                )?;
                conn.execute("DROP TABLE local_rollup_tombstones", [])?;
                // SQLite < 3.35 compat not needed on bundled 3.46+, DROP COLUMN restores v20 sync_state schema
                conn.execute("ALTER TABLE sync_state DROP COLUMN full_rollup_push_state", [])?;
                conn.execute("ALTER TABLE sync_state DROP COLUMN full_rollup_push_epoch", [])?;
                conn.execute("DELETE FROM schema_migrations WHERE version >= 21", [])?;
                Ok(())
            })
            .expect("rewind to v20");
    }

    let migrated = Storage::open_file(&db_path).expect("migrate v20 -> v21");
    let cfg = migrated.get_sync_config_state().expect("cfg after v21");
    assert_eq!(cfg.full_rollup_push_state, 1);
    assert_eq!(cfg.full_rollup_push_epoch, 1);

    // 2. Rewind all the way to v18 (before v19/v20 call rebuild_local_rollups_conn without local_rollup_tombstones)
    let dir18 = tempdir().expect("tempdir18");
    let db18_path = dir18.path().join("v18_to_v21.db");
    let ts = 1_797_300_000_000i64;
    {
        let storage = Storage::open_file(&db18_path).expect("open");
        storage
            .with_conn_mut(|conn| {
                let local: String =
                    conn.query_row("SELECT device_id FROM devices LIMIT 1", [], |r| r.get(0))?;
                conn.execute(
                    "INSERT INTO usage_events (event_id, device_id, provider_id, session_id, project_label, model_id, timestamp_ms, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, observable_only, duration_ms, ttft_ms, output_tps, estimated_cost_micro_usd, cache_saved_micro_usd) VALUES ('ev-w18', ?1, 'antigravity', 's1', 'p', 'gemini-flash-worker-agy', ?2, 1000000, 100000, 0, 0, 0, 0, 1000, NULL, NULL, 999, 0)",
                    params![local, ts],
                )?;
                conn.execute(
                    "UPDATE sync_state SET last_push_watermark_ms = 1_790_000_000_000 WHERE id = 1",
                    [],
                )?;
                conn.execute("DROP TABLE local_rollup_tombstones", [])?;
                conn.execute("ALTER TABLE sync_state DROP COLUMN full_rollup_push_state", [])?;
                conn.execute("ALTER TABLE sync_state DROP COLUMN full_rollup_push_epoch", [])?;
                conn.execute("DELETE FROM schema_migrations WHERE version >= 19", [])?;
                Ok(())
            })
            .expect("rewind to v18");
    }

    let migrated18 = Storage::open_file(&db18_path).expect("migrate v18 -> v21");
    let cfg18 = migrated18.get_sync_config_state().expect("cfg v18->v21");
    assert_eq!(cfg18.full_rollup_push_state, 1);
    assert_eq!(cfg18.full_rollup_push_epoch, 1);
}

#[test]
fn single_bucket_model_upgrade_emits_tombstone_prunes_remote_and_respects_lww_and_resurrection() {
    let storage_local = Storage::open_in_memory().expect("local");
    let storage_remote = Storage::open_in_memory().expect("remote");
    let base_ts = 1_797_300_000_000i64;
    let bucket = base_ts.div_euclid(HOUR_MS) * HOUR_MS;

    let make_ev = |model: &str, inp: i64| NormalizedUsageEvent {
        event_id: "ev-codex-upgrade-1".to_string(),
        device_id: String::new(),
        provider_id: provider_ids::CODEX.to_string(),
        session_id: "sess-1".to_string(),
        project_label: "proj".to_string(),
        model_id: model.to_string(),
        timestamp_ms: bucket + 60_000,
        input_tokens: inp,
        output_tokens: 1_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_000),
        ttft_ms: None,
        output_tps: Some(40.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };

    // Initial ingest under fallback `codex-unknown`.
    storage_local
        .ingest_events_with_cursor(&[make_ev("codex-unknown", 10_000)], None, &[])
        .expect("initial ingest");
    let env1 = storage_local
        .build_sync_envelope_v1(0, base_ts + 10_000)
        .expect("env1");
    assert!(env1.deleted_hourly_buckets.is_empty());
    storage_local
        .record_sync_push_outcome(base_ts + 10_000, base_ts + 10_000, true, 0, true)
        .expect("ack env1");
    storage_remote
        .apply_remote_sync_envelope_v1(&env1, base_ts + 10_000)
        .expect("apply env1 on remote");

    // Re-parse upgrades model from `codex-unknown` -> `gpt-5.3-codex` in the same hour bucket.
    storage_local
        .ingest_events_with_cursor(&[make_ev("gpt-5.3-codex", 10_000)], None, &[])
        .expect("upgrade ingest");
    let env2 = storage_local
        .build_sync_envelope_v1(base_ts + 10_000, base_ts + 20_000)
        .expect("env2");
    assert_eq!(env2.hourly_deltas.len(), 1);
    assert_eq!(env2.hourly_deltas[0].model_id, "gpt-5.3-codex");
    assert_eq!(env2.deleted_hourly_buckets.len(), 1);
    assert_eq!(env2.deleted_hourly_buckets[0].model_id, "codex-unknown");
    assert_eq!(env2.deleted_hourly_buckets[0].bucket_start_ms, bucket);

    let res2 = storage_remote
        .apply_remote_sync_envelope_v1(&env2, base_ts + 20_000)
        .expect("apply env2 on remote");
    assert_eq!(res2.hourly_buckets_deleted, 1);
    assert_eq!(res2.hourly_buckets_applied, 1);

    storage_remote
        .with_conn(|conn| {
            let h_models: Vec<String> = conn
                .prepare("SELECT model_id FROM usage_hourly_rollups ORDER BY model_id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let d_models: Vec<String> = conn
                .prepare("SELECT model_id FROM usage_daily_rollups ORDER BY model_id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(h_models, vec!["gpt-5.3-codex".to_string()]);
            assert_eq!(d_models, vec!["gpt-5.3-codex".to_string()]);
            Ok(())
        })
        .expect("verify remote purged codex-unknown");

    // LWW guard: stale delete with deleted_at_ms < existing updated_at_ms must not delete newer bucket.
    let mut stale_del_env = env2.clone();
    stale_del_env.hourly_deltas.clear();
    stale_del_env.deleted_hourly_buckets = vec![crate::domain::SyncDeletedHourlyBucket {
        provider_id: provider_ids::CODEX.to_string(),
        model_id: "gpt-5.3-codex".to_string(),
        bucket_start_ms: bucket,
        deleted_at_ms: 1,
    }];
    let stale_res = storage_remote
        .apply_remote_sync_envelope_v1(&stale_del_env, base_ts + 30_000)
        .expect("stale delete ignored");
    assert_eq!(stale_res.hourly_buckets_deleted, 0);

    // Resurrecting `codex-unknown` in the same local bucket clears its tombstone.
    let mut resurrect = make_ev("codex-unknown", 5_000);
    resurrect.event_id = "ev-codex-resurrect".to_string();
    storage_local
        .ingest_events_with_cursor(&[resurrect], None, &[])
        .expect("resurrect ingest");
    let env3 = storage_local
        .build_sync_envelope_v1(base_ts + 10_000, base_ts + 40_000)
        .expect("env3");
    assert!(env3.deleted_hourly_buckets.is_empty());

    // Acking watermark prunes older tombstones.
    storage_local
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO local_rollup_tombstones (device_id, provider_id, model_id, bucket_start_ms, deleted_at_ms) VALUES ('dev', 'codex', 'old', ?1, ?2)",
                params![bucket, base_ts + 35_000],
            )?;
            Ok(())
        })
        .expect("seed old tombstone");
    storage_local
        .record_sync_push_outcome(base_ts + 40_000, base_ts + 40_000, false, 0, false)
        .expect("prune");
    let rem: i64 = storage_local
        .with_conn(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM local_rollup_tombstones", [], |r| r.get(0))?)
        })
        .expect("count");
    assert_eq!(rem, 0);
}

#[test]
fn recompute_all_costs_marks_full_rollup_push_and_protects_mid_flight_epoch() {
    let storage = Storage::open_in_memory().expect("db");
    let ts = 1_797_300_000_000i64;
    let ev = NormalizedUsageEvent {
        event_id: "ev-epoch-1".to_string(),
        device_id: String::new(),
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        session_id: "s1".to_string(),
        project_label: "proj".to_string(),
        model_id: "gemini-4-neon".to_string(),
        timestamp_ms: ts,
        input_tokens: 1_000_000,
        output_tokens: 100_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_000),
        ttft_ms: None,
        output_tps: Some(40.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[ev], None, &[])
        .expect("ingest");
    // Simulate having previously completed an initial sync push.
    storage
        .record_sync_push_outcome(ts + 1_000, ts + 1_000, true, 0, true)
        .expect("initial push");
    assert_eq!(
        storage.get_sync_config_state().expect("cfg").full_rollup_push_state,
        0
    );

    // Recomputing all costs & local rollups must clear tombstones and schedule full_rollup_push_state = 1.
    storage
        .recompute_all_costs_and_rollups()
        .expect("recompute");
    let cfg_mid = storage.get_sync_config_state().expect("cfg mid");
    assert_eq!(cfg_mid.full_rollup_push_state, 1);
    let captured_epoch = cfg_mid.full_rollup_push_epoch;

    // Simulate a second local rebuild happening concurrently while a push using captured_epoch is in flight.
    storage
        .request_full_rollup_push(ts + 5_000)
        .expect("concurrent rebuild");
    // Completing the stale-epoch push must NOT overwrite full_rollup_push_state back to 0.
    storage
        .record_sync_push_outcome(ts + 4_000, ts + 4_000, true, captured_epoch, true)
        .expect("stale ack");
    let cfg_after_stale = storage.get_sync_config_state().expect("cfg after stale");
    assert_eq!(cfg_after_stale.full_rollup_push_state, 1);
    assert_eq!(cfg_after_stale.full_rollup_push_epoch, captured_epoch + 1);

    // Acking with the current epoch clears full_rollup_push_state to 0 (or 2 if legacy Worker).
    storage
        .record_sync_push_outcome(ts + 6_000, ts + 6_000, true, captured_epoch + 1, false)
        .expect("legacy worker ack");
    assert_eq!(
        storage.get_sync_config_state().expect("legacy").full_rollup_push_state,
        2
    );
    storage
        .record_sync_push_outcome(ts + 7_000, ts + 7_000, true, captured_epoch + 1, true)
        .expect("modern worker ack");
    assert_eq!(
        storage.get_sync_config_state().expect("modern").full_rollup_push_state,
        0
    );
}

#[test]
fn split_sync_envelope_batches_chunks_deltas_and_tombstones_preserving_snapshots() {
    use crate::domain::{
        SyncDeletedHourlyBucket, SyncEnvelopeV1, SyncHourlyDelta, SyncPaygSnapshot,
        SyncSubscriptionSnapshot,
    };

    let make_delta = |idx: i64| SyncHourlyDelta {
        provider_id: "antigravity".to_string(),
        model_id: format!("m-{idx}"),
        bucket_start_ms: 1_797_300_000_000 + idx * HOUR_MS,
        request_count: 1,
        observable_step_count: 0,
        input_tokens: 100,
        output_tokens: 20,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        estimated_cost_micro_usd: 100,
        cache_saved_micro_usd: 0,
        total_duration_ms: 500,
        tps_sample_count: 1,
        tps_sum: 40.0,
        max_output_tps: 40.0,
        updated_at_ms: 1_797_300_001_000,
    };

    let base_env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "dev-chunk".to_string(),
        device_display_name: "ChunkPC".to_string(),
        generated_at_ms: 1_797_300_010_000,
        since_watermark_ms: 0,
        hourly_deltas: (0..5).map(make_delta).collect(),
        deleted_hourly_buckets: vec![
            SyncDeletedHourlyBucket {
                provider_id: "codex".to_string(),
                model_id: "codex-unknown".to_string(),
                bucket_start_ms: 1_797_300_000_000,
                deleted_at_ms: 1_797_300_005_000,
            },
            SyncDeletedHourlyBucket {
                provider_id: "antigravity".to_string(),
                model_id: "old".to_string(),
                bucket_start_ms: 1_797_303_600_000,
                deleted_at_ms: 1_797_300_006_000,
            },
        ],
        replace_all_rollups: false,
        subscription_snapshots: vec![SyncSubscriptionSnapshot {
            plan_id: "sub-1".to_string(),
            provider_id: "codex".to_string(),
            plan_name: "Pro".to_string(),
            window_id: "5h".to_string(),
            window_label: "5h".to_string(),
            used_percent: 12.0,
            resets_at_ms: None,
            source: "official_api".to_string(),
            monthly_fee_micro_usd: 20_000_000,
            account_key: None,
            observed_at_ms: None,
            changed_at_ms: None,
        }],
        payg_snapshots: vec![SyncPaygSnapshot {
            account_id: "payg-1".to_string(),
            provider_id: "deepseek_harness".to_string(),
            account_name: "DS".to_string(),
            enabled: true,
            currency: Some("CNY".to_string()),
            total_balance_micro: Some(1_000_000),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            remaining_manual_balance_micro_usd: None,
            monthly_budget_micro_usd: None,
            today_cost_micro_usd: 0,
            month_cost_micro_usd: 0,
            fetched_at_ms: None,
            updated_at_ms: 1_797_300_001_000,
            account_key: None,
            device_scoped_spend: false,
            cycle_reset_ms: None,
        }],
    };

    // Full-replace chunking (max 2): 3 batches (2, 2, 1 deltas), only batch 0 has replace_all_rollups=true, tombstones stripped, snapshots preserved on all.
    let replace_batches = split_sync_envelope_batches(base_env.clone(), true, 2);
    assert_eq!(replace_batches.len(), 3);
    assert!(replace_batches[0].replace_all_rollups);
    assert!(!replace_batches[1].replace_all_rollups);
    assert!(!replace_batches[2].replace_all_rollups);
    assert_eq!(
        replace_batches.iter().map(|b| b.hourly_deltas.len()).collect::<Vec<_>>(),
        vec![2, 2, 1]
    );
    assert!(replace_batches.iter().all(|b| b.deleted_hourly_buckets.is_empty()));
    assert!(replace_batches.iter().all(|b| b.subscription_snapshots.len() == 1 && b.payg_snapshots.len() == 1));

    // Incremental chunking (max 3): 5 deltas + 2 tombstones = 7 items -> batches of 3, 3, 1.
    let inc_batches = split_sync_envelope_batches(base_env, false, 3);
    assert_eq!(inc_batches.len(), 3);
    assert!(inc_batches.iter().all(|b| !b.replace_all_rollups));
    assert_eq!(
        inc_batches
            .iter()
            .map(|b| (b.hourly_deltas.len(), b.deleted_hourly_buckets.len()))
            .collect::<Vec<_>>(),
        vec![(3, 0), (2, 1), (0, 1)]
    );
}

#[test]
fn antigravity_active_local_usage_detection_distinguishes_live_local_collection_from_stale_cli_only() {
    let now_ms = 1_797_600_000_000i64;
    let make_ag_event = |device_id: &str, suffix: &str, timestamp_ms: i64| NormalizedUsageEvent {
        event_id: compute_event_id("antigravity", "sess-ag", suffix, timestamp_ms),
        device_id: device_id.to_string(),
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        session_id: "sess-ag".to_string(),
        project_label: "antigravity".to_string(),
        model_id: "gemini-4-carbon".to_string(),
        timestamp_ms,
        input_tokens: 1_200,
        output_tokens: 300,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_000),
        ttft_ms: None,
        output_tps: Some(300.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };

    // 1. Empty DB -> false
    let empty_storage = Storage::open_in_memory().expect("empty db");
    assert!(!empty_storage
        .has_active_local_antigravity_usage(now_ms)
        .expect("empty check"));

    // 2. Only stale provider_balances (no local events/cursors) -> false
    let stale_storage = Storage::open_in_memory().expect("stale db");
    let local_dev = stale_storage.local_device().expect("local device");
    stale_storage
        .upsert_provider_balance(&ProviderBalanceSnapshot {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            currency: "QUOTA".to_string(),
            total_balance_micro: None,
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: now_ms - 3 * DAY_MS,
        })
        .expect("seed stale balance");
    assert!(!stale_storage
        .has_active_local_antigravity_usage(now_ms)
        .expect("balance only check"));

    // Stale local event older than both CLI balance and 24h -> still false
    stale_storage
        .ingest_events_with_cursor(
            &[make_ag_event(&local_dev.device_id, "old-1", now_ms - 4 * DAY_MS)],
            None,
            &[],
        )
        .expect("ingest old event");
    assert!(!stale_storage
        .has_active_local_antigravity_usage(now_ms)
        .expect("stale event older than balance check"));

    // 3. Local usage_events newer than provider_balances (even >24h ago) -> true
    stale_storage
        .ingest_events_with_cursor(
            &[make_ag_event(&local_dev.device_id, "newer-1", now_ms - 2 * DAY_MS)],
            None,
            &[],
        )
        .expect("ingest newer event");
    assert!(stale_storage
        .has_active_local_antigravity_usage(now_ms)
        .expect("event newer than balance check"));

    // 4. Local usage_events within last 24h even if balance timestamp is slightly newer -> true
    let recent_storage = Storage::open_in_memory().expect("recent db");
    let recent_dev = recent_storage.local_device().expect("local device");
    recent_storage
        .upsert_provider_balance(&ProviderBalanceSnapshot {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            currency: "QUOTA".to_string(),
            total_balance_micro: None,
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: now_ms - 295_000,
        })
        .expect("seed slightly newer balance");
    recent_storage
        .ingest_events_with_cursor(
            &[make_ag_event(&recent_dev.device_id, "recent-1", now_ms - 300_000)],
            None,
            &[],
        )
        .expect("ingest recent event");
    assert!(recent_storage
        .has_active_local_antigravity_usage(now_ms)
        .expect("recent 24h event check"));

    // 5. Remote device usage_events with zero local events and zero local cursors -> false
    let remote_storage = Storage::open_in_memory().expect("remote db");
    let local_on_remote = remote_storage.local_device().expect("local device");
    assert_ne!(local_on_remote.device_id, "remote-mac");
    remote_storage
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-mac', 'Mac', 'remote', ?1)",
                params![now_ms],
            )?;
            Ok(())
        })
        .expect("seed remote device");
    remote_storage
        .ingest_events_with_cursor(
            &[make_ag_event("remote-mac", "remote-1", now_ms - 60_000)],
            None,
            &[],
        )
        .expect("ingest remote event");
    assert!(!remote_storage
        .has_active_local_antigravity_usage(now_ms)
        .expect("remote-only event check"));

    // 6. Local ingestion cursor newer than stale CLI balance -> true
    remote_storage
        .ingest_events_with_cursor(
            &[],
            Some(&IngestionCursor {
                source_path: "C:/Users/tester/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript.jsonl".to_string(),
                provider_id: provider_ids::ANTIGRAVITY.to_string(),
                file_identity: "id-1".to_string(),
                byte_offset: 512,
                last_line_hash: "hash-1".to_string(),
                updated_at_ms: now_ms - 10_000,
            }),
            &[],
        )
        .expect("ingest local cursor");
    assert!(remote_storage
        .has_active_local_antigravity_usage(now_ms)
        .expect("local cursor check"));
}

#[test]
fn v23_migration_drops_titles_that_are_notes_of_a_host_app() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v22_to_v23.sqlite");
    let storage = Storage::open_file(&db_path).expect("seed base db");
    storage
        .with_conn(|conn| {
            for (key, title, source) in [
                ("claude_code:note", "[客户端说明] 系统追加的环境说明，不是用户消息…", "derived"),
                ("codex:orca", "[From Orca Lead] 检查悬浮窗", "derived"),
                ("codex:own", "[输入说明] 把 CSV 转成 JSON", "user_prompt"),
                ("codex:bg", "后台会话", "background"),
            ] {
                conn.execute(
                    "INSERT INTO session_titles (session_key, provider_id, title, source, updated_at_ms)
                     VALUES (?1, 'codex', ?2, ?3, 1)",
                    params![key, title, source],
                )?;
            }
            conn.execute("DELETE FROM schema_migrations WHERE version >= 23", [])?;
            Ok(())
        })
        .expect("rewind to v22");
    drop(storage);

    let titles: Vec<(String, String)> = Storage::open_file(&db_path)
        .expect("run v23 migration")
        .with_conn(|conn| {
            Ok(conn
                .prepare("SELECT session_key, title FROM session_titles ORDER BY session_key")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .expect("titles");
    let expected = [("codex:bg", "后台会话"), ("codex:orca", "检查悬浮窗"), ("codex:own", "[输入说明] 把 CSV 转成 JSON")];
    assert_eq!(titles, expected.map(|(k, t)| (k.to_string(), t.to_string())));
}

#[test]
fn quota_changed_at_tracks_actual_movement_locally_and_across_sync() {
    let storage = Storage::open_in_memory().expect("open");
    let t0 = 1_770_000_000_000i64;
    let reset_a = t0 + 5 * HOUR_MS;

    // Initial observation has no prior value to diff against.
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "5h".to_string(),
            used_percent: 100.0,
            window_minutes: Some(300),
            resets_at_ms: Some(reset_a),
            observed_at_ms: t0,
            source: Some("official_log_snapshot".to_string()),
            plan_hint: Some("ChatGPT Plus".to_string()),
            account_key: None,
        }])
        .expect("initial");
    let env0 = storage.build_sync_envelope_v1(0, t0 + 1_000).expect("env0");
    assert_eq!(env0.subscription_snapshots[0].changed_at_ms, None);

    // Identical poll later does not fabricate a change.
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "5h".to_string(),
            used_percent: 100.0,
            window_minutes: Some(300),
            resets_at_ms: Some(reset_a + 15_000), // small clock jitter (<60s)
            observed_at_ms: t0 + 60_000,
            source: Some("official_log_snapshot".to_string()),
            plan_hint: Some("ChatGPT Plus".to_string()),
            account_key: None,
        }])
        .expect("unchanged");
    let env1 = storage.build_sync_envelope_v1(0, t0 + 61_000).expect("env1");
    assert_eq!(env1.subscription_snapshots[0].changed_at_ms, None);

    // An actual used_percent movement stamps changed_at_ms.
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "5h".to_string(),
            used_percent: 25.0,
            window_minutes: Some(300),
            resets_at_ms: Some(reset_a + 5 * HOUR_MS),
            observed_at_ms: t0 + 120_000,
            source: Some("official_log_snapshot".to_string()),
            plan_hint: Some("ChatGPT Plus".to_string()),
            account_key: None,
        }])
        .expect("changed");
    let env2 = storage.build_sync_envelope_v1(0, t0 + 121_000).expect("env2");
    assert_eq!(env2.subscription_snapshots[0].changed_at_ms, Some(t0 + 120_000));

    // A later poll without movement preserves the previous changed_at_ms.
    storage
        .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "5h".to_string(),
            used_percent: 25.0,
            window_minutes: Some(300),
            resets_at_ms: Some(reset_a + 5 * HOUR_MS),
            observed_at_ms: t0 + 180_000,
            source: Some("official_log_snapshot".to_string()),
            plan_hint: Some("ChatGPT Plus".to_string()),
            account_key: None,
        }])
        .expect("steady");
    let env3 = storage.build_sync_envelope_v1(0, t0 + 181_000).expect("env3");
    assert_eq!(env3.subscription_snapshots[0].changed_at_ms, Some(t0 + 120_000));

    // Peer sync also detects movement even when sender omits changed_at_ms.
    let peer = Storage::open_in_memory().expect("peer");
    let make_env = |used_a: f64, used_b: f64, gen_ms: i64| SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "remote-mac".to_string(),
        device_display_name: "Mac".to_string(),
        generated_at_ms: gen_ms,
        since_watermark_ms: 0,
        hourly_deltas: vec![],
        deleted_hourly_buckets: vec![],
        replace_all_rollups: false,
        subscription_snapshots: vec![
            SyncSubscriptionSnapshot {
                plan_id: "plan-a".to_string(),
                provider_id: "claude_code".to_string(),
                plan_name: "Claude".to_string(),
                window_id: "5h".to_string(),
                window_label: "5h".to_string(),
                used_percent: used_a,
                resets_at_ms: Some(t0 + 4 * HOUR_MS),
                source: "official_cli".to_string(),
                monthly_fee_micro_usd: 0,
                account_key: None,
                observed_at_ms: Some(gen_ms - 5_000),
                changed_at_ms: None,
            },
            SyncSubscriptionSnapshot {
                plan_id: "plan-b".to_string(),
                provider_id: "codex".to_string(),
                plan_name: "Codex".to_string(),
                window_id: "5h".to_string(),
                window_label: "5h".to_string(),
                used_percent: used_b,
                resets_at_ms: Some(t0 + 4 * HOUR_MS),
                source: "official_log_snapshot".to_string(),
                monthly_fee_micro_usd: 0,
                account_key: None,
                observed_at_ms: Some(gen_ms - 5_000),
                changed_at_ms: None,
            },
        ],
        payg_snapshots: vec![],
    };

    peer.apply_remote_sync_envelope_v1(&make_env(100.0, 20.0, t0 + 10_000), t0 + 10_000)
        .expect("sync1");
    peer.apply_remote_sync_envelope_v1(&make_env(100.0, 28.0, t0 + 70_000), t0 + 70_000)
        .expect("sync2");
    peer.apply_remote_sync_envelope_v1(&make_env(100.0, 28.0, t0 + 130_000), t0 + 130_000)
        .expect("sync3");

    let remote = peer.list_remote_subscription_snapshots().expect("list");
    let claude = remote.iter().find(|r| r.plan_id == "plan-a").expect("claude");
    let codex = remote.iter().find(|r| r.plan_id == "plan-b").expect("codex");
    assert_eq!(claude.changed_at_ms, None);
    assert_eq!(codex.changed_at_ms, Some(t0 + 65_000));
}

#[test]
fn full_refresh_preserves_changed_at_and_syncs_all_antigravity_pools() {
    let storage = Storage::open_in_memory().expect("open");
    let t0 = 1_770_000_000_000i64;
    let reset5 = t0 + 5 * HOUR_MS;
    let reset7 = t0 + 7 * DAY_MS;

    // Configure manual Google AI Pro plan (2 template rules) while CLI reports 4 model pools.
    let template = crate::subscription::subscription_plan_templates()
        .into_iter()
        .find(|t| t.template_id == "google_ai_pro")
        .expect("google_ai_pro template");
    storage
        .upsert_subscription_plan(&SubscriptionPlan {
            plan_id: "manual_antigravity".to_string(),
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            plan_name: template.plan_name,
            enabled: true,
            monthly_fee_micro_usd: template.monthly_fee_micro_usd,
            windows: template.windows,
            is_user_configured: true,
            auto_source: None,
            updated_at_ms: t0,
        })
        .expect("upsert plan");

    let mk = |name: &str, mins: i64, pct: f64, reset: i64, at: i64, acc: Option<&str>| {
        ObservedRateLimitWindow {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            window_name: name.to_string(),
            used_percent: pct,
            window_minutes: Some(mins),
            resets_at_ms: Some(reset),
            observed_at_ms: at,
            source: Some("official_cli".to_string()),
            plan_hint: Some("Google AI Pro".to_string()),
            account_key: acc.map(str::to_string),
        }
    };

    // First full CLI refresh: 4 pools, no prior values so changed_at_ms is None.
    storage
        .replace_provider_source_rate_limits(
            provider_ids::ANTIGRAVITY,
            "official_cli",
            &[
                mk("gemini-5h", 300, 10.0, reset5, t0, Some("v1:accA")),
                mk("gemini-7d", 10080, 5.0, reset7, t0, Some("v1:accA")),
                mk("3p-5h", 300, 40.0, reset5, t0, Some("v1:accA")),
                mk("3p-7d", 10080, 20.0, reset7, t0, Some("v1:accA")),
            ],
        )
        .expect("refresh 1");

    // Second full CLI refresh: only gemini-5h moves (10% -> 25%); others unchanged.
    storage
        .replace_provider_source_rate_limits(
            provider_ids::ANTIGRAVITY,
            "official_cli",
            &[
                mk("gemini-5h", 300, 25.0, reset5, t0 + 60_000, Some("v1:accA")),
                mk("gemini-7d", 10080, 5.0, reset7, t0 + 60_000, Some("v1:accA")),
                mk("3p-5h", 300, 40.0, reset5, t0 + 60_000, Some("v1:accA")),
                mk("3p-7d", 10080, 20.0, reset7, t0 + 60_000, Some("v1:accA")),
            ],
        )
        .expect("refresh 2");

    let env = storage
        .build_sync_envelope_v1(0, t0 + 65_000)
        .expect("build env");
    assert_eq!(env.subscription_snapshots.len(), 4);
    let gem5 = env
        .subscription_snapshots
        .iter()
        .find(|s| s.window_id == "gemini-5h")
        .expect("gemini-5h");
    let p35 = env
        .subscription_snapshots
        .iter()
        .find(|s| s.window_id == "3p-5h")
        .expect("3p-5h");
    assert_eq!(gem5.changed_at_ms, Some(t0 + 60_000));
    assert_eq!(p35.changed_at_ms, None);

    // Third refresh: same values preserve changed_at_ms; vanished pool is pruned.
    storage
        .replace_provider_source_rate_limits(
            provider_ids::ANTIGRAVITY,
            "official_cli",
            &[
                mk("gemini-5h", 300, 25.0, reset5, t0 + 120_000, Some("v1:accA")),
                mk("3p-5h", 300, 40.0, reset5, t0 + 120_000, Some("v1:accA")),
            ],
        )
        .expect("refresh 3");
    let env2 = storage
        .build_sync_envelope_v1(0, t0 + 125_000)
        .expect("build env2");
    assert_eq!(env2.subscription_snapshots.len(), 2);
    assert_eq!(
        env2.subscription_snapshots
            .iter()
            .find(|s| s.window_id == "gemini-5h")
            .unwrap()
            .changed_at_ms,
        Some(t0 + 60_000)
    );

    // Account switch resets changed_at_ms baseline.
    storage
        .replace_provider_source_rate_limits(
            provider_ids::ANTIGRAVITY,
            "official_cli",
            &[mk("gemini-5h", 300, 30.0, reset5, t0 + 180_000, Some("v1:accB"))],
        )
        .expect("refresh account B");
    let env3 = storage
        .build_sync_envelope_v1(0, t0 + 185_000)
        .expect("build env3");
    assert_eq!(env3.subscription_snapshots[0].changed_at_ms, None);
}

#[test]
fn remote_sync_trusts_sender_changed_at_is_idempotent_on_replay_and_resets_on_account_switch() {
    let peer = Storage::open_in_memory().expect("peer");
    let t0 = 1_770_000_000_000i64;
    let reset = Some(t0 + 20 * HOUR_MS);

    let make = |used: f64, observed: i64, changed: Option<i64>, acc: Option<&str>, gen_ms: i64| SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "remote-mac".to_string(),
        device_display_name: "Mac".to_string(),
        generated_at_ms: gen_ms,
        since_watermark_ms: 0,
        hourly_deltas: vec![],
        deleted_hourly_buckets: vec![],
        replace_all_rollups: false,
        subscription_snapshots: vec![SyncSubscriptionSnapshot {
            plan_id: "auto_claude".to_string(),
            provider_id: "claude_code".to_string(),
            plan_name: "Claude".to_string(),
            window_id: "5h".to_string(),
            window_label: "5h".to_string(),
            used_percent: used,
            resets_at_ms: reset,
            source: "official_cli".to_string(),
            monthly_fee_micro_usd: 0,
            account_key: acc.map(str::to_string),
            observed_at_ms: Some(observed),
            changed_at_ms: changed,
        }],
        payg_snapshots: vec![],
    };

    // Offline device: went 20% -> 100% at t0 + 1_000, kept polling until t0 + 10_000_000.
    peer.apply_remote_sync_envelope_v1(&make(20.0, t0, None, Some("v1:A"), t0), t0)
        .expect("sync 1");
    peer.apply_remote_sync_envelope_v1(
        &make(100.0, t0 + 10_000_000, Some(t0 + 1_000), Some("v1:A"), t0 + 10_000_000),
        t0 + 10_000_000,
    )
    .expect("sync 2");
    assert_eq!(
        peer.list_remote_subscription_snapshots().unwrap()[0].changed_at_ms,
        Some(t0 + 1_000),
        "must not inflate old exhaustion change time to latest poll time"
    );

    // Identical replay with a future sender clock must stay idempotent.
    let future_env = make(100.0, t0 + 20_000_000, Some(t0 + 20_000_000), Some("v1:C"), t0 + 20_000_000);
    peer.apply_remote_sync_envelope_v1(&future_env, t0 + 11_000_000)
        .expect("future 1");
    assert_eq!(
        peer.list_remote_subscription_snapshots().unwrap()[0].changed_at_ms,
        Some(t0 + 11_000_000)
    );
    peer.apply_remote_sync_envelope_v1(&future_env, t0 + 11_500_000)
        .expect("future replay");
    assert_eq!(
        peer.list_remote_subscription_snapshots().unwrap()[0].changed_at_ms,
        Some(t0 + 11_000_000),
        "replaying identical snapshot must not drift changed_at_ms forward"
    );

    // Switching from account C (+11_000_000) to account B (+2_000) must not inherit C's timestamp.
    peer.apply_remote_sync_envelope_v1(
        &make(100.0, t0 + 11_600_000, Some(t0 + 2_000), Some("v1:B"), t0 + 11_600_000),
        t0 + 11_600_000,
    )
    .expect("switch to B");
    assert_eq!(
        peer.list_remote_subscription_snapshots().unwrap()[0].changed_at_ms,
        Some(t0 + 2_000)
    );

    // Offline 0% -> 33% -> 0% cycle returning to the same value still adopts legitimate newer changed_at_ms.
    let resetless = |used: f64, observed: i64, changed: Option<i64>, gen_ms: i64| SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "remote-mac".to_string(),
        device_display_name: "Mac".to_string(),
        generated_at_ms: gen_ms,
        since_watermark_ms: 0,
        hourly_deltas: vec![],
        deleted_hourly_buckets: vec![],
        replace_all_rollups: false,
        subscription_snapshots: vec![SyncSubscriptionSnapshot {
            plan_id: "auto_claude".to_string(),
            provider_id: "claude_code".to_string(),
            plan_name: "Claude".to_string(),
            window_id: "5h".to_string(),
            window_label: "5h".to_string(),
            used_percent: used,
            resets_at_ms: None,
            source: "official_cli".to_string(),
            monthly_fee_micro_usd: 0,
            account_key: Some("v1:D".to_string()),
            observed_at_ms: Some(observed),
            changed_at_ms: changed,
        }],
        payg_snapshots: vec![],
    };
    peer.apply_remote_sync_envelope_v1(
        &resetless(0.0, t0 + 4_000_000, Some(t0 + 4_000_000), t0 + 4_000_000),
        t0 + 4_100_000,
    )
    .expect("baseline 0%");
    peer.apply_remote_sync_envelope_v1(
        &resetless(0.0, t0 + 7_000_000, Some(t0 + 7_000_000), t0 + 7_000_000),
        t0 + 7_100_000,
    )
    .expect("returned to 0% after offline cycle");
    assert_eq!(
        peer.list_remote_subscription_snapshots().unwrap()[0].changed_at_ms,
        Some(t0 + 7_000_000)
    );

    // Gradual 0.02% increments (e.g. Antigravity gemini-7d) must record changed_at_ms.
    let local = Storage::open_in_memory().expect("local");
    let mk_small = |pct: f64, at: i64| ObservedRateLimitWindow {
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        window_name: "gemini-7d".to_string(),
        used_percent: pct,
        window_minutes: Some(10080),
        resets_at_ms: Some(t0 + 7 * DAY_MS),
        observed_at_ms: at,
        source: Some("official_cli".to_string()),
        plan_hint: Some("Google AI Pro".to_string()),
        account_key: Some("v1:grad".to_string()),
    };
    local
        .replace_provider_source_rate_limits(
            provider_ids::ANTIGRAVITY,
            "official_cli",
            &[mk_small(10.00, t0)],
        )
        .expect("grad 0");
    local
        .replace_provider_source_rate_limits(
            provider_ids::ANTIGRAVITY,
            "official_cli",
            &[mk_small(10.02, t0 + 60_000)],
        )
        .expect("grad 1");
    let grad_env = local.build_sync_envelope_v1(0, t0 + 65_000).expect("grad env");
    assert_eq!(grad_env.subscription_snapshots[0].changed_at_ms, Some(t0 + 60_000));
}

#[test]
fn v24_to_v25_migration_merges_and_reprices_versionless_gemini_neon_across_local_and_remote_tables() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v24_to_v25.sqlite");
    let ts = 1_797_854_450_000i64;
    let bucket = ts.div_euclid(HOUR_MS) * HOUR_MS;
    let newer_bucket = bucket + HOUR_MS;
    let day_bucket = bucket.div_euclid(DAY_MS) * DAY_MS;

    {
        let storage = Storage::open_file(&db_path).expect("seed base db");
        storage
            .with_conn(|conn| {
                let local: String =
                    conn.query_row("SELECT device_id FROM devices LIMIT 1", [], |r| r.get(0))?;

                // Simulate synced DB so full_rollup_push_state will be queued on local rebuild.
                conn.execute(
                    "UPDATE sync_state SET last_push_watermark_ms = ?1, full_rollup_push_state = 0 WHERE id = 1",
                    params![ts - 10_000],
                )?;

                // Local events: pre-v25 versionless codenames (priced at _default_antigravity $1.25/$10/$0.125)
                // alongside canonical gemini-4-neon and distinct gemini-helium.
                for (id, model, old_cost) in [
                    ("ev-neon-vless", "gemini-neon", 2_250_000i64),
                    ("ev-neon-v4", "gemini-4-neon", 4_500_000i64),
                    ("ev-carbon-vless", "gemini-carbon", 2_250_000i64),
                    ("ev-hyd-vless", "gemini-hydrogen", 2_250_000i64),
                    ("ev-helium", "gemini-helium", 2_250_000i64),
                ] {
                    conn.execute(
                        r#"
                        INSERT INTO usage_events (
                            event_id, device_id, provider_id, session_id, project_label, model_id,
                            timestamp_ms, input_tokens, output_tokens, cache_read_tokens,
                            cache_write_tokens, reasoning_tokens, observable_only,
                            duration_ms, ttft_ms, output_tps, estimated_cost_micro_usd, cache_saved_micro_usd
                        ) VALUES (?1, ?2, 'antigravity', 's1', 'p', ?3, ?4, 1000000, 100000, 0, 0, 0, 0, 1000, NULL, NULL, ?5, 0)
                        "#,
                        params![id, local, model, ts, old_cost],
                    )?;
                }

                // Remote peer ('Columbula') with colliding `gemini-neon` (fallback-priced at $0.19)
                // and `gemini-4-neon` rows in hourly/daily rollups + `remote_activity`.
                conn.execute(
                    "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-columbula', 'Columbula', 'remote', 0)",
                    [],
                )?;
                // `gemini-neon`: 37,447 in + 8,725 out + 445,612 cache_read, old fallback cost 189,760, saved 501,314
                conn.execute(
                    r#"
                    INSERT INTO usage_hourly_rollups (
                        device_id, provider_id, model_id, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                    ) VALUES ('remote-columbula', 'antigravity', 'gemini-neon', ?1, 2, 0, 37447, 8725, 445612, 0, 0, 189760, 501314, 0, 0, 0.0, 0.0, ?2)
                    "#,
                    params![bucket, bucket + 3_394_295],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO usage_hourly_rollups (
                        device_id, provider_id, model_id, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                    ) VALUES ('remote-columbula', 'antigravity', 'gemini-4-neon', ?1, 10, 0, 100000, 10000, 200000, 0, 0, 480000, 570000, 5000, 10, 800.0, 120.0, ?2)
                    "#,
                    params![bucket, bucket + 3_200_000],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO usage_daily_rollups (
                        device_id, provider_id, model_id, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                    ) VALUES ('remote-columbula', 'antigravity', 'gemini-neon', ?1, 2, 0, 37447, 8725, 445612, 0, 0, 189760, 501314, 0, 0, 0.0, 0.0, ?2)
                    "#,
                    params![day_bucket, bucket + 3_394_295],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO usage_daily_rollups (
                        device_id, provider_id, model_id, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                    ) VALUES ('remote-columbula', 'antigravity', 'gemini-4-neon', ?1, 10, 0, 100000, 10000, 200000, 0, 0, 480000, 570000, 5000, 10, 800.0, 120.0, ?2)
                    "#,
                    params![day_bucket, bucket + 3_200_000],
                )?;

                // `remote_activity`: `gemini-4-neon` has newer_bucket, `gemini-neon` has older bucket;
                // plus a second remote device where both rows share the same bucket.
                conn.execute(
                    "INSERT INTO remote_activity (device_id, provider_id, model_id, bucket_start_ms, usage_total, updated_at_ms, last_active_at_ms) VALUES ('remote-columbula', 'antigravity', 'gemini-neon', ?1, 491786, ?2, ?2)",
                    params![bucket, bucket + 3_394_295],
                )?;
                conn.execute(
                    "INSERT INTO remote_activity (device_id, provider_id, model_id, bucket_start_ms, usage_total, updated_at_ms, last_active_at_ms) VALUES ('remote-columbula', 'antigravity', 'gemini-4-neon', ?1, 398578, ?2, ?2)",
                    params![newer_bucket, newer_bucket + 144_723],
                )?;
                conn.execute(
                    "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-same-bucket', 'SameBucket', 'remote', 0)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO remote_activity (device_id, provider_id, model_id, bucket_start_ms, usage_total, updated_at_ms, last_active_at_ms) VALUES ('remote-same-bucket', 'antigravity', 'gemini-neon', ?1, 1000, ?2, ?2)",
                    params![bucket, bucket + 500],
                )?;
                conn.execute(
                    "INSERT INTO remote_activity (device_id, provider_id, model_id, bucket_start_ms, usage_total, updated_at_ms, last_active_at_ms) VALUES ('remote-same-bucket', 'antigravity', 'gemini-4-neon', ?1, 2500, ?2, ?2)",
                    params![bucket, bucket + 200],
                )?;

                conn.execute("DELETE FROM schema_migrations WHERE version >= 25", [])?;
                Ok(())
            })
            .expect("rewind to v24");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v24 -> latest");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);
            let v25_applied: i64 = conn.query_row(
                "SELECT COUNT(*) FROM schema_migrations WHERE version = 25",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(v25_applied, 1);

            // 1. Local usage_events merged into gemini-4-*, while gemini-helium stays gemini-helium.
            let local_models: Vec<String> = conn
                .prepare("SELECT DISTINCT model_id FROM usage_events ORDER BY model_id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(
                local_models,
                vec![
                    "gemini-4-carbon".to_string(),
                    "gemini-4-hydrogen".to_string(),
                    "gemini-4-neon".to_string(),
                    "gemini-helium".to_string(),
                ]
            );

            // Local `ev-neon-vless` repriced at gemini-4-neon ($3.00 in + $1.50 out = $4.50 = 4,500,000 micro-USD).
            let repriced_local_neon: i64 = conn.query_row(
                "SELECT estimated_cost_micro_usd FROM usage_events WHERE event_id = 'ev-neon-vless'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(repriced_local_neon, 4_500_000);

            // 2. No `gemini-neon` remains in rollups or `remote_activity`.
            for table in ["usage_hourly_rollups", "usage_daily_rollups", "remote_activity"] {
                let leftover: i64 = conn.query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE model_id = 'gemini-neon'"),
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(leftover, 0, "leftover gemini-neon in {table}");
            }

            // 3. Remote `Columbula` bucket merged AND repriced at gemini-4-neon ($3/$15/$0.15):
            //    repriced gemini-neon cost = round((37447*3 + 8725*15 + 445612*0.15)) = 310,058 micro-USD
            //    repriced gemini-neon saved = round(445612 * 2.85) = 1,269,994 micro-USD
            //    merged cost = 480,000 + 310,058 = 790,058; merged saved = 570,000 + 1,269,994 = 1,839,994
            //    remote updated_at_ms preserved at MAX(bucket+3_200_000, bucket+3_394_295) = bucket+3_394_295.
            let remote_h: (i64, i64, i64, i64, i64) = conn.query_row(
                r#"
                SELECT request_count, input_tokens, estimated_cost_micro_usd, cache_saved_micro_usd, updated_at_ms
                FROM usage_hourly_rollups
                WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1
                "#,
                params![bucket],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            assert_eq!(
                remote_h,
                (12, 137_447, 790_058, 1_839_994, bucket + 3_394_295)
            );

            let remote_d: (i64, i64, i64) = conn.query_row(
                r#"
                SELECT request_count, estimated_cost_micro_usd, cache_saved_micro_usd
                FROM usage_daily_rollups
                WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1
                "#,
                params![day_bucket],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(remote_d, (12, 790_058, 1_839_994));

            // 4. `remote_activity` kept newer bucket for `remote-columbula` and summed same-bucket usage for `remote-same-bucket`.
            let act_columbula: (i64, i64) = conn.query_row(
                "SELECT bucket_start_ms, usage_total FROM remote_activity WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(act_columbula, (newer_bucket, 398_578));

            let act_same: (i64, i64, i64) = conn.query_row(
                "SELECT bucket_start_ms, usage_total, updated_at_ms FROM remote_activity WHERE device_id = 'remote-same-bucket' AND model_id = 'gemini-4-neon'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(act_same, (bucket, 3_500, bucket + 500));

            Ok(())
        })
        .expect("verify v25");

    assert_eq!(
        storage
            .get_sync_config_state()
            .expect("sync cfg")
            .full_rollup_push_state,
        1
    );
}

#[test]
fn v25_to_v26_migration_repairs_interrupted_v25_reprice_and_rehydrates_folded_remote_rollups() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v25_to_v26.sqlite");
    let now_ms = Utc::now().timestamp_millis();
    let updated_ms = now_ms - 60_000;
    let future_fetched_ms = now_ms + 365 * DAY_MS;
    let bucket = updated_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let day_bucket = bucket.div_euclid(DAY_MS) * DAY_MS;
    {
        let storage = Storage::open_file(&db_path).expect("seed base db");
        storage
            .with_conn(|conn| {
                let local_dev: String =
                    conn.query_row("SELECT device_id FROM devices LIMIT 1", [], |r| r.get(0))?;
                // Reconstruct exact v0.5.28 (v25) schemas without `account_key`, `device_scoped_spend`,
                // `raw_fetched_at_ms`, `remote_raw_hourly_rollups`, or `remote_devices_pending_rehydration`.
                conn.execute_batch(
                    r#"
                    DELETE FROM schema_migrations WHERE version >= 26;
                    DROP TABLE IF EXISTS provider_cycle_switches;
                    DROP TABLE IF EXISTS provider_cycle_state;
                    DROP TABLE IF EXISTS remote_raw_hourly_rollups;
                    DROP TABLE IF EXISTS remote_raw_hourly_tombstones;
                    DROP TABLE IF EXISTS remote_devices_pending_rehydration;
                    DROP TABLE provider_balances;
                    CREATE TABLE provider_balances (
                        provider_id TEXT PRIMARY KEY,
                        currency TEXT NOT NULL DEFAULT 'USD',
                        total_balance_micro INTEGER,
                        granted_balance_micro INTEGER,
                        topped_up_balance_micro INTEGER,
                        daily_quota_used_micro INTEGER,
                        daily_quota_limit_micro INTEGER,
                        fetched_at_ms INTEGER NOT NULL
                    );
                    DROP TABLE remote_payg_snapshots;
                    CREATE TABLE remote_payg_snapshots (
                        device_id TEXT NOT NULL,
                        device_display_name TEXT NOT NULL,
                        account_id TEXT NOT NULL,
                        provider_id TEXT NOT NULL,
                        account_name TEXT NOT NULL,
                        enabled INTEGER NOT NULL DEFAULT 1,
                        currency TEXT,
                        total_balance_micro INTEGER,
                        granted_balance_micro INTEGER,
                        topped_up_balance_micro INTEGER,
                        remaining_manual_balance_micro_usd INTEGER,
                        monthly_budget_micro_usd INTEGER,
                        today_cost_micro_usd INTEGER NOT NULL DEFAULT 0,
                        month_cost_micro_usd INTEGER NOT NULL DEFAULT 0,
                        fetched_at_ms INTEGER,
                        updated_at_ms INTEGER NOT NULL,
                        PRIMARY KEY (device_id, account_id)
                    );
                    "#,
                )?;
                // Simulate an interrupted v25 upgrade after `tx.commit()` before `recompute`:
                // canonical `gemini-4-neon` local event still holds fallback cost ($2.25) and
                // `full_rollup_push_state` is still 0 despite `last_push_watermark_ms > 0`.
                conn.execute(
                    r#"
                    UPDATE sync_state
                    SET last_push_watermark_ms = ?1,
                        last_pull_watermark_ms = ?2,
                        full_rollup_push_state = 0
                    WHERE id = 1
                    "#,
                    params![updated_ms - 5_000, updated_ms],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO usage_events (
                        event_id, device_id, provider_id, session_id, project_label, model_id,
                        timestamp_ms, input_tokens, output_tokens, cache_read_tokens,
                        cache_write_tokens, reasoning_tokens, observable_only,
                        duration_ms, ttft_ms, output_tps, estimated_cost_micro_usd, cache_saved_micro_usd
                    ) VALUES ('ev-interrupted-v25', ?1, 'antigravity', 's-v25', 'p', 'gemini-4-neon', ?2, 1000000, 100000, 0, 0, 0, 0, 1000, NULL, NULL, 2250000, 0)
                    "#,
                    params![local_dev, bucket + 1_000],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO provider_balances (provider_id, currency, total_balance_micro, fetched_at_ms)
                    VALUES ('deepseek_harness', 'CNY', 42000000, ?1)
                    "#,
                    params![updated_ms],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO provider_balances (provider_id, currency, total_balance_micro, fetched_at_ms)
                    VALUES ('codex', 'CREDITS', 766760000, ?1)
                    "#,
                    params![updated_ms],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO observed_rate_limits
                        (provider_id, window_name, used_percent, window_minutes, resets_at_ms, observed_at_ms, source, plan_hint, account_key)
                    VALUES
                        ('codex', 'secondary', 40.0, 10080, ?1, ?3, 'local_log', NULL, NULL),
                        ('codex', 'primary', 12.0, 10080, ?2, ?4, 'local_log', NULL, NULL)
                    "#,
                    params![
                        updated_ms + 86_400_000,
                        updated_ms + 3 * 86_400_000,
                        updated_ms,
                        updated_ms + 2_000,
                    ],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO remote_payg_snapshots (
                        device_id, device_display_name, account_id, provider_id, account_name,
                        enabled, currency, total_balance_micro, today_cost_micro_usd,
                        month_cost_micro_usd, fetched_at_ms, updated_at_ms
                    ) VALUES (
                        'fast-mac', 'FAST_MAC', 'auto_deepseek_harness', 'deepseek_harness',
                        'DeepSeek 官方账户余额', 1, 'CNY', 99000000, 0, 0, ?1, ?2
                    )
                    "#,
                    params![future_fetched_ms, updated_ms],
                )?;
                // Shipped v25 already folded `10 gemini-4-neon (480_000) + 2 gemini-neon (96_000)`
                // into `12 gemini-4-neon (576_000)` in `usage_hourly_rollups` / `usage_daily_rollups`.
                conn.execute(
                    "INSERT OR REPLACE INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('v25-remote', 'V25Remote', 'remote', ?1)",
                    params![bucket],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO usage_hourly_rollups (
                        device_id, provider_id, model_id, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                    ) VALUES ('v25-remote', 'antigravity', 'gemini-4-neon', ?1, 12, 0, 120000, 12000, 240000, 0, 0, 576000, 684000, 6000, 12, 960.0, 120.0, ?2)
                    "#,
                    params![bucket, bucket + 2_000],
                )?;
                conn.execute(
                    r#"
                    INSERT INTO usage_daily_rollups (
                        device_id, provider_id, model_id, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                    ) VALUES ('v25-remote', 'antigravity', 'gemini-4-neon', ?1, 12, 0, 120000, 12000, 240000, 0, 0, 576000, 684000, 6000, 12, 960.0, 120.0, ?2)
                    "#,
                    params![day_bucket, bucket + 2_000],
                )?;
                Ok(())
            })
            .expect("rewind to real v25 schema");
    }

    let storage = Storage::open_file(&db_path).expect("migrate v25 -> v26");
    storage
        .with_conn(|conn| {
            let ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))?;
            assert_eq!(ver, crate::storage::migrations::CURRENT_SCHEMA_VERSION);
            for col in ["account_key", "cycle_reset_ms"] {
                let has_col: i64 = conn.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM pragma_table_info('provider_balances') WHERE name = '{col}'"
                    ),
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(has_col, 1, "provider_balances missing {col}");
            }
            for col in [
                "account_key",
                "device_scoped_spend",
                "raw_fetched_at_ms",
                "cycle_reset_ms",
            ] {
                let has_col: i64 = conn.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM pragma_table_info('remote_payg_snapshots') WHERE name = '{col}'"
                    ),
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(has_col, 1, "remote_payg_snapshots missing {col}");
            }
            let has_raw_obs: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('remote_subscription_snapshots') WHERE name = 'raw_observed_at_ms'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_raw_obs, 1, "remote_subscription_snapshots missing raw_observed_at_ms");
            let has_reliable_reset: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('remote_subscription_snapshots') WHERE name = 'last_reliable_reset_ms'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_reliable_reset, 1, "remote_subscription_snapshots missing last_reliable_reset_ms");
            let has_invalidated_reset: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('remote_subscription_snapshots') WHERE name = 'invalidated_reset_ms'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_invalidated_reset, 1, "remote_subscription_snapshots missing invalidated_reset_ms");
            let has_switches_table: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'provider_cycle_state'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_switches_table, 1, "provider_cycle_state table missing");
            let has_tombstones_table: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'remote_raw_hourly_tombstones'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(has_tombstones_table, 1, "remote_raw_hourly_tombstones table missing");

            // Interrupted v25 local event cost ($2.25 -> $4.50) and local rollups are repaired:
            let repaired_ev_cost: i64 = conn.query_row(
                "SELECT estimated_cost_micro_usd FROM usage_events WHERE event_id = 'ev-interrupted-v25'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(repaired_ev_cost, 4_500_000);
            let local_dev: String =
                conn.query_row("SELECT device_id FROM devices WHERE platform != 'remote' LIMIT 1", [], |r| r.get(0))?;
            let repaired_local_rollup: i64 = conn.query_row(
                "SELECT estimated_cost_micro_usd FROM usage_hourly_rollups WHERE device_id = ?1 AND model_id = 'gemini-4-neon'",
                params![local_dev],
                |r| r.get(0),
            )?;
            assert_eq!(repaired_local_rollup, 4_500_000);

            // Folded v25 remote totals remain visible offline (12, 576_000) without synthetic raw seeding:
            let raw_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM remote_raw_hourly_rollups WHERE device_id = 'v25-remote'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(raw_count, 0, "folded v25 totals must not be seeded as synthetic raw rows");
            let offline_remote: (i64, i64) = conn.query_row(
                "SELECT request_count, estimated_cost_micro_usd FROM usage_hourly_rollups WHERE device_id = 'v25-remote'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(offline_remote, (12, 576_000));

            let (clamped_fetched, raw_fetched, scoped_flag): (i64, i64, i64) = conn.query_row(
                "SELECT fetched_at_ms, raw_fetched_at_ms, device_scoped_spend FROM remote_payg_snapshots WHERE device_id = 'fast-mac'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(clamped_fetched, updated_ms, "pre-v26 future fetched_at_ms must be clamped");
            assert_eq!(raw_fetched, future_fetched_ms, "raw_fetched_at_ms preserves original observation");
            assert_eq!(scoped_flag, 0, "legacy rows default device_scoped_spend to 0");

            let codex_bal_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM provider_balances WHERE provider_id = 'codex'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                codex_bal_count, 0,
                "v25 -> v26 migration must purge pre-switch X Codex Credits instead of tagging it with Y"
            );
            let codex_windows: Vec<String> = conn
                .prepare("SELECT window_name FROM observed_rate_limits WHERE provider_id = 'codex'")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(codex_windows, vec!["primary".to_string()]);
            Ok(())
        })
        .expect("verify v26");

    let cfg_after_mig = storage.get_sync_config_state().expect("sync cfg");
    assert_eq!(cfg_after_mig.full_rollup_push_state, 1, "interrupted v25 must queue full rollup push");
    assert_eq!(cfg_after_mig.last_pull_watermark_ms, 0, "folded remote v25 rows must schedule since=0 pull");

    let make_delta = |model: &str, req: i64, inp: i64, out: i64, cr: i64, cost: i64, saved: i64, upd: i64| {
        SyncHourlyDelta {
            provider_id: "antigravity".to_string(),
            model_id: model.to_string(),
            bucket_start_ms: bucket,
            request_count: req,
            observable_step_count: 0,
            input_tokens: inp,
            output_tokens: out,
            cache_read_tokens: cr,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            estimated_cost_micro_usd: cost,
            cache_saved_micro_usd: saved,
            total_duration_ms: req * 500,
            tps_sample_count: req,
            tps_sum: req as f64 * 80.0,
            max_output_tps: 120.0,
            updated_at_ms: upd,
        }
    };

    // 1. A partial pull (`since_watermark_ms > 0`, `!replace_all_rollups`, even with `has_more = true`)
    //    arriving before `since = 0` must NOT double-count `gemini-neon = 3` onto folded `12`
    //    (stays `12 / 576_000`), keeps DB watermark at `0`, and returns guarded `next_since_ms = 0, has_more = false`.
    let partial_pull = crate::sync_mobile::SyncPullResponseV1 {
        ok: true,
        error: None,
        server_seq_ms: updated_ms + 1_000,
        next_since_ms: updated_ms + 1_001,
        has_more: true,
        items: vec![crate::sync_mobile::SyncPullItemV1 {
            mode: "plaintext".to_string(),
            seq_ms: updated_ms + 1_000,
            device_id: "v25-remote".to_string(),
            envelope: Some(SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "v25-remote".to_string(),
                device_display_name: "V25Remote".to_string(),
                generated_at_ms: updated_ms + 1_000,
                since_watermark_ms: updated_ms,
                hourly_deltas: vec![make_delta("gemini-neon", 3, 30_000, 3_000, 60_000, 75_000, 67_500, bucket + 3_000)],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            }),
            encrypted_envelope: None,
        }],
    };
    let partial_report = storage
        .ingest_sync_pull_payload(
            &serde_json::to_string(&partial_pull).expect("json"),
            None,
            updated_ms + 1_500,
        )
        .expect("partial pull deferred");
    assert_eq!(partial_report.next_since_ms, 0, "rewound report must return guarded cursor 0");
    assert!(!partial_report.has_more, "rewound report must stop pagination immediately");
    assert_eq!(
        storage.get_sync_config_state().expect("cfg").last_pull_watermark_ms,
        0,
        "partial pull before rehydration must keep watermark at 0"
    );

    // 2. Authoritative `since = 0` Worker pull (`replace_all_rollups = false`, `since_watermark_ms = 0`)
    //    replaces the folded row with raw `gemini-4-neon = 10` (480_000) + `gemini-neon = 2` (repriced 96_000) -> 12 / 576_000.
    let rehydrate_pull = crate::sync_mobile::SyncPullResponseV1 {
        ok: true,
        error: None,
        server_seq_ms: updated_ms + 2_000,
        next_since_ms: updated_ms + 2_001,
        has_more: false,
        items: vec![crate::sync_mobile::SyncPullItemV1 {
            mode: "plaintext".to_string(),
            seq_ms: updated_ms + 2_000,
            device_id: "v25-remote".to_string(),
            envelope: Some(SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "v25-remote".to_string(),
                device_display_name: "V25Remote".to_string(),
                generated_at_ms: updated_ms + 2_000,
                since_watermark_ms: 0,
                hourly_deltas: vec![
                    make_delta("gemini-4-neon", 10, 100_000, 10_000, 200_000, 480_000, 570_000, bucket + 1_000),
                    make_delta("gemini-neon", 2, 20_000, 2_000, 40_000, 50_000, 45_000, bucket + 2_000),
                ],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            }),
            encrypted_envelope: None,
        }],
    };
    storage
        .ingest_sync_pull_payload(
            &serde_json::to_string(&rehydrate_pull).expect("json"),
            None,
            updated_ms + 2_500,
        )
        .expect("rehydrate pull");
    assert_eq!(
        storage.get_sync_config_state().expect("cfg").last_pull_watermark_ms,
        updated_ms + 2_001
    );

    // 3. Legacy peer's next incremental `gemini-neon = 3` updates 12 -> 13 (576_000 -> 624_000),
    //    and subsequent tombstone `DELETE gemini-neon` leaves 10 (480_000).
    let inc_pull = crate::sync_mobile::SyncPullResponseV1 {
        ok: true,
        error: None,
        server_seq_ms: updated_ms + 3_000,
        next_since_ms: updated_ms + 3_001,
        has_more: false,
        items: vec![crate::sync_mobile::SyncPullItemV1 {
            mode: "plaintext".to_string(),
            seq_ms: updated_ms + 3_000,
            device_id: "v25-remote".to_string(),
            envelope: Some(SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "v25-remote".to_string(),
                device_display_name: "V25Remote".to_string(),
                generated_at_ms: updated_ms + 3_000,
                since_watermark_ms: updated_ms + 2_001,
                hourly_deltas: vec![make_delta("gemini-neon", 3, 30_000, 3_000, 60_000, 75_000, 67_500, bucket + 3_000)],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            }),
            encrypted_envelope: None,
        }],
    };
    storage
        .ingest_sync_pull_payload(
            &serde_json::to_string(&inc_pull).expect("json"),
            None,
            updated_ms + 3_500,
        )
        .expect("inc pull");
    storage
        .with_conn(|conn| {
            let h: (i64, i64) = conn.query_row(
                "SELECT request_count, estimated_cost_micro_usd FROM usage_hourly_rollups WHERE device_id = 'v25-remote'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let d: (i64, i64) = conn.query_row(
                "SELECT request_count, estimated_cost_micro_usd FROM usage_daily_rollups WHERE device_id = 'v25-remote'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(h, (13, 624_000));
            assert_eq!(d, (13, 624_000));
            Ok(())
        })
        .expect("verify 13 / 624000");

    let tomb_pull = crate::sync_mobile::SyncPullResponseV1 {
        ok: true,
        error: None,
        server_seq_ms: updated_ms + 4_000,
        next_since_ms: updated_ms + 4_001,
        has_more: false,
        items: vec![crate::sync_mobile::SyncPullItemV1 {
            mode: "plaintext".to_string(),
            seq_ms: updated_ms + 4_000,
            device_id: "v25-remote".to_string(),
            envelope: Some(SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "v25-remote".to_string(),
                device_display_name: "V25Remote".to_string(),
                generated_at_ms: updated_ms + 4_000,
                since_watermark_ms: updated_ms + 3_001,
                hourly_deltas: Vec::new(),
                deleted_hourly_buckets: vec![SyncDeletedHourlyBucket {
                    provider_id: "antigravity".to_string(),
                    model_id: "gemini-neon".to_string(),
                    bucket_start_ms: bucket,
                    deleted_at_ms: bucket + 4_000,
                }],
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            }),
            encrypted_envelope: None,
        }],
    };
    storage
        .ingest_sync_pull_payload(
            &serde_json::to_string(&tomb_pull).expect("json"),
            None,
            updated_ms + 4_500,
        )
        .expect("tomb pull");
    storage
        .with_conn(|conn| {
            let h: (i64, i64) = conn.query_row(
                "SELECT request_count, estimated_cost_micro_usd FROM usage_hourly_rollups WHERE device_id = 'v25-remote'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let d: (i64, i64) = conn.query_row(
                "SELECT request_count, estimated_cost_micro_usd FROM usage_daily_rollups WHERE device_id = 'v25-remote'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(h, (10, 480_000));
            assert_eq!(d, (10, 480_000));
            Ok(())
        })
        .expect("verify 10 / 480000");

    // 4. A `since = 0, replace_all_rollups = false` plaintext baseline carrying `deleted_hourly_buckets`
    //    must record those raw tombstones so a delayed older raw delta cannot resurrect deleted usage.
    storage
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('v25-tomb-peer', 'TombPeer', 'remote', ?1)",
                params![bucket],
            )?;
            conn.execute(
                "INSERT INTO remote_devices_pending_rehydration (device_id, deferred_pull) VALUES ('v25-tomb-peer', 0)",
                [],
            )?;
            Ok(())
        })
        .expect("seed v25-tomb-peer");
    let baseline_with_tomb = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "v25-tomb-peer".to_string(),
        device_display_name: "TombPeer".to_string(),
        generated_at_ms: updated_ms + 5_000,
        since_watermark_ms: 0,
        hourly_deltas: vec![make_delta(
            "gemini-4-neon",
            10,
            100_000,
            10_000,
            200_000,
            480_000,
            570_000,
            bucket + 5_000,
        )],
        deleted_hourly_buckets: vec![SyncDeletedHourlyBucket {
            provider_id: "antigravity".to_string(),
            model_id: "gemini-neon".to_string(),
            bucket_start_ms: bucket,
            deleted_at_ms: bucket + 5_000,
        }],
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_envelope_v1(&baseline_with_tomb, updated_ms + 5_100)
        .expect("apply baseline with tomb");
    let delayed_raw_replay = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "v25-tomb-peer".to_string(),
        device_display_name: "TombPeer".to_string(),
        generated_at_ms: updated_ms + 5_200,
        since_watermark_ms: updated_ms + 5_000,
        hourly_deltas: vec![make_delta(
            "gemini-neon",
            2,
            20_000,
            2_000,
            40_000,
            50_000,
            45_000,
            bucket + 4_999,
        )],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_envelope_v1(&delayed_raw_replay, updated_ms + 5_300)
        .expect("delayed replay ignored by tombstone");
    storage
        .with_conn(|conn| {
            let h: (i64, i64) = conn.query_row(
                "SELECT request_count, estimated_cost_micro_usd FROM usage_hourly_rollups WHERE device_id = 'v25-tomb-peer'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(h, (10, 480_000), "baseline tombstone must block delayed raw replay");
            Ok(())
        })
        .expect("verify baseline tombstone");

    // 5. Truncated E2EE history (`since_watermark_ms > 0`, `!replace_all_rollups` after Worker 500-item
    //    eviction) and retained encrypted continuation chunks (`since_watermark_ms == 0`,
    //    `!replace_all_rollups` after chunk 0 eviction) must preserve ambiguous cached v25 buckets
    //    without wiping history or rewinding pagination, while accepting all new unambiguous buckets
    //    across incremental and live envelopes until a genuine `replace_all_rollups = true` arrives.
    let jan_bucket = bucket - 30 * DAY_MS;
    let jan_day = jan_bucket.div_euclid(DAY_MS) * DAY_MS;
    let feb_bucket = bucket - 2 * DAY_MS;
    let feb_day = feb_bucket.div_euclid(DAY_MS) * DAY_MS;
    storage
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('v25-e2ee-jan', 'EncJan', 'remote', ?1)",
                params![jan_bucket],
            )?;
            conn.execute(
                r#"
                INSERT INTO usage_hourly_rollups (
                    device_id, provider_id, model_id, bucket_start_ms,
                    request_count, observable_step_count, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, reasoning_tokens,
                    estimated_cost_micro_usd, cache_saved_micro_usd,
                    total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                ) VALUES ('v25-e2ee-jan', 'antigravity', 'gemini-4-neon', ?1, 42, 0, 420000, 42000, 0, 0, 0, 1890000, 0, 4200, 42, 3360.0, 110.0, ?2)
                "#,
                params![jan_bucket, jan_bucket + 1_000],
            )?;
            conn.execute(
                r#"
                INSERT INTO usage_daily_rollups (
                    device_id, provider_id, model_id, bucket_start_ms,
                    request_count, observable_step_count, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, reasoning_tokens,
                    estimated_cost_micro_usd, cache_saved_micro_usd,
                    total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                ) VALUES ('v25-e2ee-jan', 'antigravity', 'gemini-4-neon', ?1, 42, 0, 420000, 42000, 0, 0, 0, 1890000, 0, 4200, 42, 3360.0, 110.0, ?2)
                "#,
                params![jan_day, jan_bucket + 1_000],
            )?;
            conn.execute(
                "INSERT INTO remote_devices_pending_rehydration (device_id, deferred_pull) VALUES ('v25-e2ee-jan', 0)",
                [],
            )?;
            conn.execute("UPDATE sync_state SET last_pull_watermark_ms = 0 WHERE id = 1", [])?;
            Ok(())
        })
        .expect("seed v25-e2ee-jan");
    let mut feb_delta_7 = make_delta(
        "gemini-4-neon",
        7,
        70_000,
        7_000,
        140_000,
        336_000,
        399_000,
        feb_bucket + 1_000,
    );
    feb_delta_7.bucket_start_ms = feb_bucket;
    let mut jan_ambiguous_inc = make_delta(
        "gemini-neon",
        3,
        30_000,
        3_000,
        60_000,
        75_000,
        67_500,
        jan_bucket + 5_000,
    );
    jan_ambiguous_inc.bucket_start_ms = jan_bucket;
    let truncated_e2ee_delta = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "v25-e2ee-jan".to_string(),
        device_display_name: "EncJan".to_string(),
        generated_at_ms: updated_ms + 6_000,
        since_watermark_ms: 900,
        hourly_deltas: vec![jan_ambiguous_inc, feb_delta_7],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_pull_item_v1("e2ee", &truncated_e2ee_delta, updated_ms + 6_100)
        .expect("apply truncated e2ee");
    storage
        .record_sync_pull_success(updated_ms + 6_001, updated_ms + 6_100)
        .expect("advance e2ee watermark");
    assert_eq!(
        storage.get_sync_config_state().expect("cfg").last_pull_watermark_ms,
        updated_ms + 6_001,
        "truncated E2EE stream must advance watermark without looping"
    );

    // Follow-up incremental + live update on the new February bucket must also apply cleanly.
    let mut feb_delta_9 = make_delta(
        "gemini-4-neon",
        9,
        90_000,
        9_000,
        180_000,
        432_000,
        513_000,
        feb_bucket + 2_000,
    );
    feb_delta_9.bucket_start_ms = feb_bucket;
    let later_e2ee_inc = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "v25-e2ee-jan".to_string(),
        device_display_name: "EncJan".to_string(),
        generated_at_ms: updated_ms + 6_200,
        since_watermark_ms: updated_ms + 6_000,
        hourly_deltas: vec![feb_delta_9],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_pull_item_v1("e2ee", &later_e2ee_inc, updated_ms + 6_250)
        .expect("apply later e2ee inc");

    let mut feb_live_11 = make_delta(
        "gemini-4-neon",
        11,
        110_000,
        11_000,
        220_000,
        528_000,
        627_000,
        feb_bucket + 3_000,
    );
    feb_live_11.bucket_start_ms = feb_bucket;
    let live_e2ee_inc = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "v25-e2ee-jan".to_string(),
        device_display_name: "EncJan".to_string(),
        generated_at_ms: updated_ms + 6_300,
        since_watermark_ms: updated_ms + 6_200,
        hourly_deltas: vec![feb_live_11],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_live_envelope_v1(live_e2ee_inc, updated_ms + 6_350)
        .expect("apply live e2ee inc");

    storage
        .with_conn(|conn| {
            let jan_reqs: i64 = conn.query_row(
                "SELECT request_count FROM usage_hourly_rollups WHERE device_id = 'v25-e2ee-jan' AND bucket_start_ms = ?1",
                params![jan_bucket],
                |r| r.get(0),
            )?;
            let jan_daily: i64 = conn.query_row(
                "SELECT request_count FROM usage_daily_rollups WHERE device_id = 'v25-e2ee-jan' AND bucket_start_ms = ?1",
                params![jan_day],
                |r| r.get(0),
            )?;
            let feb_reqs: i64 = conn.query_row(
                "SELECT request_count FROM usage_hourly_rollups WHERE device_id = 'v25-e2ee-jan' AND bucket_start_ms = ?1",
                params![feb_bucket],
                |r| r.get(0),
            )?;
            let feb_daily: i64 = conn.query_row(
                "SELECT request_count FROM usage_daily_rollups WHERE device_id = 'v25-e2ee-jan' AND bucket_start_ms = ?1",
                params![feb_day],
                |r| r.get(0),
            )?;
            assert_eq!(jan_reqs, 42, "truncated E2EE stream must preserve cached January hourly usage without double-counting");
            assert_eq!(jan_daily, 42, "truncated E2EE stream must preserve cached January daily usage");
            assert_eq!(feb_reqs, 11, "truncated E2EE stream must accept and update new unambiguous February hourly usage");
            assert_eq!(feb_daily, 11, "truncated E2EE stream must rebuild February daily usage");
            Ok(())
        })
        .expect("verify preserved January + ingested February E2EE usage");

    // 6. A retained encrypted continuation chunk (`since_watermark_ms == 0, replace_all_rollups == false`
    //    left first after 499 incrementals evicted chunk 0 of a 1,201-bucket full upload) must NOT be
    //    mistaken for a full baseline, preserving all 1,200 older cached v25 buckets while accepting
    //    the continuation's 1,201st bucket; whereas a full 2-chunk E2EE replacement (`chunk 0` with
    //    `replace_all_rollups = true` + `chunk 1` with `replace_all_rollups = false`) replaces cleanly.
    let cont_base = bucket - 2_000 * HOUR_MS;
    storage
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('v25-e2ee-cont', 'EncCont', 'remote', ?1)",
                params![cont_base],
            )?;
            for idx in 0..1_200i64 {
                let b_ms = cont_base + idx * HOUR_MS;
                conn.execute(
                    r#"
                    INSERT INTO usage_hourly_rollups (
                        device_id, provider_id, model_id, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                    ) VALUES ('v25-e2ee-cont', 'antigravity', 'gemini-4-neon', ?1, 1, 0, 1000, 100, 0, 0, 0, 4500, 0, 100, 1, 80.0, 80.0, ?2)
                    "#,
                    params![b_ms, b_ms + 500],
                )?;
            }
            conn.execute(
                "INSERT INTO remote_devices_pending_rehydration (device_id, deferred_pull) VALUES ('v25-e2ee-cont', 0)",
                [],
            )?;
            Ok(())
        })
        .expect("seed 1200 v25 buckets");

    let mut bucket_1201 = make_delta(
        "gemini-4-neon",
        5,
        50_000,
        5_000,
        0,
        225_000,
        0,
        cont_base + 1_200 * HOUR_MS + 500,
    );
    bucket_1201.bucket_start_ms = cont_base + 1_200 * HOUR_MS;
    let retained_continuation_chunk = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "v25-e2ee-cont".to_string(),
        device_display_name: "EncCont".to_string(),
        generated_at_ms: updated_ms + 7_000,
        since_watermark_ms: 0,
        hourly_deltas: vec![bucket_1201.clone()],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_pull_item_v1("e2ee", &retained_continuation_chunk, updated_ms + 7_100)
        .expect("apply retained continuation chunk");
    storage
        .with_conn(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM usage_hourly_rollups WHERE device_id = 'v25-e2ee-cont'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                count, 1_201,
                "retained E2EE continuation chunk must preserve all 1,200 cached v25 buckets and add bucket #1,201"
            );
            Ok(())
        })
        .expect("verify 1201 buckets preserved");

    // Genuine 2-chunk E2EE full replacement (`replace_all_rollups = true` on chunk 0, `false` on chunk 1)
    let full_e2ee_env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "v25-e2ee-cont".to_string(),
        device_display_name: "EncCont".to_string(),
        generated_at_ms: updated_ms + 8_000,
        since_watermark_ms: 0,
        hourly_deltas: (0..2i64)
            .map(|idx| {
                let mut d = make_delta(
                    "gemini-4-neon",
                    2,
                    20_000,
                    2_000,
                    0,
                    90_000,
                    0,
                    cont_base + idx * HOUR_MS + 900,
                );
                d.bucket_start_ms = cont_base + idx * HOUR_MS;
                d
            })
            .collect(),
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: true,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    let chunks = crate::storage::repository::split_sync_envelope_batches(full_e2ee_env, true, 1);
    assert_eq!(chunks.len(), 2);
    assert!(chunks[0].replace_all_rollups);
    assert!(!chunks[1].replace_all_rollups);
    for chunk in &chunks {
        storage
            .apply_remote_sync_pull_item_v1("e2ee", chunk, updated_ms + 8_100)
            .expect("apply full e2ee replacement chunk");
    }
    storage
        .with_conn(|conn| {
            let (count, total_reqs): (i64, i64) = conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(request_count), 0) FROM usage_hourly_rollups WHERE device_id = 'v25-e2ee-cont'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let still_pending: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote_devices_pending_rehydration WHERE device_id = 'v25-e2ee-cont')",
                [],
                |r| r.get(0),
            )?;
            assert_eq!((count, total_reqs), (2, 4));
            assert!(!still_pending);
            Ok(())
        })
        .expect("verify 2-chunk full e2ee replacement");
}

#[test]
fn payg_hint_mid_cycle_switch_clears_changed_at_and_invalidates_independently_of_window_order() {
    let t = 1_795_000_000_000i64;
    let reset_x = t + 4 * DAY_MS + 123_000;
    let reset_y = t + 2 * DAY_MS + 456_000;

    for five_h_first in [true, false] {
        let viewer = Storage::open_in_memory().expect("open");
        let init_env = SyncEnvelopeV1 {
            schema_version: 1,
            device_id: "mac".to_string(),
            device_display_name: "MAC".to_string(),
            generated_at_ms: t,
            since_watermark_ms: 0,
            hourly_deltas: Vec::new(),
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: vec![
                SyncSubscriptionSnapshot {
                    plan_id: "auto_codex".to_string(),
                    provider_id: "codex".to_string(),
                    plan_name: "ChatGPT Pro".to_string(),
                    window_id: "5h".to_string(),
                    window_label: "5h".to_string(),
                    used_percent: 7.0,
                    resets_at_ms: Some(t + 3 * HOUR_MS),
                    source: "official_log_snapshot".to_string(),
                    monthly_fee_micro_usd: 0,
                    account_key: None,
                    observed_at_ms: Some(t),
                    changed_at_ms: Some(t - 60_000),
                },
                SyncSubscriptionSnapshot {
                    plan_id: "auto_codex".to_string(),
                    provider_id: "codex".to_string(),
                    plan_name: "ChatGPT Pro".to_string(),
                    window_id: "7d".to_string(),
                    window_label: "7d".to_string(),
                    used_percent: 40.0,
                    resets_at_ms: Some(reset_x),
                    source: "official_log_snapshot".to_string(),
                    monthly_fee_micro_usd: 0,
                    account_key: None,
                    observed_at_ms: Some(t),
                    changed_at_ms: Some(t - 60_000),
                },
            ],
            payg_snapshots: vec![SyncPaygSnapshot {
                account_id: "auto_codex".to_string(),
                provider_id: "codex".to_string(),
                account_name: "Codex Credits".to_string(),
                enabled: true,
                currency: Some("CREDITS".to_string()),
                total_balance_micro: Some(766_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 0,
                month_cost_micro_usd: 0,
                fetched_at_ms: Some(t),
                updated_at_ms: t,
                account_key: None,
                device_scoped_spend: false,
                cycle_reset_ms: Some(reset_x),
            }],
        };
        viewer
            .apply_remote_sync_envelope_v1(&init_env, t)
            .expect("apply init");

        let sub_5h = SyncSubscriptionSnapshot {
            plan_id: "auto_codex".to_string(),
            provider_id: "codex".to_string(),
            plan_name: "ChatGPT Pro".to_string(),
            window_id: "5h".to_string(),
            window_label: "5h".to_string(),
            used_percent: 7.0,
            resets_at_ms: Some(t + 3 * HOUR_MS),
            source: "official_log_snapshot".to_string(),
            monthly_fee_micro_usd: 0,
            account_key: None,
            observed_at_ms: Some(t + 60_000),
            changed_at_ms: None,
        };
        let sub_7d = SyncSubscriptionSnapshot {
            plan_id: "auto_codex".to_string(),
            provider_id: "codex".to_string(),
            plan_name: "ChatGPT Pro".to_string(),
            window_id: "7d".to_string(),
            window_label: "7d".to_string(),
            used_percent: 41.0,
            resets_at_ms: None,
            source: "official_log_snapshot".to_string(),
            monthly_fee_micro_usd: 0,
            account_key: None,
            observed_at_ms: Some(t + 60_000),
            changed_at_ms: None,
        };
        let subs = if five_h_first {
            vec![sub_5h, sub_7d]
        } else {
            vec![sub_7d, sub_5h]
        };
        let switch_env = SyncEnvelopeV1 {
            schema_version: 1,
            device_id: "mac".to_string(),
            device_display_name: "MAC".to_string(),
            generated_at_ms: t + 60_000,
            since_watermark_ms: 0,
            hourly_deltas: Vec::new(),
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: subs,
            payg_snapshots: vec![SyncPaygSnapshot {
                account_id: "auto_codex".to_string(),
                provider_id: "codex".to_string(),
                account_name: "Codex Credits".to_string(),
                enabled: true,
                currency: Some("CREDITS".to_string()),
                total_balance_micro: Some(120_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 0,
                month_cost_micro_usd: 0,
                fetched_at_ms: Some(t + 60_000),
                updated_at_ms: t + 60_000,
                account_key: None,
                device_scoped_spend: false,
                cycle_reset_ms: Some(reset_y),
            }],
        };
        viewer
            .apply_remote_sync_envelope_v1(&switch_env, t + 60_000)
            .expect("apply switch");
        viewer
            .with_conn(|conn| {
                let rows: Vec<(String, Option<i64>, Option<i64>)> = conn
                    .prepare("SELECT window_id, changed_at_ms, invalidated_reset_ms FROM remote_subscription_snapshots WHERE device_id = 'mac' ORDER BY window_id ASC")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(
                    rows,
                    vec![
                        ("5h".to_string(), None, Some(reset_x)),
                        ("7d".to_string(), None, Some(reset_x)),
                    ],
                    "five_h_first={five_h_first} must clear changed_at_ms and record invalidated_reset_ms identically"
                );
                Ok(())
            })
            .expect("verify rows");
    }
}

#[test]
fn v19_to_v25_migration_preserves_raw_remote_contributions_for_incremental_updates() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("v19_to_v25.sqlite");
    let bucket = 1_797_778_800_000i64;
    let day_bucket = bucket.div_euclid(DAY_MS) * DAY_MS;

    {
        let storage = Storage::open_file(&db_path).expect("seed base db");
        storage
            .with_conn(|conn| {
                conn.execute_batch(
                    r#"
                    DELETE FROM schema_migrations WHERE version >= 20;
                    DROP TABLE IF EXISTS remote_raw_hourly_rollups;
                    "#,
                )?;
                conn.execute(
                    "INSERT OR REPLACE INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('remote-columbula', 'Columbula', 'remote', ?1)",
                    params![bucket],
                )?;
                // Seed pre-v20 DB with 10 canonical `gemini-4-neon` + 2 legacy `gemini-neon` requests.
                for (model_id, req, inp, out, cr, cost, saved) in [
                    ("gemini-4-neon", 10i64, 100_000i64, 10_000i64, 200_000i64, 480_000i64, 570_000i64),
                    ("gemini-neon", 2, 20_000, 2_000, 40_000, 50_000, 45_000),
                ] {
                    conn.execute(
                        r#"
                        INSERT INTO usage_hourly_rollups (
                            device_id, provider_id, model_id, bucket_start_ms,
                            request_count, observable_step_count, input_tokens, output_tokens,
                            cache_read_tokens, cache_write_tokens, reasoning_tokens,
                            estimated_cost_micro_usd, cache_saved_micro_usd,
                            total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                        ) VALUES ('remote-columbula', 'antigravity', ?1, ?2, ?3, 0, ?4, ?5, ?6, 0, 0, ?7, ?8, 0, 0, 0.0, 0.0, ?9)
                        "#,
                        params![model_id, bucket, req, inp, out, cr, cost, saved, bucket + 5_000],
                    )?;
                    conn.execute(
                        r#"
                        INSERT INTO usage_daily_rollups (
                            device_id, provider_id, model_id, bucket_start_ms,
                            request_count, observable_step_count, input_tokens, output_tokens,
                            cache_read_tokens, cache_write_tokens, reasoning_tokens,
                            estimated_cost_micro_usd, cache_saved_micro_usd,
                            total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                        ) VALUES ('remote-columbula', 'antigravity', ?1, ?2, ?3, 0, ?4, ?5, ?6, 0, 0, ?7, ?8, 0, 0, 0.0, 0.0, ?9)
                        "#,
                        params![model_id, day_bucket, req, inp, out, cr, cost, saved, bucket + 5_000],
                    )?;
                }
                Ok(())
            })
            .expect("rewind to v19 with both raw variants");
    }

    // Reopen to run v19 -> v20 -> ... -> v25. `v20` folds `usage_hourly_rollups`, so raw ledger
    // must be seeded BEFORE `v20` folds, otherwise `v24` would seed `12` and incremental `2 -> 3`
    // would double-count to `15` instead of `13`!
    let storage = Storage::open_file(&db_path).expect("migrate v19 -> v25");
    storage
        .apply_remote_sync_envelope_v1(
            &SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "remote-columbula".to_string(),
                device_display_name: "Columbula".to_string(),
                generated_at_ms: bucket + 20_000,
                since_watermark_ms: bucket + 5_000,
                hourly_deltas: vec![SyncHourlyDelta {
                    provider_id: provider_ids::ANTIGRAVITY.to_string(),
                    model_id: "gemini-neon".to_string(),
                    bucket_start_ms: bucket,
                    request_count: 3,
                    observable_step_count: 0,
                    input_tokens: 30_000,
                    output_tokens: 3_000,
                    cache_read_tokens: 60_000,
                    cache_write_tokens: 0,
                    reasoning_tokens: 0,
                    estimated_cost_micro_usd: 75_000,
                    cache_saved_micro_usd: 67_500,
                    total_duration_ms: 0,
                    tps_sample_count: 0,
                    tps_sum: 0.0,
                    max_output_tps: 0.0,
                    updated_at_ms: bucket + 15_000,
                }],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            },
            bucket + 20_000,
        )
        .expect("incremental gemini-neon 2 -> 3");

    storage
        .with_conn(|conn| {
            let h: (i64, i64, i64) = conn.query_row(
                r#"
                SELECT request_count, estimated_cost_micro_usd, cache_saved_micro_usd
                FROM usage_hourly_rollups
                WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1
                "#,
                params![bucket],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(h, (13, 624_000, 741_000));
            Ok(())
        })
        .expect("verify 13 requests after v19 -> v25 upgrade");
}

#[test]
fn incremental_legacy_gemini_neon_updates_and_tombstones_preserve_canonical_sibling() {
    let storage = Storage::open_in_memory().expect("open");
    let bucket = 1_797_778_800_000i64; // 2026-12-20T15:00:00Z
    let day_bucket = bucket.div_euclid(DAY_MS) * DAY_MS;

    // 1. Peer `columbula` initially synced 10 `gemini-4-neon` + 2 legacy `gemini-neon` requests.
    let initial_env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "remote-columbula".to_string(),
        device_display_name: "Columbula".to_string(),
        generated_at_ms: bucket + 10_000,
        since_watermark_ms: 0,
        hourly_deltas: vec![
            SyncHourlyDelta {
                provider_id: provider_ids::ANTIGRAVITY.to_string(),
                model_id: "gemini-4-neon".to_string(),
                bucket_start_ms: bucket,
                request_count: 10,
                observable_step_count: 0,
                input_tokens: 100_000,
                output_tokens: 10_000,
                cache_read_tokens: 200_000,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 480_000,
                cache_saved_micro_usd: 570_000,
                total_duration_ms: 0,
                tps_sample_count: 0,
                tps_sum: 0.0,
                max_output_tps: 0.0,
                updated_at_ms: bucket + 5_000,
            },
            SyncHourlyDelta {
                provider_id: provider_ids::ANTIGRAVITY.to_string(),
                model_id: "gemini-neon".to_string(),
                bucket_start_ms: bucket,
                request_count: 2,
                observable_step_count: 0,
                input_tokens: 20_000,
                output_tokens: 2_000,
                cache_read_tokens: 40_000,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                // Old sender priced `gemini-neon` at fallback $1.25/$10/$0.125 -> 50,000 micro-USD.
                estimated_cost_micro_usd: 50_000,
                cache_saved_micro_usd: 45_000,
                total_duration_ms: 0,
                tps_sample_count: 0,
                tps_sum: 0.0,
                max_output_tps: 0.0,
                updated_at_ms: bucket + 6_000,
            },
        ],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_envelope_v1(&initial_env, bucket + 10_000)
        .expect("apply initial");

    // 2. Un-upgraded peer now sends an incremental delta updating ONLY `gemini-neon` from 2 -> 3
    //    with legacy fallback pricing. Canonical `gemini-4-neon` must become 10 + 3 = 13 (not 3!)
    //    and reprice the 3-request delta at `gemini-4-neon` ($3/$15/$0.15 -> 144,000 cost, 171,000 saved).
    let inc_env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "remote-columbula".to_string(),
        device_display_name: "Columbula".to_string(),
        generated_at_ms: bucket + 20_000,
        since_watermark_ms: bucket + 6_000,
        hourly_deltas: vec![SyncHourlyDelta {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            model_id: "gemini-neon".to_string(),
            bucket_start_ms: bucket,
            request_count: 3,
            observable_step_count: 0,
            input_tokens: 30_000,
            output_tokens: 3_000,
            cache_read_tokens: 60_000,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            estimated_cost_micro_usd: 75_000,
            cache_saved_micro_usd: 67_500,
            total_duration_ms: 0,
            tps_sample_count: 0,
            tps_sum: 0.0,
            max_output_tps: 0.0,
            updated_at_ms: bucket + 15_000,
        }],
        deleted_hourly_buckets: Vec::new(),
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_envelope_v1(&inc_env, bucket + 20_000)
        .expect("apply incremental");
    // Equal-timestamp replay must stay idempotent and never revert repricing.
    storage
        .apply_remote_sync_envelope_v1(&inc_env, bucket + 25_000)
        .expect("replay incremental");

    storage
        .with_conn(|conn| {
            let h: (i64, i64, i64, i64) = conn.query_row(
                r#"
                SELECT request_count, input_tokens, estimated_cost_micro_usd, cache_saved_micro_usd
                FROM usage_hourly_rollups
                WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1
                "#,
                params![bucket],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!(h, (13, 130_000, 624_000, 741_000));

            let d: (i64, i64, i64) = conn.query_row(
                r#"
                SELECT request_count, estimated_cost_micro_usd, cache_saved_micro_usd
                FROM usage_daily_rollups
                WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1
                "#,
                params![day_bucket],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            assert_eq!(d, (13, 624_000, 741_000));
            Ok(())
        })
        .expect("verify 13 requests");

    // 3. Raw tombstone for `gemini-neon` removes only the 3-request contribution, leaving 10 `gemini-4-neon`.
    let tomb_env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "remote-columbula".to_string(),
        device_display_name: "Columbula".to_string(),
        generated_at_ms: bucket + 30_000,
        since_watermark_ms: bucket + 15_000,
        hourly_deltas: Vec::new(),
        deleted_hourly_buckets: vec![SyncDeletedHourlyBucket {
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            model_id: "gemini-neon".to_string(),
            bucket_start_ms: bucket,
            deleted_at_ms: bucket + 28_000,
        }],
        replace_all_rollups: false,
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_envelope_v1(&tomb_env, bucket + 30_000)
        .expect("apply raw tombstone");

    storage
        .with_conn(|conn| {
            let h: (i64, i64) = conn.query_row(
                r#"
                SELECT request_count, estimated_cost_micro_usd
                FROM usage_hourly_rollups
                WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1
                "#,
                params![bucket],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(h, (10, 480_000));
            Ok(())
        })
        .expect("verify sibling preserved after raw tombstone");

    // 4. Delayed replay of `inc_env` (`updated_at_ms = bucket + 15_000 <= deleted_at_ms = bucket + 28_000`)
    //    must NOT resurrect the deleted legacy `gemini-neon` contribution!
    storage
        .apply_remote_sync_envelope_v1(&inc_env, bucket + 32_000)
        .expect("delayed older replay after tombstone");
    storage
        .with_conn(|conn| {
            let h: (i64, i64) = conn.query_row(
                r#"
                SELECT request_count, estimated_cost_micro_usd
                FROM usage_hourly_rollups
                WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1
                "#,
                params![bucket],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(h, (10, 480_000), "older replay must not resurrect deleted legacy raw key");
            Ok(())
        })
        .expect("verify delayed replay rejected");

    // 5. Genuine newer resurrection (`updated_at_ms = bucket + 35_000 > deleted_at_ms`) DOES apply (10 + 4 = 14).
    let mut resur_env = inc_env.clone();
    resur_env.generated_at_ms = bucket + 36_000;
    resur_env.hourly_deltas[0].request_count = 4;
    resur_env.hourly_deltas[0].input_tokens = 40_000;
    resur_env.hourly_deltas[0].output_tokens = 4_000;
    resur_env.hourly_deltas[0].cache_read_tokens = 80_000;
    resur_env.hourly_deltas[0].updated_at_ms = bucket + 35_000;
    storage
        .apply_remote_sync_envelope_v1(&resur_env, bucket + 36_000)
        .expect("genuine newer resurrection");
    storage
        .with_conn(|conn| {
            let reqs: i64 = conn.query_row(
                "SELECT request_count FROM usage_hourly_rollups WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1",
                params![bucket],
                |r| r.get(0),
            )?;
            assert_eq!(reqs, 14, "newer resurrection after tombstone must apply");
            Ok(())
        })
        .expect("verify resurrection");

    // 6. Re-tombstone the resurrected row (`deleted_at_ms = bucket + 38_000`), verify a live tombstone
    //    exists in `remote_raw_hourly_tombstones`, then verify `reset_remote_sync_cache` clears it so
    //    historical `inc_env` (`updated_at_ms = bucket + 15_000 <= bucket + 38_000`) rebuilds 13!
    let mut tomb_env_2 = tomb_env.clone();
    tomb_env_2.generated_at_ms = bucket + 39_000;
    tomb_env_2.deleted_hourly_buckets[0].deleted_at_ms = bucket + 38_000;
    storage
        .apply_remote_sync_envelope_v1(&tomb_env_2, bucket + 39_000)
        .expect("re-tombstone resurrected row");
    storage
        .with_conn(|conn| {
            let tomb_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM remote_raw_hourly_tombstones",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(tomb_count, 1, "tombstone must exist before reset_remote_sync_cache");
            Ok(())
        })
        .expect("verify tombstone before reset");

    storage
        .reset_remote_sync_cache(bucket + 40_000)
        .expect("reset sync cache");
    storage
        .with_conn(|conn| {
            let tomb_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM remote_raw_hourly_tombstones",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(tomb_count, 0, "reset_remote_sync_cache must clear raw tombstones");
            Ok(())
        })
        .expect("verify tombstone cleared");
    storage
        .apply_remote_sync_envelope_v1(&initial_env, bucket + 41_000)
        .expect("replay initial after reset");
    storage
        .apply_remote_sync_envelope_v1(&inc_env, bucket + 42_000)
        .expect("replay inc after reset");
    storage
        .with_conn(|conn| {
            let reqs: i64 = conn.query_row(
                "SELECT request_count FROM usage_hourly_rollups WHERE device_id = 'remote-columbula' AND model_id = 'gemini-4-neon' AND bucket_start_ms = ?1",
                params![bucket],
                |r| r.get(0),
            )?;
            assert_eq!(reqs, 13, "cache reset must clear raw tombstones");
            Ok(())
        })
        .expect("verify rebuild after cache reset");
}

#[test]
fn fifteen_minute_trends_previous_period_falls_back_to_hourly_rollups_for_remote_device() {
    use crate::analytics::{AnalyticsFilter, StackDimension, TrendGranularity, TrendsQuery};

    let storage = Storage::open_in_memory().expect("db");
    let local_dev = storage.local_device().expect("local dev").device_id;
    let base_hour = 1_800_000_000_000i64.div_euclid(HOUR_MS) * HOUR_MS;
    let prev_bucket = base_hour - 2 * HOUR_MS;
    let curr_bucket = base_hour + HOUR_MS;

    // Seed one local raw event so `FifteenMinutes` stays active instead of downgrading globally.
    let local_ev = NormalizedUsageEvent {
        event_id: compute_event_id("claude_code", "local-s", "m1", curr_bucket + 60_000),
        device_id: local_dev,
        provider_id: "claude_code".to_string(),
        session_id: "local-s".to_string(),
        project_label: "local".to_string(),
        model_id: "claude-sonnet-4-5".to_string(),
        timestamp_ms: curr_bucket + 60_000,
        input_tokens: 100,
        output_tokens: 50,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: None,
        ttft_ms: None,
        output_tps: None,
        estimated_cost_micro_usd: 500,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[local_ev], None, &[])
        .expect("ingest local raw event");

    // Seed a remote device with hourly rollups only (zero rows in `usage_events`).
    let remote_env = SyncEnvelopeV1 {
        schema_version: 1,
        device_id: "remote-hourly-only".to_string(),
        device_display_name: "Remote Mac".to_string(),
        since_watermark_ms: 0,
        generated_at_ms: curr_bucket + 120_000,
        replace_all_rollups: false,
        hourly_deltas: vec![
            SyncHourlyDelta {
                provider_id: "codex".to_string(),
                model_id: "gpt-5.4".to_string(),
                bucket_start_ms: prev_bucket,
                request_count: 3,
                observable_step_count: 0,
                input_tokens: 4_000,
                output_tokens: 1_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 25_000,
                cache_saved_micro_usd: 0,
                total_duration_ms: 0,
                tps_sample_count: 0,
                tps_sum: 0.0,
                max_output_tps: 0.0,
                updated_at_ms: prev_bucket + 1_000,
            },
            SyncHourlyDelta {
                provider_id: "codex".to_string(),
                model_id: "gpt-5.4".to_string(),
                bucket_start_ms: curr_bucket,
                request_count: 5,
                observable_step_count: 0,
                input_tokens: 8_000,
                output_tokens: 2_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 50_000,
                cache_saved_micro_usd: 0,
                total_duration_ms: 0,
                tps_sample_count: 0,
                tps_sum: 0.0,
                max_output_tps: 0.0,
                updated_at_ms: curr_bucket + 1_000,
            },
        ],
        deleted_hourly_buckets: Vec::new(),
        subscription_snapshots: Vec::new(),
        payg_snapshots: Vec::new(),
    };
    storage
        .apply_remote_sync_envelope_v1(&remote_env, curr_bucket + 120_000)
        .expect("apply remote rollups");

    for dim in [StackDimension::Provider, StackDimension::Model] {
        let report = storage
            .query_trends(&TrendsQuery {
                filter: AnalyticsFilter {
                    start_ms: base_hour,
                    end_ms: base_hour + 3 * HOUR_MS,
                    provider_id: None,
                    device_id: Some("remote-hourly-only".to_string()),
                    tz_offset_minutes: 0,
                    all_time: false,
                },
                granularity: TrendGranularity::FifteenMinutes,
                dimension: dim,
            })
            .expect("query 15m trends for hourly-only remote device");
        assert_eq!(report.comparisons.len(), 1);
        let row = &report.comparisons[0];
        assert_eq!(row.current_tokens, 10_000);
        assert_eq!(row.previous_tokens, 5_000);
        assert_eq!(row.current_cost_micro_usd, 50_000);
        assert_eq!(row.previous_cost_micro_usd, 25_000);
    }
}

#[test]
fn forget_live_numbers_bumps_key_cache_generation_and_clears_cached_keys() {
    let storage = Storage::open_in_memory().expect("db");
    let gen0 = {
        let mut live = storage.live_numbers().expect("live lock");
        live.keys.insert("k1".to_string(), [0xAA; 32]);
        live.key_cache_gen
    };
    storage.forget_live_numbers().expect("forget live numbers");
    let live = storage.live_numbers().expect("live lock after forget");
    assert!(live.keys.is_empty());
    assert_eq!(live.key_cache_gen, gen0.wrapping_add(1));
}
