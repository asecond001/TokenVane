use chrono::Utc;
use rusqlite::{params, Connection};

use crate::domain::{
    canonical_model_id, provider_ids, sanitize_session_title, AppPreferences, CollectionMode,
    ModelPricingEntry, QuotaUnit, SubscriptionPlan, SubscriptionWindowRule,
};
use crate::error::CoreResult;
use crate::pricing::{compute_event_cost, default_pricing_catalog, resolve_pricing};
use crate::storage::repository::{
    load_pricing_catalog, rebuild_rollup_from_events, recompute_all_costs_and_rollups_tx, DAY_MS,
    HOUR_MS,
};

pub const CURRENT_SCHEMA_VERSION: i64 = 28;

const SCHEMA_V1_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS devices (
    device_id TEXT PRIMARY KEY,
    device_name TEXT NOT NULL,
    platform TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS provider_configs (
    provider_id TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL,
    collection_mode TEXT NOT NULL,
    custom_log_paths_json TEXT NOT NULL,
    has_credential INTEGER NOT NULL,
    last_sync_at_ms INTEGER,
    last_error TEXT,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS ingestion_cursors (
    source_path TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    file_identity TEXT NOT NULL,
    byte_offset INTEGER NOT NULL,
    last_line_hash TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS usage_events (
    event_id TEXT PRIMARY KEY,
    device_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    project_label TEXT NOT NULL,
    model_id TEXT NOT NULL,
    timestamp_ms INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_write_tokens INTEGER NOT NULL,
    reasoning_tokens INTEGER NOT NULL,
    observable_only INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER,
    ttft_ms INTEGER,
    output_tps REAL,
    estimated_cost_micro_usd INTEGER NOT NULL,
    cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (device_id) REFERENCES devices(device_id)
);

CREATE INDEX IF NOT EXISTS idx_usage_events_ts ON usage_events(timestamp_ms);
CREATE INDEX IF NOT EXISTS idx_usage_events_provider_ts ON usage_events(provider_id, timestamp_ms);
CREATE INDEX IF NOT EXISTS idx_usage_events_model_ts ON usage_events(model_id, timestamp_ms);
CREATE INDEX IF NOT EXISTS idx_usage_events_device_ts ON usage_events(device_id, timestamp_ms);

CREATE TABLE IF NOT EXISTS usage_hourly_rollups (
    device_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    bucket_start_ms INTEGER NOT NULL,
    request_count INTEGER NOT NULL,
    observable_step_count INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_write_tokens INTEGER NOT NULL,
    reasoning_tokens INTEGER NOT NULL,
    estimated_cost_micro_usd INTEGER NOT NULL,
    cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0,
    total_duration_ms INTEGER NOT NULL,
    tps_sample_count INTEGER NOT NULL,
    tps_sum REAL NOT NULL,
    max_output_tps REAL NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms)
);

CREATE INDEX IF NOT EXISTS idx_hourly_rollups_bucket ON usage_hourly_rollups(bucket_start_ms);
CREATE INDEX IF NOT EXISTS idx_hourly_rollups_updated ON usage_hourly_rollups(updated_at_ms);

CREATE TABLE IF NOT EXISTS usage_daily_rollups (
    device_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    model_id TEXT NOT NULL,
    bucket_start_ms INTEGER NOT NULL,
    request_count INTEGER NOT NULL,
    observable_step_count INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_write_tokens INTEGER NOT NULL,
    reasoning_tokens INTEGER NOT NULL,
    estimated_cost_micro_usd INTEGER NOT NULL,
    cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0,
    total_duration_ms INTEGER NOT NULL,
    tps_sample_count INTEGER NOT NULL,
    tps_sum REAL NOT NULL,
    max_output_tps REAL NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms)
);

CREATE INDEX IF NOT EXISTS idx_daily_rollups_bucket ON usage_daily_rollups(bucket_start_ms);

CREATE TABLE IF NOT EXISTS model_pricing (
    model_pattern TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    input_per_m_micro_usd INTEGER NOT NULL,
    output_per_m_micro_usd INTEGER NOT NULL,
    cache_read_per_m_micro_usd INTEGER NOT NULL,
    cache_write_per_m_micro_usd INTEGER NOT NULL,
    reasoning_per_m_micro_usd INTEGER NOT NULL,
    is_user_override INTEGER NOT NULL,
    effective_from TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS subscription_plans (
    plan_id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    plan_name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    monthly_fee_micro_usd INTEGER NOT NULL,
    windows_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS observed_rate_limits (
    provider_id TEXT NOT NULL,
    window_name TEXT NOT NULL,
    used_percent REAL NOT NULL,
    window_minutes INTEGER,
    resets_at_ms INTEGER,
    observed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (provider_id, window_name)
);

CREATE TABLE IF NOT EXISTS app_preferences (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    currency TEXT NOT NULL,
    usd_to_cny_rate TEXT NOT NULL,
    theme TEXT NOT NULL,
    minimize_to_tray INTEGER NOT NULL,
    launch_at_startup INTEGER NOT NULL,
    otlp_enabled INTEGER NOT NULL,
    otlp_port INTEGER NOT NULL,
    device_display_name TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
"#;

/// Run database schema migrations and seed required baseline defaults idempotently.
pub fn run_migrations(conn: &mut Connection) -> CoreResult<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL);",
    )?;

    let current_version: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;

    let now_ms = Utc::now().timestamp_millis();

    if current_version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(SCHEMA_V1_SQL)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
            params![1i64, now_ms],
        )?;
        tx.commit()?;
    }

    if current_version < 2 {
        migrate_v1_to_v2(conn, now_ms)?;
    }

    if current_version < 3 {
        migrate_v2_to_v3(conn, now_ms)?;
    }

    if current_version < 4 {
        migrate_v3_to_v4(conn, now_ms)?;
    }

    if current_version < 5 {
        migrate_v4_to_v5(conn, now_ms)?;
    }

    if current_version < 6 {
        migrate_v5_to_v6(conn, now_ms)?;
    }

    if current_version < 7 {
        migrate_v6_to_v7(conn, now_ms)?;
    }

    if current_version < 8 {
        migrate_v7_to_v8(conn, now_ms)?;
    }

    if current_version < 9 {
        migrate_v8_to_v9(conn, now_ms)?;
    }

    if current_version < 10 {
        migrate_v9_to_v10(conn, now_ms)?;
    }

    if current_version < 11 {
        migrate_v10_to_v11(conn, now_ms)?;
    }

    if current_version < 12 {
        migrate_v11_to_v12(conn, now_ms)?;
    }

    if current_version < 13 {
        migrate_v12_to_v13(conn, now_ms)?;
    }

    if current_version < 14 {
        migrate_v13_to_v14(conn, now_ms)?;
    }

    if current_version < 15 {
        migrate_v14_to_v15(conn, now_ms)?;
    }

    if current_version < 16 {
        migrate_v15_to_v16(conn, now_ms)?;
    }

    if current_version < 17 {
        migrate_v16_to_v17(conn, now_ms)?;
    }

    if current_version < 18 {
        migrate_v17_to_v18(conn, now_ms)?;
    }

    if current_version < 19 {
        migrate_v18_to_v19(conn, now_ms)?;
    }

    if current_version < 20 {
        migrate_v19_to_v20(conn, now_ms)?;
    }

    if current_version < 21 {
        migrate_v20_to_v21(conn, now_ms)?;
    }
    if current_version < 22 {
        migrate_v21_to_v22(conn, now_ms)?;
    }
    if current_version < 23 {
        migrate_v22_to_v23(conn, now_ms)?;
    }
    if current_version < 24 {
        migrate_v23_to_v24(conn, now_ms)?;
    }
    if current_version < 25 {
        migrate_v24_to_v25(conn, now_ms)?;
    }
    if current_version < 26 {
        migrate_v25_to_v26(conn, now_ms)?;
    }
    if current_version < 27 {
        migrate_v26_to_v27(conn, now_ms)?;
    }
    if current_version < 28 {
        migrate_v27_to_v28(conn, now_ms)?;
    }

    if current_version < CURRENT_SCHEMA_VERSION || !defaults_already_seeded(conn)? {
        seed_defaults(conn, now_ms)?;
    }
    Ok(())
}

fn legacy_default_windows(limit_5h: i64, limit_7d: i64) -> Vec<SubscriptionWindowRule> {
    vec![
        SubscriptionWindowRule {
            window_id: "5h".to_string(),
            label: "5h 滚动窗口".to_string(),
            duration_hours: 5,
            rolling: true,
            unit: QuotaUnit::MicroUsd,
            limit_value: limit_5h,
            warning_percent: 80,
            critical_percent: 95,
        },
        SubscriptionWindowRule {
            window_id: "7d".to_string(),
            label: "7d 周额度".to_string(),
            duration_hours: 168,
            rolling: true,
            unit: QuotaUnit::MicroUsd,
            limit_value: limit_7d,
            warning_percent: 80,
            critical_percent: 95,
        },
    ]
}

fn legacy_v1_default_subscription_plans() -> Vec<SubscriptionPlan> {
    vec![
        SubscriptionPlan {
            plan_id: "claude_pro".to_string(),
            provider_id: provider_ids::CLAUDE_CODE.to_string(),
            plan_name: "Claude Pro ($20/mo)".to_string(),
            enabled: true,
            monthly_fee_micro_usd: 20_000_000,
            windows: legacy_default_windows(15_000_000, 75_000_000),
            is_user_configured: false,
            auto_source: None,
            updated_at_ms: 0,
        },
        SubscriptionPlan {
            plan_id: "claude_max_5x".to_string(),
            provider_id: provider_ids::CLAUDE_CODE.to_string(),
            plan_name: "Claude Max 5x ($100/mo)".to_string(),
            enabled: false,
            monthly_fee_micro_usd: 100_000_000,
            windows: legacy_default_windows(75_000_000, 375_000_000),
            is_user_configured: false,
            auto_source: None,
            updated_at_ms: 0,
        },
        SubscriptionPlan {
            plan_id: "claude_max_20x".to_string(),
            provider_id: provider_ids::CLAUDE_CODE.to_string(),
            plan_name: "Claude Max 20x ($200/mo)".to_string(),
            enabled: false,
            monthly_fee_micro_usd: 200_000_000,
            windows: legacy_default_windows(200_000_000, 1_200_000_000),
            is_user_configured: false,
            auto_source: None,
            updated_at_ms: 0,
        },
        SubscriptionPlan {
            plan_id: "codex_plus".to_string(),
            provider_id: provider_ids::CODEX.to_string(),
            plan_name: "ChatGPT Plus / Codex ($20/mo)".to_string(),
            enabled: true,
            monthly_fee_micro_usd: 20_000_000,
            windows: legacy_default_windows(18_000_000, 90_000_000),
            is_user_configured: false,
            auto_source: None,
            updated_at_ms: 0,
        },
        SubscriptionPlan {
            plan_id: "codex_pro".to_string(),
            provider_id: provider_ids::CODEX.to_string(),
            plan_name: "ChatGPT Pro / Codex ($200/mo)".to_string(),
            enabled: false,
            monthly_fee_micro_usd: 200_000_000,
            windows: legacy_default_windows(150_000_000, 900_000_000),
            is_user_configured: false,
            auto_source: None,
            updated_at_ms: 0,
        },
        SubscriptionPlan {
            plan_id: "antigravity_ai_pro".to_string(),
            provider_id: provider_ids::ANTIGRAVITY.to_string(),
            plan_name: "Google AI Pro / Antigravity ($19.99/mo)".to_string(),
            enabled: true,
            monthly_fee_micro_usd: 19_990_000,
            windows: legacy_default_windows(20_000_000, 100_000_000),
            is_user_configured: false,
            auto_source: None,
            updated_at_ms: 0,
        },
    ]
}

fn migrate_v1_to_v2(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    // 1. Upgrade subscription_plans: remove untouched v0.1.0 auto-seeded presets and mark any
    //    customized or user-created rows as `is_user_configured = 1`.
    tx.execute_batch(
        "ALTER TABLE subscription_plans ADD COLUMN is_user_configured INTEGER NOT NULL DEFAULT 0;",
    )?;

    let min_device_created_ms: i64 = tx.query_row(
        "SELECT COALESCE(MIN(created_at_ms), 0) FROM devices",
        [],
        |row| row.get(0),
    )?;

    let legacy_defaults = legacy_v1_default_subscription_plans();
    let mut untouched_plan_ids: Vec<String> = Vec::new();
    {
        let mut stmt = tx.prepare(
            r#"
            SELECT plan_id, provider_id, plan_name, enabled, monthly_fee_micro_usd, windows_json, updated_at_ms
            FROM subscription_plans
            "#,
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)? != 0,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;

        for row in rows {
            let (plan_id, provider_id, plan_name, enabled, fee, windows_json, updated_at_ms) =
                row?;
            let within_seed_window = (updated_at_ms - min_device_created_ms).abs() <= 5_000;
            if !within_seed_window {
                continue;
            }
            let Ok(parsed_windows) = serde_json::from_str::<Vec<SubscriptionWindowRule>>(&windows_json)
            else {
                continue;
            };
            let matches_untouched_default = legacy_defaults.iter().any(|def| {
                def.plan_id == plan_id
                    && def.provider_id == provider_id
                    && def.plan_name == plan_name
                    && def.enabled == enabled
                    && def.monthly_fee_micro_usd == fee
                    && def.windows == parsed_windows
            });
            if matches_untouched_default {
                untouched_plan_ids.push(plan_id);
            }
        }
    }

    for plan_id in &untouched_plan_ids {
        tx.execute(
            "DELETE FROM subscription_plans WHERE plan_id = ?1",
            params![plan_id],
        )?;
    }
    tx.execute("UPDATE subscription_plans SET is_user_configured = 1", [])?;

    // 2. Extend app_preferences with custom background configuration columns.
    tx.execute_batch(
        r#"
        ALTER TABLE app_preferences ADD COLUMN bg_mode TEXT NOT NULL DEFAULT 'none';
        ALTER TABLE app_preferences ADD COLUMN bg_image_path TEXT;
        ALTER TABLE app_preferences ADD COLUMN bg_preset_id TEXT NOT NULL DEFAULT 'aurora_slate';
        ALTER TABLE app_preferences ADD COLUMN bg_opacity REAL NOT NULL DEFAULT 0.18;
        ALTER TABLE app_preferences ADD COLUMN bg_blur_px INTEGER NOT NULL DEFAULT 16;
        "#,
    )?;

    // 3. Clean historical distorted TPS outliers and atomically rebuild hourly/daily rollups.
    tx.execute(
        r#"
        UPDATE usage_events
        SET output_tps = NULL
        WHERE output_tps IS NOT NULL
          AND (
            (duration_ms IS NOT NULL AND duration_ms < 300)
            OR (output_tokens + reasoning_tokens) < 8
            OR output_tps > 800.0
            OR output_tps <= 0.0
          )
        "#,
        [],
    )?;

    tx.execute("DELETE FROM usage_hourly_rollups", [])?;
    tx.execute("DELETE FROM usage_daily_rollups", [])?;
    rebuild_rollup_from_events(&tx, "usage_hourly_rollups", HOUR_MS, now_ms)?;
    rebuild_rollup_from_events(&tx, "usage_daily_rollups", DAY_MS, now_ms)?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![2i64, now_ms],
    )?;

    tx.commit()?;
    Ok(())
}

fn migrate_v2_to_v3(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        r#"
        ALTER TABLE app_preferences ADD COLUMN auto_sync_pricing INTEGER NOT NULL DEFAULT 1;
        ALTER TABLE app_preferences ADD COLUMN exchange_rate_auto INTEGER NOT NULL DEFAULT 1;
        ALTER TABLE app_preferences ADD COLUMN last_rate_sync_at_ms INTEGER;
        ALTER TABLE app_preferences ADD COLUMN last_pricing_sync_at_ms INTEGER;
        ALTER TABLE app_preferences ADD COLUMN pricing_catalog_hash TEXT;
        "#,
    )?;
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![3i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// `vanished_at_ms`: when another device was seen using the account without this window.
fn migrate_v27_to_v28(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    add_column_if_missing(&tx, "observed_rate_limits", "vanished_at_ms", "INTEGER")?;
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        rusqlite::params![28_i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    column_def: &str,
) -> CoreResult<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let existing: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    if !existing.iter().any(|c| c.eq_ignore_ascii_case(column)) {
        conn.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {column_def};"
        ))?;
    }
    Ok(())
}

fn migrate_v3_to_v4(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS sync_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            enabled INTEGER NOT NULL DEFAULT 0,
            worker_url TEXT,
            e2ee_enabled INTEGER NOT NULL DEFAULT 0,
            e2ee_kdf_salt_hex TEXT,
            last_push_watermark_ms INTEGER NOT NULL DEFAULT 0,
            last_pull_watermark_ms INTEGER NOT NULL DEFAULT 0,
            last_sync_at_ms INTEGER,
            last_sync_error TEXT,
            updated_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS remote_subscription_snapshots (
            device_id TEXT NOT NULL,
            device_display_name TEXT NOT NULL,
            plan_id TEXT NOT NULL,
            window_id TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            plan_name TEXT NOT NULL,
            window_label TEXT NOT NULL,
            used_percent REAL NOT NULL,
            resets_at_ms INTEGER,
            source TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (device_id, plan_id, window_id)
        );

        CREATE TABLE IF NOT EXISTS provider_balances (
            provider_id TEXT PRIMARY KEY,
            currency TEXT NOT NULL,
            total_balance_micro INTEGER,
            granted_balance_micro INTEGER,
            topped_up_balance_micro INTEGER,
            daily_quota_used_micro INTEGER,
            daily_quota_limit_micro INTEGER,
            fetched_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS custom_provider_rules (
            rule_id TEXT PRIMARY KEY,
            display_name TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 1,
            protocol_kind TEXT NOT NULL,
            log_roots_json TEXT NOT NULL,
            mapping_spec_json TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );

        UPDATE model_pricing
        SET provider_id = 'deepseek_harness'
        WHERE provider_id = 'deepseek' AND is_user_override = 0;

        DELETE FROM model_pricing
        WHERE model_pattern = '_default_deepseek' AND is_user_override = 0;
        "#,
    )?;

    add_column_if_missing(
        &tx,
        "app_preferences",
        "auto_check_updates",
        "INTEGER NOT NULL DEFAULT 1",
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![4i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v4_to_v5(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    add_column_if_missing(&tx, "subscription_plans", "auto_source", "TEXT")?;
    add_column_if_missing(
        &tx,
        "subscription_plans",
        "user_customized",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(
        &tx,
        "subscription_plans",
        "user_dismissed",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(&tx, "observed_rate_limits", "source", "TEXT")?;
    add_column_if_missing(&tx, "observed_rate_limits", "plan_hint", "TEXT")?;
    // Introduced in v22, but the backfill below already reads it.
    add_column_if_missing(&tx, "observed_rate_limits", "account_key", "TEXT")?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![5i64, now_ms],
    )?;
    tx.commit()?;

    // Backfill auto-discovered subscriptions for any existing official observed rate-limit snapshots.
    let existing_observed = crate::storage::repository::load_observed_rate_limits(conn)?;
    let mut providers: Vec<String> = existing_observed
        .iter()
        .map(|o| o.provider_id.clone())
        .collect();
    providers.sort();
    providers.dedup();
    for pid in providers {
        crate::storage::repository::sync_auto_subscription_for_provider_conn(conn, &pid, now_ms)?;
    }
    Ok(())
}

fn migrate_v5_to_v6(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    add_column_if_missing(
        &tx,
        "app_preferences",
        "floating_window_enabled",
        "INTEGER NOT NULL DEFAULT 0",
    )?;

    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS session_titles (
            session_key TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            title TEXT NOT NULL,
            source TEXT NOT NULL DEFAULT 'derived',
            updated_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_session_titles_updated
            ON session_titles (updated_at_ms DESC);
        "#,
    )?;

    // Clean historical TPS outliers (<12 tokens, <500ms, missing duration, or >450 tok/s)
    // and rebuild local-device hourly/daily rollups without disturbing synced remote devices.
    tx.execute(
        r#"
        UPDATE usage_events
        SET output_tps = NULL
        WHERE output_tps IS NOT NULL
          AND (
            (output_tokens + reasoning_tokens) < ?1
            OR duration_ms IS NULL
            OR duration_ms < ?2
            OR output_tps <= 0.0
            OR output_tps > ?3
          )
        "#,
        params![
            crate::domain::MIN_VALID_TPS_OUTPUT_TOKENS,
            crate::domain::MIN_VALID_TPS_DURATION_MS,
            crate::domain::MAX_VALID_OUTPUT_TPS,
        ],
    )?;

    crate::storage::repository::rebuild_local_rollups_conn(&tx, now_ms)?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![6i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v6_to_v7(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    // Clean historical Antigravity TPS entries where 1s-quantized USER_INPUT -> PLANNER_RESPONSE
    // start deltas (<= 2000ms for >= 80 tokens) distorted speed before GENERIC step-end tracking.
    tx.execute(
        r#"
        UPDATE usage_events
        SET output_tps = NULL,
            duration_ms = NULL
        WHERE provider_id = 'antigravity'
           AND output_tps IS NOT NULL
           AND duration_ms IS NOT NULL
           AND duration_ms <= 2000
           AND (output_tokens + reasoning_tokens) >= 80
        "#,
        [],
    )?;

    // Purge stale/injected AGENTS.md session titles and reset codex/kimi_code cursors so their
    // session titles are cleanly backfilled (with strict event_id deduplication) on next scan.
    tx.execute_batch(
        r#"
        DELETE FROM session_titles
        WHERE provider_id IN ('codex', 'kimi_code')
           OR title LIKE '%工作偏好%'
           OR title LIKE '%AGENTS.md%'
           OR title LIKE '%<INSTRUCTIONS%';
        DELETE FROM ingestion_cursors
        WHERE provider_id IN ('codex', 'kimi_code');
        "#,
    )?;

    crate::storage::repository::rebuild_local_rollups_conn(&tx, now_ms)?;
    // Introduced in v22, but the backfill below already reads it.
    add_column_if_missing(&tx, "observed_rate_limits", "account_key", "TEXT")?;
    crate::storage::repository::sync_auto_subscription_for_provider_conn(
        &tx,
        provider_ids::ANTIGRAVITY,
        now_ms,
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![7i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v7_to_v8(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    // 1. Upgrade untouched Google AI Ultra ($249.99) auto plans to Google AI Ultra 20x ($199.99)
    tx.execute(
        r#"
        UPDATE subscription_plans
        SET plan_name = 'Google AI Ultra 20x',
            monthly_fee_micro_usd = 199990000,
            updated_at_ms = ?1
        WHERE provider_id = 'antigravity'
          AND plan_name = 'Google AI Ultra'
          AND monthly_fee_micro_usd = 249990000
          AND user_customized = 0
        "#,
        params![now_ms],
    )?;

    // 2. Ensure all existing Kimi Code subscription plans include the 30d monthly limit window
    let kimi_rows: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT plan_id, plan_name, windows_json FROM subscription_plans WHERE provider_id = 'kimi_code'",
        )?;
        let mapped = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };

    for (plan_id, plan_name, windows_json) in kimi_rows {
        let Ok(mut windows) = serde_json::from_str::<Vec<SubscriptionWindowRule>>(&windows_json)
        else {
            continue;
        };
        if !windows.iter().any(|w| w.window_id == "30d") {
            let lower_name = plan_name.to_ascii_lowercase();
            let monthly_limit = if lower_name.contains("vivace") || lower_name.contains("ultra") {
                2_800_000_000
            } else if lower_name.contains("allegro") || lower_name.contains("max") {
                1_200_000_000
            } else if lower_name.contains("allegretto") || lower_name.contains("pro") {
                400_000_000
            } else {
                120_000_000
            };
            windows.push(SubscriptionWindowRule {
                window_id: "30d".to_string(),
                label: "30d 月度限额".to_string(),
                duration_hours: 720,
                rolling: false,
                unit: QuotaUnit::MicroUsd,
                limit_value: monthly_limit,
                warning_percent: 80,
                critical_percent: 95,
            });
            windows.sort_by_key(|w| w.duration_hours);
            let next_json = serde_json::to_string(&windows)?;
            tx.execute(
                "UPDATE subscription_plans SET windows_json = ?2, updated_at_ms = ?3 WHERE plan_id = ?1",
                params![plan_id, next_json, now_ms],
            )?;
        }
    }

    // Introduced in v22, but the backfill below already reads it.
    add_column_if_missing(&tx, "observed_rate_limits", "account_key", "TEXT")?;
    for pid in [provider_ids::ANTIGRAVITY, provider_ids::KIMI_CODE] {
        crate::storage::repository::sync_auto_subscription_for_provider_conn(&tx, pid, now_ms)?;
    }

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![8i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v8_to_v9(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS payg_accounts (
            account_id TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            account_name TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 1,
            manual_balance_micro_usd INTEGER,
            balance_anchor_ms INTEGER,
            monthly_budget_micro_usd INTEGER,
            is_auto INTEGER NOT NULL DEFAULT 0,
            user_dismissed INTEGER NOT NULL DEFAULT 0,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_payg_accounts_provider
            ON payg_accounts (provider_id, user_dismissed);

        DELETE FROM observed_rate_limits
        WHERE provider_id = 'antigravity'
          AND window_name = 'tier_hint'
          AND LOWER(COALESCE(plan_hint, '')) = 'pro';

        DELETE FROM subscription_plans
        WHERE plan_id = 'auto_antigravity'
          AND user_customized = 0
          AND user_dismissed = 0
          AND plan_name = 'Google AI Pro';

        DELETE FROM session_titles
        WHERE (provider_id = 'antigravity' AND source != 'explicit')
           OR (provider_id = 'codex' AND (
               source != 'explicit'
               OR LOWER(title) LIKE 'the following is the codex agent history%'
               OR LOWER(title) LIKE 'the following is a summary of%'
               OR LOWER(title) LIKE 'another language model started%'
               OR LOWER(title) LIKE '[plan review%'
           ));

        DELETE FROM ingestion_cursors
        WHERE provider_id IN ('codex', 'antigravity');
        "#,
    )?;

    tx.execute(
        r#"
        UPDATE subscription_plans
        SET plan_name = 'Google AI Ultra',
            updated_at_ms = ?1
        WHERE plan_id = 'auto_antigravity'
          AND user_customized = 0
          AND plan_name = 'Google AI Ultra 20x'
        "#,
        params![now_ms],
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![9i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v9_to_v10(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS subscription_catalog (
            template_id TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            plan_name TEXT NOT NULL,
            monthly_fee_micro_usd INTEGER NOT NULL,
            windows_json TEXT NOT NULL,
            description TEXT NOT NULL,
            sort_order INTEGER NOT NULL DEFAULT 0,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_subscription_catalog_order
            ON subscription_catalog (sort_order ASC, template_id ASC);
        "#,
    )?;

    add_column_if_missing(
        &tx,
        "app_preferences",
        "last_subscription_sync_at_ms",
        "INTEGER",
    )?;
    add_column_if_missing(
        &tx,
        "app_preferences",
        "subscription_catalog_hash",
        "TEXT",
    )?;

    // Remove bogus `gpt-5-codex` rows fabricated by previous hardcoded fallback and reset Codex
    // ingestion cursors so startup scan cleanly re-ingests real turn_context models.
    tx.execute_batch(
        r#"
        DELETE FROM usage_events
        WHERE provider_id = 'codex' AND model_id = 'gpt-5-codex';

        DELETE FROM ingestion_cursors
        WHERE provider_id = 'codex';
        "#,
    )?;

    crate::storage::repository::rebuild_local_rollups_conn(&tx, now_ms)?;

    // Mark historical Codex Guardian / auto-review titles as background sessions so they do not
    // appear under Active Sessions.
    tx.execute(
        r#"
        UPDATE session_titles
        SET source = 'background',
            updated_at_ms = ?1
        WHERE provider_id = 'codex'
          AND LOWER(TRIM(title)) IN ('guardian review', 'codex-auto-review', 'auto-review', 'auto review')
        "#,
        params![now_ms],
    )?;

    // Abolish unverified local estimated windows on auto-discovered Antigravity plans.
    tx.execute(
        r#"
        UPDATE subscription_plans
        SET windows_json = '[]',
            updated_at_ms = ?1
        WHERE plan_id = 'auto_antigravity'
          AND user_customized = 0
        "#,
        params![now_ms],
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![10i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v10_to_v11(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    // Manual subscription entries and windowless local-estimation placeholders are removed once
    // unified account-only quota/balance views supersede manual plan configuration.
    tx.execute_batch(
        r#"
        DELETE FROM subscription_plans
        WHERE (auto_source IS NULL AND plan_id NOT LIKE 'auto_%')
           OR (auto_source = 'local_log' AND TRIM(windows_json) = '[]');
        "#,
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![11i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v11_to_v12(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    // Clean historical Antigravity events poisoned by `GENERIC`/`<CONTEXT_SUMMARY>`
    // `<USER_SETTINGS_CHANGE>` fixture strings (`Gemini 3.1 Pro`), remove the obsolete built-in
    // pricing row, and reset Antigravity cursors so the hardened parser re-attributes real models.
    tx.execute_batch(
        r#"
        UPDATE usage_events
        SET model_id = 'antigravity-default'
        WHERE provider_id = 'antigravity'
          AND (LOWER(model_id) LIKE '%gemini 3.1%' OR LOWER(model_id) LIKE '%gemini-3.1%');

        DELETE FROM model_pricing
        WHERE provider_id = 'antigravity'
          AND is_user_override = 0
          AND LOWER(model_pattern) LIKE '%gemini-3.1%';

        DELETE FROM ingestion_cursors
        WHERE provider_id = 'antigravity';
        "#,
    )?;

    crate::storage::repository::rebuild_local_rollups_conn(&tx, now_ms)?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![12i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v12_to_v13(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    // Codex `output_tps` used to divide by prompt → `token_count` (end-to-end, incl. queueing,
    // prefill, TTFT and tool execution) and only sampled the first step of each turn. The collector
    // now measures the decode window (first streamed item → `token_usage_record`) for every step.
    // Clear the old local timing fields and reset Codex cursors so the rescan re-fills them; Codex
    // event ids are derived from cumulative token totals, so the rescan updates rows in place.
    tx.execute_batch(
        r#"
        UPDATE usage_events
        SET duration_ms = NULL, ttft_ms = NULL, output_tps = NULL
        WHERE provider_id = 'codex'
          AND device_id = (SELECT device_id FROM devices ORDER BY created_at_ms ASC LIMIT 1);

        DELETE FROM ingestion_cursors
        WHERE provider_id = 'codex';
        "#,
    )?;

    crate::storage::repository::rebuild_local_rollups_conn(&tx, now_ms)?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![13i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v13_to_v14(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    add_column_if_missing(
        &tx,
        "remote_subscription_snapshots",
        "monthly_fee_micro_usd",
        "INTEGER NOT NULL DEFAULT 0",
    )?;

    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS remote_payg_snapshots (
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
        CREATE INDEX IF NOT EXISTS idx_remote_payg_provider
            ON remote_payg_snapshots (provider_id, updated_at_ms DESC);
        "#,
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![14i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn migrate_v14_to_v15(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    add_column_if_missing(
        &tx,
        "app_preferences",
        "background_cli_quota_poll",
        "INTEGER NOT NULL DEFAULT 1",
    )?;
    add_column_if_missing(&tx, "provider_configs", "cli_auth_paused_reason", "TEXT")?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![15i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

fn reprice_rollup_rows_for_model(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    provider_id: &str,
    old_model_id: &str,
    canonical_model: &str,
    catalog: &[ModelPricingEntry],
) -> CoreResult<()> {
    let Some(rule) = resolve_pricing(catalog, provider_id, canonical_model) else {
        return Ok(());
    };

    type RollupTokenRow = (String, i64, i64, i64, i64, i64, i64, i64, i64);
    let rows: Vec<RollupTokenRow> = {
        let sql = format!(
            r#"
            SELECT device_id, bucket_start_ms, request_count, observable_step_count,
                   input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens
            FROM {table}
            WHERE provider_id = ?1 AND model_id = ?2
            "#
        );
        let mut stmt = tx.prepare(&sql)?;
        let mapped = stmt.query_map(params![provider_id, old_model_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })?;
        mapped.collect::<rusqlite::Result<_>>()?
    };

    if rows.is_empty() {
        return Ok(());
    }

    let update_sql = format!(
        r#"
        UPDATE {table}
        SET estimated_cost_micro_usd = ?1,
            cache_saved_micro_usd = ?2
        WHERE device_id = ?3 AND provider_id = ?4 AND model_id = ?5 AND bucket_start_ms = ?6
        "#
    );
    let mut upd = tx.prepare(&update_sql)?;
    for (
        device_id,
        bucket_start_ms,
        request_count,
        observable_step_count,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens,
    ) in rows
    {
        let total_tokens = input_tokens
            + output_tokens
            + cache_read_tokens
            + cache_write_tokens
            + reasoning_tokens;
        let (cost, saved) = if total_tokens == 0 && observable_step_count >= request_count {
            (0, 0)
        } else {
            let computed = compute_event_cost(
                rule,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                reasoning_tokens,
            )?;
            (
                computed.estimated_cost_micro_usd,
                computed.cache_saved_micro_usd,
            )
        };
        upd.execute(params![
            cost,
            saved,
            device_id,
            provider_id,
            old_model_id,
            bucket_start_ms,
        ])?;
    }
    Ok(())
}

pub(crate) fn effective_migration_pricing_catalog(
    conn: &Connection,
) -> CoreResult<Vec<ModelPricingEntry>> {
    let mut catalog = load_pricing_catalog(conn)?;
    if catalog.is_empty() {
        return Ok(default_pricing_catalog());
    }
    for builtin in default_pricing_catalog() {
        match catalog
            .iter_mut()
            .find(|e| e.model_pattern.eq_ignore_ascii_case(&builtin.model_pattern))
        {
            Some(existing) => {
                if !existing.is_user_override && existing.effective_from <= builtin.effective_from {
                    *existing = builtin;
                }
            }
            None => catalog.push(builtin),
        }
    }
    Ok(catalog)
}

/// Ensures `remote_raw_hourly_rollups` exists and, when `allow_seed_from_hourly` is true (pre-fold
/// schemas `<= v24`), seeds raw pre-fold remote rollup rows before any migration step folds
/// colliding spellings in `usage_hourly_rollups`. Groups already recorded in
/// `remote_raw_hourly_rollups` by an earlier migration step in the same upgrade chain keep their
/// granular raw breakdown instead of being overwritten by already-folded totals.
fn ensure_and_seed_remote_raw_hourly_rollups(
    tx: &rusqlite::Transaction<'_>,
    catalog: &[ModelPricingEntry],
    allow_seed_from_hourly: bool,
) -> CoreResult<()> {
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS remote_raw_hourly_rollups (
            device_id TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            raw_model_id TEXT NOT NULL,
            canonical_model_id TEXT NOT NULL,
            bucket_start_ms INTEGER NOT NULL,
            request_count INTEGER NOT NULL,
            observable_step_count INTEGER NOT NULL DEFAULT 0,
            input_tokens INTEGER NOT NULL,
            output_tokens INTEGER NOT NULL,
            cache_read_tokens INTEGER NOT NULL,
            cache_write_tokens INTEGER NOT NULL,
            reasoning_tokens INTEGER NOT NULL,
            estimated_cost_micro_usd INTEGER NOT NULL,
            cache_saved_micro_usd INTEGER NOT NULL DEFAULT 0,
            total_duration_ms INTEGER NOT NULL,
            tps_sample_count INTEGER NOT NULL,
            tps_sum REAL NOT NULL,
            max_output_tps REAL NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (device_id, provider_id, raw_model_id, bucket_start_ms)
        );
        CREATE INDEX IF NOT EXISTS idx_remote_raw_hourly_canonical
            ON remote_raw_hourly_rollups (device_id, provider_id, canonical_model_id, bucket_start_ms);
        CREATE TABLE IF NOT EXISTS remote_raw_hourly_tombstones (
            device_id TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            raw_model_id TEXT NOT NULL,
            bucket_start_ms INTEGER NOT NULL,
            deleted_at_ms INTEGER NOT NULL,
            PRIMARY KEY (device_id, provider_id, raw_model_id, bucket_start_ms)
        );
        CREATE TABLE IF NOT EXISTS remote_devices_pending_rehydration (
            device_id TEXT PRIMARY KEY,
            deferred_pull INTEGER NOT NULL DEFAULT 0
        );
        "#,
    )?;
    if !allow_seed_from_hourly {
        return Ok(());
    }

    // Snapshot canonical groups already present in `remote_raw_hourly_rollups` BEFORE seeding, so
    // multiple raw variants (`gemini-4-neon` + `gemini-neon`) of the same unseeded canonical group
    // are all captured on the first pass while later passes never overwrite them with folded sums.
    let mut existing_groups: std::collections::HashSet<(String, String, String, i64)> =
        std::collections::HashSet::new();
    {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT device_id, provider_id, canonical_model_id, bucket_start_ms FROM remote_raw_hourly_rollups",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (dev, prov, canon, bucket) = row?;
            existing_groups.insert((dev, prov, canonical_model_id(&canon), bucket));
        }
    }

    // Keep any already-seeded raw ledger rows canonicalized and repriced against the effective catalog.
    if !existing_groups.is_empty() {
        let mut raw_models_stmt =
            tx.prepare("SELECT DISTINCT provider_id, raw_model_id FROM remote_raw_hourly_rollups")?;
        let raw_pairs: Vec<(String, String)> = raw_models_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (provider_id, raw_model_id) in raw_pairs {
            let canonical = canonical_model_id(&raw_model_id);
            tx.execute(
                "UPDATE remote_raw_hourly_rollups SET canonical_model_id = ?1 WHERE provider_id = ?2 AND raw_model_id = ?3 AND canonical_model_id != ?1",
                params![canonical, provider_id, raw_model_id],
            )?;
            if canonical != raw_model_id {
                type RawTokenRow = (i64, i64, i64, i64, i64, i64, i64, i64);
                let mut rows_stmt = tx.prepare(
                    r#"
                    SELECT rowid, request_count, observable_step_count, input_tokens, output_tokens,
                           cache_read_tokens, cache_write_tokens, reasoning_tokens
                    FROM remote_raw_hourly_rollups
                    WHERE provider_id = ?1 AND raw_model_id = ?2
                    "#,
                )?;
                let raw_rows: Vec<RawTokenRow> = rows_stmt
                    .query_map(params![provider_id, raw_model_id], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                if let Some(rule) = resolve_pricing(catalog, &provider_id, &canonical) {
                    let mut upd = tx.prepare(
                        "UPDATE remote_raw_hourly_rollups SET estimated_cost_micro_usd = ?1, cache_saved_micro_usd = ?2 WHERE rowid = ?3",
                    )?;
                    for (rowid, req, obs_cnt, inp, out, cr, cw, reas) in raw_rows {
                        let total_tokens = inp + out + cr + cw + reas;
                        let (cost, saved) = if total_tokens == 0 && obs_cnt >= req {
                            (0, 0)
                        } else {
                            let c = crate::pricing::compute_event_cost(rule, inp, out, cr, cw, reas)?;
                            (c.estimated_cost_micro_usd, c.cache_saved_micro_usd)
                        };
                        upd.execute(params![cost, saved, rowid])?;
                    }
                }
            }
        }
    }

    // Reprice non-canonical `usage_hourly_rollups` rows BEFORE seeding `remote_raw_hourly_rollups`.
    for (provider_id, model_id) in distinct_provider_models(tx, "usage_hourly_rollups")? {
        let canonical = canonical_model_id(&model_id);
        if canonical != model_id {
            reprice_rollup_rows_for_model(
                tx,
                "usage_hourly_rollups",
                &provider_id,
                &model_id,
                &canonical,
                catalog,
            )?;
        }
    }

    type SeedHourlyRow = (
        String,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        f64,
        f64,
        i64,
    );
    let remote_rows: Vec<SeedHourlyRow> = {
        let mut stmt = tx.prepare(
            r#"
            SELECT device_id, provider_id, model_id, bucket_start_ms,
                   request_count, observable_step_count, input_tokens, output_tokens,
                   cache_read_tokens, cache_write_tokens, reasoning_tokens,
                   estimated_cost_micro_usd, cache_saved_micro_usd,
                   total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            FROM usage_hourly_rollups
            WHERE device_id IN (SELECT device_id FROM devices WHERE platform = 'remote')
            "#,
        )?;
        let mapped = stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
                r.get(14)?,
                r.get(15)?,
                r.get(16)?,
                r.get(17)?,
            ))
        })?;
        mapped.collect::<rusqlite::Result<_>>()?
    };

    if !remote_rows.is_empty() {
        let mut ins = tx.prepare(
            r#"
            INSERT OR REPLACE INTO remote_raw_hourly_rollups (
                device_id, provider_id, raw_model_id, canonical_model_id, bucket_start_ms,
                request_count, observable_step_count, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, reasoning_tokens,
                estimated_cost_micro_usd, cache_saved_micro_usd,
                total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
            "#,
        )?;
        for row in remote_rows {
            let canonical = canonical_model_id(&row.2);
            if existing_groups.contains(&(row.0.clone(), row.1.clone(), canonical.clone(), row.3)) {
                continue;
            }
            ins.execute(params![
                row.0, row.1, row.2, canonical, row.3, row.4, row.5, row.6, row.7, row.8, row.9,
                row.10, row.11, row.12, row.13, row.14, row.15, row.16, row.17
            ])?;
        }
    }

    Ok(())
}

/// Folds model-id spelling variants (display names, namespace prefixes, effort/routing suffixes,
/// versionless Gemini 4 codenames) into [`canonical_model_id`] slugs, repricing non-canonical
/// rollup rows before merging colliding buckets and folding `remote_activity` when present.
fn canonicalize_stored_model_ids(
    tx: &rusqlite::Transaction<'_>,
    now_ms: i64,
) -> CoreResult<bool> {
    canonicalize_stored_model_ids_with_options(tx, now_ms, true)
}

fn canonicalize_stored_model_ids_with_options(
    tx: &rusqlite::Transaction<'_>,
    now_ms: i64,
    allow_seed_from_hourly: bool,
) -> CoreResult<bool> {
    let mut changed = false;

    for (provider_id, model_id) in distinct_provider_models(tx, "usage_events")? {
        let canonical = canonical_model_id(&model_id);
        if canonical != model_id {
            tx.execute(
                "UPDATE usage_events SET model_id = ?1 WHERE provider_id = ?2 AND model_id = ?3",
                params![canonical, provider_id, model_id],
            )?;
            changed = true;
        }
    }

    let catalog = effective_migration_pricing_catalog(tx)?;
    ensure_and_seed_remote_raw_hourly_rollups(tx, &catalog, allow_seed_from_hourly)?;

    for table in ["usage_hourly_rollups", "usage_daily_rollups"] {
        for (provider_id, model_id) in distinct_provider_models(tx, table)? {
            let canonical = canonical_model_id(&model_id);
            if canonical == model_id {
                continue;
            }
            changed = true;
            reprice_rollup_rows_for_model(
                tx,
                table,
                &provider_id,
                &model_id,
                &canonical,
                &catalog,
            )?;
            tx.execute(
                &format!(
                    r#"
                    INSERT INTO {table} (
                        device_id, provider_id, model_id, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms
                    )
                    SELECT device_id, provider_id, ?1, bucket_start_ms,
                        request_count, observable_step_count, input_tokens, output_tokens,
                        cache_read_tokens, cache_write_tokens, reasoning_tokens,
                        estimated_cost_micro_usd, cache_saved_micro_usd,
                        total_duration_ms, tps_sample_count, tps_sum, max_output_tps,
                        CASE
                            WHEN device_id IN (SELECT device_id FROM devices WHERE platform = 'remote')
                                THEN updated_at_ms
                            ELSE ?4
                        END
                    FROM {table}
                    WHERE provider_id = ?2 AND model_id = ?3
                    ON CONFLICT(device_id, provider_id, model_id, bucket_start_ms) DO UPDATE SET
                        request_count = {table}.request_count + excluded.request_count,
                        observable_step_count = {table}.observable_step_count + excluded.observable_step_count,
                        input_tokens = {table}.input_tokens + excluded.input_tokens,
                        output_tokens = {table}.output_tokens + excluded.output_tokens,
                        cache_read_tokens = {table}.cache_read_tokens + excluded.cache_read_tokens,
                        cache_write_tokens = {table}.cache_write_tokens + excluded.cache_write_tokens,
                        reasoning_tokens = {table}.reasoning_tokens + excluded.reasoning_tokens,
                        estimated_cost_micro_usd = {table}.estimated_cost_micro_usd + excluded.estimated_cost_micro_usd,
                        cache_saved_micro_usd = {table}.cache_saved_micro_usd + excluded.cache_saved_micro_usd,
                        total_duration_ms = {table}.total_duration_ms + excluded.total_duration_ms,
                        tps_sample_count = {table}.tps_sample_count + excluded.tps_sample_count,
                        tps_sum = {table}.tps_sum + excluded.tps_sum,
                        max_output_tps = MAX({table}.max_output_tps, excluded.max_output_tps),
                        updated_at_ms = MAX({table}.updated_at_ms, excluded.updated_at_ms)
                    "#
                ),
                params![canonical, provider_id, model_id, now_ms],
            )?;
            tx.execute(
                &format!("DELETE FROM {table} WHERE provider_id = ?1 AND model_id = ?2"),
                params![provider_id, model_id],
            )?;
        }
    }

    let has_remote_activity: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'remote_activity')",
        [],
        |r| r.get(0),
    )?;
    if has_remote_activity {
        for (provider_id, model_id) in distinct_provider_models(tx, "remote_activity")? {
            let canonical = canonical_model_id(&model_id);
            if canonical == model_id {
                continue;
            }
            changed = true;
            tx.execute(
                r#"
                INSERT INTO remote_activity (
                    device_id, provider_id, model_id, bucket_start_ms,
                    usage_total, updated_at_ms, last_active_at_ms
                )
                SELECT device_id, provider_id, ?1, bucket_start_ms,
                    usage_total, updated_at_ms, last_active_at_ms
                FROM remote_activity
                WHERE provider_id = ?2 AND model_id = ?3
                ON CONFLICT(device_id, provider_id, model_id) DO UPDATE SET
                    usage_total = CASE
                        WHEN excluded.bucket_start_ms > remote_activity.bucket_start_ms
                            THEN excluded.usage_total
                        WHEN excluded.bucket_start_ms = remote_activity.bucket_start_ms
                            THEN remote_activity.usage_total + excluded.usage_total
                        ELSE remote_activity.usage_total
                    END,
                    updated_at_ms = CASE
                        WHEN excluded.bucket_start_ms > remote_activity.bucket_start_ms
                            THEN excluded.updated_at_ms
                        WHEN excluded.bucket_start_ms = remote_activity.bucket_start_ms
                            THEN MAX(remote_activity.updated_at_ms, excluded.updated_at_ms)
                        ELSE remote_activity.updated_at_ms
                    END,
                    bucket_start_ms = MAX(remote_activity.bucket_start_ms, excluded.bucket_start_ms),
                    last_active_at_ms = MAX(remote_activity.last_active_at_ms, excluded.last_active_at_ms)
                "#,
                params![canonical, provider_id, model_id],
            )?;
            tx.execute(
                "DELETE FROM remote_activity WHERE provider_id = ?1 AND model_id = ?2",
                params![provider_id, model_id],
            )?;
        }
    }

    Ok(changed)
}

fn seed_missing_builtin_pricing_tx(tx: &rusqlite::Transaction<'_>) -> CoreResult<bool> {
    let mut added = false;
    for item in default_pricing_catalog() {
        let changed = tx.execute(
            r#"
            INSERT OR IGNORE INTO model_pricing
                (model_pattern, provider_id, input_per_m_micro_usd, output_per_m_micro_usd, cache_read_per_m_micro_usd, cache_write_per_m_micro_usd, reasoning_per_m_micro_usd, is_user_override, effective_from)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)
            "#,
            params![
                item.model_pattern,
                item.provider_id,
                item.input_per_m_micro_usd,
                item.output_per_m_micro_usd,
                item.cache_read_per_m_micro_usd,
                item.cache_write_per_m_micro_usd,
                item.reasoning_per_m_micro_usd,
                item.effective_from,
            ],
        )?;
        if changed > 0 {
            added = true;
        }
    }
    Ok(added)
}

/// Folds model-id spelling variants (display names, namespace prefixes) into
/// [`canonical_model_id`] slugs, merging rollup rows that collide, then reprices
/// events and rebuilds local rollups so merged models share one pricing rule.
fn migrate_v15_to_v16(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    let changed = canonicalize_stored_model_ids(&tx, now_ms)?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![16i64, now_ms],
    )?;
    tx.commit()?;

    if changed {
        crate::storage::repository::recompute_all_costs_and_rollups_with_conn(conn)?;
    }
    Ok(())
}

/// Clears stale non-auth CLI pause reasons (transient timeouts / generic missing-JSON responses)
/// and normalizes epoch-0 `resets_at_ms` placeholders stored by earlier releases.
fn migrate_v16_to_v17(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    tx.execute(
        r#"
        UPDATE provider_configs
        SET cli_auth_paused_reason = NULL, updated_at_ms = ?1
        WHERE cli_auth_paused_reason IS NOT NULL
          AND (cli_auth_paused_reason LIKE '%待返回有效 JSON%' OR cli_auth_paused_reason LIKE '%超时%')
        "#,
        params![now_ms],
    )?;

    tx.execute(
        "UPDATE observed_rate_limits SET resets_at_ms = NULL WHERE resets_at_ms IS NOT NULL AND resets_at_ms <= 0",
        [],
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![17i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// Adds composite `(provider_id, session_id, timestamp_ms)` index on `usage_events`
/// so active-session aggregation and per-session latest meta/TPS lookups avoid scanning
/// full 24-hour event windows.
fn migrate_v17_to_v18(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_usage_events_provider_session_ts ON usage_events(provider_id, session_id, timestamp_ms);",
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![18i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// Seeds newly added built-in Antigravity pricing rules (`gemini-4-neon`,
/// `gemini-flash-worker`), folds Gemini effort/tiered/worker suffixes and
/// Orchestrator dual spellings via [`canonical_model_id`], merges colliding
/// rollups, and reprices/rebuilds local rollups.
fn migrate_v18_to_v19(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    let pricing_added = seed_missing_builtin_pricing_tx(&tx)?;
    let models_changed = canonicalize_stored_model_ids(&tx, now_ms)?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![19i64, now_ms],
    )?;
    tx.commit()?;

    if models_changed || pricing_added {
        crate::storage::repository::recompute_all_costs_and_rollups_with_conn(conn)?;
    }
    Ok(())
}

/// Refreshes stale `2026-01-01` built-in Gemini 4 / Orchestrator / worker pricing baselines
/// (preserving user overrides and newer online-synced rows), folds `gemini-flash-worker` and
/// Gemini 4 `orchestrator-*` slots into their pure underlying `gemini-4-*` models across events
/// and rollups, and recomputes historical costs and local rollups.
fn migrate_v19_to_v20(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    const STALE_GEMINI_PATTERNS: &[&str] = &[
        "orchestrator",
        "gemini-4-neon",
        "gemini 4 argon",
        "gemini-4-argon",
        "gemini 4 carbon",
        "gemini-4-carbon",
        "gemini 4 hydrogen",
        "gemini-4-hydrogen",
        "gemini-flash-worker",
    ];

    let tx = conn.transaction()?;
    let mut pricing_updated = false;
    for item in default_pricing_catalog() {
        if !STALE_GEMINI_PATTERNS.contains(&item.model_pattern.as_str()) {
            continue;
        }
        let changed = tx.execute(
            r#"
            UPDATE model_pricing
            SET input_per_m_micro_usd = ?2,
                output_per_m_micro_usd = ?3,
                cache_read_per_m_micro_usd = ?4,
                cache_write_per_m_micro_usd = ?5,
                reasoning_per_m_micro_usd = ?6
            WHERE model_pattern = ?1
              AND is_user_override = 0
              AND effective_from <= '2026-01-01'
              AND (
                  input_per_m_micro_usd != ?2
                  OR output_per_m_micro_usd != ?3
                  OR cache_read_per_m_micro_usd != ?4
                  OR cache_write_per_m_micro_usd != ?5
                  OR reasoning_per_m_micro_usd != ?6
              )
            "#,
            params![
                item.model_pattern,
                item.input_per_m_micro_usd,
                item.output_per_m_micro_usd,
                item.cache_read_per_m_micro_usd,
                item.cache_write_per_m_micro_usd,
                item.reasoning_per_m_micro_usd,
            ],
        )?;
        if changed > 0 {
            pricing_updated = true;
        }
    }
    if seed_missing_builtin_pricing_tx(&tx)? {
        pricing_updated = true;
    }
    let models_changed = canonicalize_stored_model_ids(&tx, now_ms)?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![20i64, now_ms],
    )?;
    tx.commit()?;

    if models_changed || pricing_updated {
        crate::storage::repository::recompute_all_costs_and_rollups_with_conn(conn)?;
    }
    Ok(())
}

/// Adds local hourly-rollup tombstones (`local_rollup_tombstones`) and full-rollup
/// replacement tracking columns on `sync_state`, queuing a one-time authoritative
/// rollup snapshot push for already-synced databases so Workers prune pre-canonical
/// model buckets cleanly.
fn migrate_v20_to_v21(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS local_rollup_tombstones (
            device_id TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            model_id TEXT NOT NULL,
            bucket_start_ms INTEGER NOT NULL,
            deleted_at_ms INTEGER NOT NULL,
            PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms)
        );
        CREATE INDEX IF NOT EXISTS idx_local_rollup_tombstones_deleted
            ON local_rollup_tombstones(deleted_at_ms);
        "#,
    )?;

    add_column_if_missing(
        &tx,
        "sync_state",
        "full_rollup_push_state",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(
        &tx,
        "sync_state",
        "full_rollup_push_epoch",
        "INTEGER NOT NULL DEFAULT 0",
    )?;

    tx.execute(
        r#"
        UPDATE sync_state
        SET full_rollup_push_state = 1,
            full_rollup_push_epoch = full_rollup_push_epoch + 1,
            updated_at_ms = ?1
        WHERE id = 1 AND last_push_watermark_ms > 0
        "#,
        params![now_ms],
    )?;

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![21i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// Adds account fingerprints and observation times to quota readings, so devices signed in to the
/// same account can be shown as one.
fn migrate_v21_to_v22(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    add_column_if_missing(&tx, "observed_rate_limits", "account_key", "TEXT")?;
    add_column_if_missing(&tx, "remote_subscription_snapshots", "account_key", "TEXT")?;
    add_column_if_missing(&tx, "remote_subscription_snapshots", "observed_at_ms", "INTEGER")?;
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS inferred_account_links (
            provider_id TEXT NOT NULL,
            device_a TEXT NOT NULL,
            plan_a TEXT NOT NULL,
            device_b TEXT NOT NULL,
            plan_b TEXT NOT NULL,
            linked_at_ms INTEGER NOT NULL,
            PRIMARY KEY (provider_id, device_a, plan_a, device_b, plan_b)
        );
        "#,
    )?;
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![22i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// Adds the last activity of other devices, and cleans titles saved before the notes a host app adds
/// to a message were recognised. A title that is nothing but such a note is dropped; the next scan
/// of a session still in use restores it.
fn migrate_v22_to_v23(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS remote_activity (
            device_id TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            model_id TEXT NOT NULL,
            bucket_start_ms INTEGER NOT NULL,
            usage_total INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            last_active_at_ms INTEGER NOT NULL,
            PRIMARY KEY (device_id, provider_id, model_id)
        );

        -- With MAX(), SQLite takes the other columns from the row of the newest bucket.
        INSERT OR IGNORE INTO remote_activity (
            device_id, provider_id, model_id, bucket_start_ms,
            usage_total, updated_at_ms, last_active_at_ms
        )
        SELECT device_id, provider_id, model_id, MAX(bucket_start_ms),
               request_count + input_tokens + output_tokens
                   + cache_read_tokens + cache_write_tokens + reasoning_tokens,
               updated_at_ms, MIN(updated_at_ms, bucket_start_ms + 3600000)
        FROM usage_hourly_rollups
        WHERE request_count > 0
          AND device_id IN (SELECT device_id FROM devices WHERE platform = 'remote')
        GROUP BY device_id, provider_id, model_id;
        "#,
    )?;
    let titles: Vec<(String, String)> = tx
        .prepare("SELECT session_key, title FROM session_titles WHERE source IN ('derived', 'user_prompt')")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (session_key, title) in titles {
        match sanitize_session_title(&title) {
            None => {
                tx.execute(
                    "DELETE FROM session_titles WHERE session_key = ?1",
                    params![session_key],
                )?;
            }
            Some(clean) if title.starts_with("[From Orca ") => {
                tx.execute(
                    "UPDATE session_titles SET title = ?2 WHERE session_key = ?1",
                    params![session_key, clean],
                )?;
            }
            Some(_) => {}
        }
    }
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![23i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// Tracks when a quota window's used percentage or reset cycle last actually changed, so overviews
/// can surface recently active models instead of pinning exhausted idle subscriptions forever.
fn migrate_v23_to_v24(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    add_column_if_missing(&tx, "observed_rate_limits", "changed_at_ms", "INTEGER")?;
    add_column_if_missing(&tx, "remote_subscription_snapshots", "changed_at_ms", "INTEGER")?;
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![24i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// Folds versionless Antigravity Gemini 4 codename rows (`gemini-neon`, `gemini-carbon`,
/// `gemini-hydrogen`, `gemini-argon` and their UI display / effort variants) into canonical
/// `gemini-4-*` slugs across events, hourly/daily rollups, and `remote_activity`, repricing
/// previously fallback-priced rows, seeding `remote_raw_hourly_rollups` for mixed-version
/// incremental sync, and rebuilding local rollups in a single atomic transaction.
fn migrate_v24_to_v25(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    let pricing_added = seed_missing_builtin_pricing_tx(&tx)?;
    let catalog = effective_migration_pricing_catalog(&tx)?;
    ensure_and_seed_remote_raw_hourly_rollups(&tx, &catalog, true)?;

    let models_changed = canonicalize_stored_model_ids_with_options(&tx, now_ms, true)?;
    if models_changed || pricing_added {
        recompute_all_costs_and_rollups_tx(&tx, &catalog, now_ms)?;
    }

    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![25i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// Adds account fingerprints, device-scoped spend flags, and raw observation timestamps to API
/// balances and synced PAYG snapshots, normalizing any pre-existing future `fetched_at_ms`.
/// For databases that already ran the shipped v25 release (where `remote_raw_hourly_rollups` was
/// absent, remote rollups were folded in place, and post-commit local repricing could have been
/// interrupted), repairs local event/rollup costs + full push state and schedules authoritative
/// `since = 0` raw-history rehydration for existing remote rollup devices.
fn migrate_v25_to_v26(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    let had_raw_ledger_table: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'remote_raw_hourly_rollups')",
        [],
        |r| r.get(0),
    )?;
    let pricing_added = seed_missing_builtin_pricing_tx(&tx)?;
    let catalog = effective_migration_pricing_catalog(&tx)?;
    ensure_and_seed_remote_raw_hourly_rollups(&tx, &catalog, had_raw_ledger_table)?;
    let models_changed =
        canonicalize_stored_model_ids_with_options(&tx, now_ms, had_raw_ledger_table)?;
    if !had_raw_ledger_table || models_changed || pricing_added {
        recompute_all_costs_and_rollups_tx(&tx, &catalog, now_ms)?;
    }
    add_column_if_missing(&tx, "sync_state", "pull_history_since_ms", "INTEGER")?;
    if !had_raw_ledger_table {
        let queued_remote_devices = tx.execute(
            r#"
            INSERT OR IGNORE INTO remote_devices_pending_rehydration (device_id, deferred_pull)
            SELECT DISTINCT device_id, 0 FROM usage_hourly_rollups
            WHERE device_id IN (SELECT device_id FROM devices WHERE platform = 'remote')
            UNION
            SELECT DISTINCT device_id, 0 FROM usage_daily_rollups
            WHERE device_id IN (SELECT device_id FROM devices WHERE platform = 'remote')
            "#,
            [],
        )?;
        if queued_remote_devices > 0 {
            tx.execute(
                "UPDATE sync_state SET last_pull_watermark_ms = 0, pull_history_since_ms = 0, updated_at_ms = ?1 WHERE id = 1",
                params![now_ms],
            )?;
        }
    }

    add_column_if_missing(&tx, "provider_balances", "account_key", "TEXT")?;
    add_column_if_missing(&tx, "provider_balances", "cycle_reset_ms", "INTEGER")?;
    add_column_if_missing(
        &tx,
        "remote_subscription_snapshots",
        "raw_observed_at_ms",
        "INTEGER",
    )?;
    add_column_if_missing(
        &tx,
        "remote_subscription_snapshots",
        "last_reliable_reset_ms",
        "INTEGER",
    )?;
    add_column_if_missing(
        &tx,
        "remote_subscription_snapshots",
        "invalidated_reset_ms",
        "INTEGER",
    )?;
    tx.execute(
        r#"
        UPDATE remote_subscription_snapshots
        SET last_reliable_reset_ms = resets_at_ms
        WHERE last_reliable_reset_ms IS NULL
          AND resets_at_ms IS NOT NULL
          AND resets_at_ms > 0
          AND used_percent > 0.0
        "#,
        [],
    )?;
    add_column_if_missing(&tx, "remote_payg_snapshots", "account_key", "TEXT")?;
    add_column_if_missing(
        &tx,
        "remote_payg_snapshots",
        "device_scoped_spend",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(&tx, "remote_payg_snapshots", "raw_fetched_at_ms", "INTEGER")?;
    add_column_if_missing(&tx, "remote_payg_snapshots", "cycle_reset_ms", "INTEGER")?;
    tx.execute_batch(
        r#"
        DROP TABLE IF EXISTS provider_cycle_switches;
        CREATE TABLE IF NOT EXISTS provider_cycle_state (
            provider_id TEXT NOT NULL,
            pool_key TEXT NOT NULL,
            active_reset_ms INTEGER,
            active_duration_ms INTEGER,
            active_observed_at_ms INTEGER,
            switched_at_ms INTEGER,
            PRIMARY KEY (provider_id, pool_key)
        );
        CREATE TABLE IF NOT EXISTS remote_raw_hourly_tombstones (
            device_id TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            raw_model_id TEXT NOT NULL,
            bucket_start_ms INTEGER NOT NULL,
            deleted_at_ms INTEGER NOT NULL,
            PRIMARY KEY (device_id, provider_id, raw_model_id, bucket_start_ms)
        );
        "#,
    )?;
    // Seed reliable long-cycle state from `observed_rate_limits` (detecting contradictory aliases
    // and cleaning up pre-switch unkeyed balances without fabricating `cycle_reset_ms` proof).
    {
        type ObsSeedRow = (String, String, Option<i64>, f64, Option<i64>, i64);
        let obs_rows: Vec<ObsSeedRow> = {
            let mut stmt = tx.prepare(
                r#"
                SELECT provider_id, window_name, window_minutes, used_percent, resets_at_ms, observed_at_ms
                FROM observed_rate_limits
                WHERE account_key IS NULL AND LOWER(provider_id) IN ('codex', 'antigravity')
                ORDER BY observed_at_ms ASC, window_name ASC
                "#,
            )?;
            let mapped = stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?;
            mapped.collect::<rusqlite::Result<_>>()?
        };
        type PoolTrackerValue = (String, Option<i64>, Option<i64>, i64, Option<i64>);
        let mut pool_tracker: std::collections::HashMap<(String, String), PoolTrackerValue> =
            std::collections::HashMap::new();
        for (pid, wname, wmins, used_pct, reset_opt, obs_ms) in obs_rows {
            let Some(pool_key) = crate::account_quota::long_cycle_pool_key(&wname, wmins) else {
                continue;
            };
            let pid_lower = pid.trim().to_ascii_lowercase();
            let dur_ms = if let Some(m) = wmins.filter(|&m| m >= 9_600) {
                m.saturating_mul(60_000)
            } else if wname.to_ascii_lowercase().contains("month")
                || wname.to_ascii_lowercase().contains("30d")
            {
                30 * 86_400_000i64
            } else {
                7 * 86_400_000i64
            };
            let is_zero = !used_pct.is_finite() || used_pct <= 0.0;
            let valid_reset = reset_opt.filter(|&r| r > obs_ms);
            let entry_key = (pid_lower.clone(), pool_key.clone());

            if let Some((prev_wname, prev_reset_opt, prev_dur_opt, prev_obs_ms, prev_sw)) =
                pool_tracker.get(&entry_key).cloned()
            {
                if prev_wname != wname && prev_obs_ms <= obs_ms {
                    tx.execute(
                        "DELETE FROM observed_rate_limits WHERE LOWER(provider_id) = ?1 AND window_name = ?2 AND account_key IS NULL",
                        params![pid_lower, prev_wname],
                    )?;
                }
                if is_zero {
                    if let (Some(prev_r), Some(zero_r)) = (prev_reset_opt, valid_reset) {
                        if prev_r > obs_ms.saturating_add(5_000)
                            && (prev_r - zero_r).abs() > 5_000
                        {
                            let sw = Some(prev_sw.map_or(obs_ms, |s| s.max(obs_ms)));
                            tx.execute(
                                "DELETE FROM provider_balances WHERE LOWER(provider_id) = ?1 AND account_key IS NULL AND fetched_at_ms < ?2",
                                params![pid_lower, obs_ms],
                            )?;
                            pool_tracker.insert(entry_key, (wname, None, None, obs_ms, sw));
                        }
                    } else if prev_reset_opt.is_none() {
                        pool_tracker.insert(entry_key, (wname, None, None, obs_ms, prev_sw));
                    }
                } else if let Some(new_r) = valid_reset {
                    let mut sw = prev_sw;
                    if let Some(prev_r) = prev_reset_opt {
                        let prev_d = prev_dur_opt.unwrap_or(7 * 86_400_000);
                        let tol = if dur_ms <= 8 * 86_400_000 {
                            60_000
                        } else {
                            2 * 86_400_000
                        };
                        let new_start = new_r.saturating_sub(dur_ms);
                        let conflicts = (prev_r - new_r).abs() > 5_000
                            && (prev_r > obs_ms.saturating_add(5_000)
                                || (prev_r > new_start.saturating_add(tol)
                                    && prev_r < new_r.saturating_sub(5_000))
                                || (new_r
                                    > prev_r.saturating_sub(prev_d).saturating_add(tol)
                                    && new_r < prev_r.saturating_sub(5_000)));
                        if conflicts {
                            let cutoff_ms = if prev_obs_ms == obs_ms {
                                obs_ms.saturating_add(1)
                            } else {
                                obs_ms
                            };
                            sw = Some(prev_sw.map_or(cutoff_ms, |s| s.max(cutoff_ms)));
                            tx.execute(
                                "DELETE FROM provider_balances WHERE LOWER(provider_id) = ?1 AND account_key IS NULL AND fetched_at_ms < ?2",
                                params![pid_lower, cutoff_ms],
                            )?;
                        }
                    }
                    pool_tracker.insert(
                        entry_key,
                        (wname, Some(new_r), Some(dur_ms), obs_ms, sw),
                    );
                }
            } else if is_zero {
                pool_tracker.insert(entry_key, (wname, None, None, obs_ms, None));
            } else if let Some(new_r) = valid_reset {
                pool_tracker.insert(
                    entry_key,
                    (wname, Some(new_r), Some(dur_ms), obs_ms, None),
                );
            }
        }
        for ((pid_lower, pool_key), (_, act_reset, act_dur, act_obs, sw)) in pool_tracker {
            tx.execute(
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
                params![pid_lower, pool_key, act_reset, act_dur, act_obs, sw],
            )?;
            if sw.is_some() {
                tx.execute(
                    r#"
                    DELETE FROM payg_accounts
                    WHERE LOWER(provider_id) = ?1
                      AND is_auto = 1
                      AND user_dismissed = 0
                      AND manual_balance_micro_usd IS NULL
                      AND monthly_budget_micro_usd IS NULL
                      AND NOT EXISTS (
                          SELECT 1 FROM provider_balances b
                          WHERE LOWER(b.provider_id) = ?1
                            AND UPPER(b.currency) NOT IN ('QUOTA', 'CREDITS_NONE')
                      )
                    "#,
                    params![pid_lower],
                )?;
            }
        }
    }
    tx.execute(
        "UPDATE remote_subscription_snapshots SET raw_observed_at_ms = observed_at_ms WHERE raw_observed_at_ms IS NULL AND observed_at_ms IS NOT NULL",
        [],
    )?;
    tx.execute(
        r#"
        UPDATE remote_subscription_snapshots
        SET observed_at_ms = MIN(observed_at_ms, updated_at_ms, ?1)
        WHERE observed_at_ms IS NOT NULL AND observed_at_ms > ?1
        "#,
        params![now_ms],
    )?;
    tx.execute(
        "UPDATE remote_payg_snapshots SET raw_fetched_at_ms = fetched_at_ms WHERE raw_fetched_at_ms IS NULL AND fetched_at_ms IS NOT NULL",
        [],
    )?;
    tx.execute(
        r#"
        UPDATE remote_payg_snapshots
        SET fetched_at_ms = MIN(fetched_at_ms, updated_at_ms, ?1)
        WHERE fetched_at_ms IS NOT NULL AND fetched_at_ms > ?1
        "#,
        params![now_ms],
    )?;
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![26i64, now_ms],
    )?;
    tx.commit()?;
    Ok(())
}

/// Adds composite/partial performance indexes across rollups, events, and sync tables, plus
/// nullable cursor resume metadata columns so incremental tailers skip unchanged historical logs
/// and cold-resume without re-scanning entire files.
fn migrate_v26_to_v27(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        r#"
        CREATE INDEX IF NOT EXISTS idx_hourly_rollups_device_bucket
            ON usage_hourly_rollups(device_id, bucket_start_ms);
        CREATE INDEX IF NOT EXISTS idx_hourly_rollups_provider_bucket
            ON usage_hourly_rollups(provider_id, bucket_start_ms);
        CREATE INDEX IF NOT EXISTS idx_hourly_rollups_device_updated
            ON usage_hourly_rollups(device_id, updated_at_ms);
        CREATE INDEX IF NOT EXISTS idx_daily_rollups_device_bucket
            ON usage_daily_rollups(device_id, bucket_start_ms);
        CREATE INDEX IF NOT EXISTS idx_daily_rollups_provider_bucket
            ON usage_daily_rollups(provider_id, bucket_start_ms);
        CREATE INDEX IF NOT EXISTS idx_usage_events_device_provider_ts
            ON usage_events(device_id, provider_id, timestamp_ms);
        CREATE INDEX IF NOT EXISTS idx_usage_events_device_provider_model_ts
            ON usage_events(device_id, provider_id, model_id, timestamp_ms);
        CREATE INDEX IF NOT EXISTS idx_usage_events_tps_ts
            ON usage_events(timestamp_ms)
            WHERE output_tps IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_remote_activity_last_active
            ON remote_activity(last_active_at_ms);
        CREATE INDEX IF NOT EXISTS idx_remote_subs_dev_prov
            ON remote_subscription_snapshots(device_id, provider_id);
        CREATE INDEX IF NOT EXISTS idx_ingestion_cursors_provider_updated
            ON ingestion_cursors(provider_id, updated_at_ms);
        "#,
    )?;
    add_column_if_missing(&tx, "ingestion_cursors", "file_len", "INTEGER")?;
    add_column_if_missing(&tx, "ingestion_cursors", "mtime_ns", "TEXT")?;
    add_column_if_missing(&tx, "ingestion_cursors", "created_ns", "TEXT")?;
    add_column_if_missing(&tx, "ingestion_cursors", "resume_state_json", "TEXT")?;
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
        params![27i64, now_ms],
    )?;
    tx.commit()?;
    let _ = conn.execute_batch("PRAGMA optimize;");
    Ok(())
}

/// Cheap read-only check so up-to-date databases avoid opening a write transaction on every startup.
fn defaults_already_seeded(conn: &Connection) -> CoreResult<bool> {
    let has_core: bool = conn.query_row(
        r#"
        SELECT EXISTS(SELECT 1 FROM devices LIMIT 1)
           AND EXISTS(SELECT 1 FROM app_preferences WHERE id = 1)
           AND EXISTS(SELECT 1 FROM sync_state WHERE id = 1)
        "#,
        [],
        |r| r.get(0),
    )?;
    if !has_core {
        return Ok(false);
    }
    let mut prov_stmt =
        conn.prepare("SELECT EXISTS(SELECT 1 FROM provider_configs WHERE provider_id = ?1)")?;
    for provider_id in provider_ids::ALL {
        let exists: bool = prov_stmt.query_row(params![provider_id], |r| r.get(0))?;
        if !exists {
            return Ok(false);
        }
    }
    let mut pricing_stmt =
        conn.prepare("SELECT EXISTS(SELECT 1 FROM model_pricing WHERE model_pattern = ?1)")?;
    for item in default_pricing_catalog() {
        let exists: bool = pricing_stmt.query_row(params![item.model_pattern], |r| r.get(0))?;
        if !exists {
            return Ok(false);
        }
    }
    Ok(true)
}

fn distinct_provider_models(conn: &Connection, table: &str) -> CoreResult<Vec<(String, String)>> {
    let mut stmt = conn.prepare(&format!("SELECT DISTINCT provider_id, model_id FROM {table}"))?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn seed_defaults(conn: &mut Connection, now_ms: i64) -> CoreResult<()> {
    let tx = conn.transaction()?;

    // 1. Ensure local device exists
    let device_count: i64 = tx.query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))?;
    if device_count == 0 {
        let device_id = uuid::Uuid::new_v4().to_string();
        let platform = std::env::consts::OS.to_string();
        let default_name = format!("{platform}-workstation");
        tx.execute(
            "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES (?1, ?2, ?3, ?4)",
            params![device_id, default_name, platform, now_ms],
        )?;
    }

    // 2. Ensure default provider configs exist
    for provider_id in provider_ids::ALL {
        tx.execute(
            r#"
            INSERT OR IGNORE INTO provider_configs
                (provider_id, enabled, collection_mode, custom_log_paths_json, has_credential, last_sync_at_ms, last_error, updated_at_ms)
            VALUES (?1, 1, ?2, '[]', 0, NULL, NULL, ?3)
            "#,
            params![provider_id, CollectionMode::LocalLog.as_str(), now_ms],
        )?;
    }

    // 3. Seed built-in pricing catalog (preserves user overrides)
    seed_missing_builtin_pricing_tx(&tx)?;

    // 4. Seed default preferences row (id = 1); fresh installs deliberately start with ZERO
    //    auto-seeded subscription plans.
    let prefs = AppPreferences::default();
    tx.execute(
        r#"
        INSERT OR IGNORE INTO app_preferences
            (id, currency, usd_to_cny_rate, theme, minimize_to_tray, launch_at_startup,
             otlp_enabled, otlp_port, device_display_name,
             bg_mode, bg_image_path, bg_preset_id, bg_opacity, bg_blur_px,
             auto_sync_pricing, exchange_rate_auto, last_rate_sync_at_ms, last_pricing_sync_at_ms,
             auto_check_updates, floating_window_enabled, background_cli_quota_poll, updated_at_ms)
        VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
        "#,
        params![
            prefs.currency.as_str(),
            prefs.usd_to_cny_rate,
            prefs.theme,
            i64::from(prefs.minimize_to_tray),
            i64::from(prefs.launch_at_startup),
            i64::from(prefs.otlp_enabled),
            i64::from(prefs.otlp_port),
            prefs.device_display_name,
            prefs.bg_mode,
            prefs.bg_image_path,
            prefs.bg_preset_id,
            prefs.bg_opacity,
            prefs.bg_blur_px,
            i64::from(prefs.auto_sync_pricing),
            i64::from(prefs.exchange_rate_auto),
            prefs.last_rate_sync_at_ms,
            prefs.last_pricing_sync_at_ms,
            i64::from(prefs.auto_check_updates),
            i64::from(prefs.floating_window_enabled),
            i64::from(prefs.background_cli_quota_poll),
            now_ms,
        ],
    )?;

    // 5. Seed cloud sync state row (id = 1)
    tx.execute(
        r#"
        INSERT OR IGNORE INTO sync_state
            (id, enabled, worker_url, e2ee_enabled, e2ee_kdf_salt_hex,
             last_push_watermark_ms, last_pull_watermark_ms, last_sync_at_ms, last_sync_error, updated_at_ms)
        VALUES (1, 0, NULL, 0, NULL, 0, 0, NULL, NULL, ?1)
        "#,
        params![now_ms],
    )?;

    tx.commit()?;
    Ok(())
}
