use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tempfile::tempdir;
use tokvane_collectors::otlp::{
    ingest_otlp_logs_payload, ingest_otlp_metrics_payload, start_loopback_otlp_server,
    validate_loopback_addr,
};
use tokvane_collectors::providers::antigravity::AntigravityParser;
use tokvane_collectors::providers::claude_code::{read_claude_stats_cache, ClaudeCodeParser};
use tokvane_collectors::providers::codex::CodexParser;
use tokvane_collectors::providers::deepseek_harness::DeepSeekHarnessParser;
use tokvane_collectors::providers::kimi_code::KimiCodeParser;
use tokvane_collectors::providers::minimax_code::MiniMaxCodeParser;
use tokvane_collectors::providers::qcode::QCodeParser;
use tokvane_collectors::providers::workbuddy::WorkbuddyParser;
use tokvane_collectors::watcher::{discover_files_for_parser, tail_file_incremental};
use tokvane_collectors::{
    refresh_provider_balance_with_fetcher, AuthHttpFetcher, BalanceApiEndpoints,
    CollectorCoordinator, MemoryCredentialStore, CredentialManager,
};
use tokvane_core::analytics::AnalyticsFilter;
use tokvane_core::domain::{
    provider_ids, CustomProtocolKind, CustomProviderRule, DeclarativeMappingSpec,
};
use tokvane_core::Storage;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

#[test]
fn replays_claude_codex_and_antigravity_fixtures_accurately() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let dev_id = storage.local_device().expect("device").device_id;
    let fx = fixtures_dir();

    // 1. Claude Code
    let cc_parser = ClaudeCodeParser::new();
    let cc_file = fx.join("claude_code").join("project_alpha").join("sess-cc-001.jsonl");
    let cc_out = tail_file_incremental(&storage, &cc_parser, &cc_file, &dev_id).expect("cc tail");
    assert_eq!(cc_out.events_inserted, 2);

    let stats_cache =
        read_claude_stats_cache(&fx.join("claude_code").join("stats-cache.json"))
            .expect("read stats")
            .expect("some stats");
    assert_eq!(stats_cache.total_sessions, 12);
    assert_eq!(stats_cache.total_messages, 480);

    // 2. Codex
    let codex_parser = CodexParser::new();
    let codex_file = fx
        .join("codex")
        .join("2026")
        .join("11")
        .join("15")
        .join("rollout-2026-11-15T10-05-00-sess-codex-001.jsonl");
    let codex_out =
        tail_file_incremental(&storage, &codex_parser, &codex_file, &dev_id).expect("codex tail");
    assert_eq!(codex_out.events_inserted, 2);

    let rate_limits = storage.list_observed_rate_limits().expect("rate limits");
    assert_eq!(rate_limits.len(), 2);
    assert!(rate_limits
        .iter()
        .any(|r| r.window_name == "primary" && (r.used_percent - 35.5).abs() < 0.01));

    // 3. Antigravity (must skip transcript_full.jsonl)
    let ag_parser = AntigravityParser::new();
    let ag_root = fx.join("antigravity");
    let ag_cfg = tokvane_core::domain::ProviderConfig {
        provider_id: provider_ids::ANTIGRAVITY.to_string(),
        enabled: true,
        collection_mode: tokvane_core::domain::CollectionMode::LocalLog,
        custom_log_paths: vec![ag_root.to_string_lossy().to_string()],
        has_credential: false,
        last_sync_at_ms: None,
        last_error: None,
        cli_auth_paused_reason: None,
        updated_at_ms: 0,
    };
    let ag_files = discover_files_for_parser(&ag_parser, Some(&ag_cfg));
    assert!(ag_files.iter().any(|p| p.ends_with("transcript.jsonl")));
    assert!(!ag_files.iter().any(|p| p.ends_with("transcript_full.jsonl")));

    let ag_file = ag_root
        .join("conv-001")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let ag_out =
        tail_file_incremental(&storage, &ag_parser, &ag_file, &dev_id).expect("ag tail");
    assert_eq!(ag_out.events_inserted, 2);

    let filter = AnalyticsFilter {
        start_ms: 0,
        end_ms: i64::MAX / 2,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let ov = storage.query_overview(&filter, 1_800_000_000_000).expect("overview");
    assert_eq!(ov.total_requests, 6);
    assert_eq!(ov.observable_steps, 1);

    // Re-running all 3 files is strictly idempotent
    let cc_again = tail_file_incremental(&storage, &cc_parser, &cc_file, &dev_id).expect("re-tail");
    assert_eq!(cc_again.events_inserted, 0);
}

#[test]
fn incremental_tailer_handles_partial_lines_concurrent_writers_truncation_and_rotation() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("tail-test.db");
    let storage = Storage::open_file(&db_path).expect("db");
    let dev_id = storage.local_device().expect("device").device_id;

    let log_path = dir.path().join("sess-live.jsonl");
    let parser = ClaudeCodeParser::new();

    // Hold a concurrent write handle open while tailing (verifies Windows shared read lock compatibility)
    let mut writer = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("open writer");

    let line1 = r#"{"type":"assistant","timestamp":"2026-11-15T12:00:00Z","sessionId":"s-live","uuid":"u1","message":{"id":"m1","model":"claude-sonnet-4-5","usage":{"input_tokens":1000,"output_tokens":200}}}"#;
    writeln!(writer, "{line1}").expect("write line1");
    // Write an incomplete line without '\n'
    let partial_prefix = r#"{"type":"assistant","timestamp":"2026-11-15T12:00:05Z","sessionId":"s-live","uuid":"u2","message":{"id":"m2""#;
    write!(writer, "{partial_prefix}").expect("write partial");
    writer.flush().expect("flush");

    let out1 = tail_file_incremental(&storage, &parser, &log_path, &dev_id).expect("tail 1");
    assert_eq!(out1.events_inserted, 1);

    // Finish writing line2 while writer remains open
    let line2_rest = r#","model":"claude-sonnet-4-5","usage":{"input_tokens":500,"output_tokens":100}}}"#;
    writeln!(writer, "{line2_rest}").expect("finish line2");
    writer.flush().expect("flush2");

    let out2 = tail_file_incremental(&storage, &parser, &log_path, &dev_id).expect("tail 2");
    assert_eq!(out2.events_inserted, 1);
    drop(writer);

    // Simulate truncation + rewrite with old line1 + new line3 (must NOT double count line1!)
    {
        let mut trunc = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&log_path)
            .expect("truncate");
        writeln!(trunc, "{line1}").expect("rewrite 1");
        let line3 = r#"{"type":"assistant","timestamp":"2026-11-15T12:01:00Z","sessionId":"s-live","uuid":"u3","message":{"id":"m3","model":"claude-sonnet-4-5","usage":{"input_tokens":200,"output_tokens":50}}}"#;
        writeln!(trunc, "{line3}").expect("write 3");
        trunc.flush().expect("flush3");
    }

    let out3 = tail_file_incremental(&storage, &parser, &log_path, &dev_id).expect("tail 3");
    assert!(out3.reset_detected);
    assert_eq!(out3.events_inserted, 1);
    assert_eq!(out3.events_deduplicated, 1);

    // Verify exact total across all steps = 3 requests, 2050 tokens
    let filter = AnalyticsFilter {
        start_ms: 0,
        end_ms: i64::MAX / 2,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let ov = storage.query_overview(&filter, 1_800_000_000_000).expect("ov");
    assert_eq!(ov.total_requests, 3);
    assert_eq!(ov.total_tokens, 2_050);
}

#[tokio::test]
async fn loopback_otlp_server_receives_and_persists_metrics_and_logs() {
    // 1. Strictly enforce loopback-only binding at validation boundary
    assert!(validate_loopback_addr(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 4318).is_err());
    assert!(validate_loopback_addr(IpAddr::V4(Ipv4Addr::LOCALHOST), 4318).is_ok());

    // 2. Bind real 127.0.0.1 loopback TCP listener and verify clean graceful shutdown
    let storage = Storage::open_in_memory().expect("db");
    let handle = start_loopback_otlp_server(storage.clone(), 0)
        .await
        .expect("start loopback otlp");
    assert!(handle.port > 0);

    // 3. Ingest OTLP/JSON logs payload and verify idempotent deduplication
    let log_payload = serde_json::json!({
        "resourceLogs": [{
            "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "claude-code" } }] },
            "scopeLogs": [{
                "logRecords": [{
                    "timeUnixNano": "1760000000000000000",
                    "attributes": [
                        { "key": "event.name", "value": { "stringValue": "claude_code.api_request" } },
                        { "key": "model", "value": { "stringValue": "claude-sonnet-4-5" } },
                        { "key": "session.id", "value": { "stringValue": "otlp-e2e" } },
                        { "key": "input_tokens", "value": { "intValue": "2500" } },
                        { "key": "output_tokens", "value": { "intValue": "500" } },
                        { "key": "duration_ms", "value": { "intValue": "2500" } }
                    ]
                }]
            }]
        }]
    });

    let log_out = ingest_otlp_logs_payload(&storage, &log_payload).expect("ingest otlp logs");
    assert_eq!(log_out.received, 1);
    assert_eq!(log_out.inserted, 1);
    assert_eq!(log_out.deduplicated, 0);

    let log_replay = ingest_otlp_logs_payload(&storage, &log_payload).expect("replay otlp logs");
    assert_eq!(log_replay.inserted, 0);
    assert_eq!(log_replay.deduplicated, 1);

    // 4. Ingest OTLP/JSON metrics payload (`claude_code.token.usage`)
    let metrics_payload = serde_json::json!({
        "resourceMetrics": [{
            "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "claude-code" } }] },
            "scopeMetrics": [{
                "metrics": [{
                    "name": "claude_code.token.usage",
                    "sum": {
                        "dataPoints": [
                            {
                                "timeUnixNano": "1760000060000000000",
                                "asInt": "1200",
                                "attributes": [
                                    { "key": "model", "value": { "stringValue": "claude-sonnet-4-5" } },
                                    { "key": "session.id", "value": { "stringValue": "otlp-metric-s1" } },
                                    { "key": "type", "value": { "stringValue": "input" } }
                                ]
                            },
                            {
                                "timeUnixNano": "1760000060000000000",
                                "asInt": "300",
                                "attributes": [
                                    { "key": "model", "value": { "stringValue": "claude-sonnet-4-5" } },
                                    { "key": "session.id", "value": { "stringValue": "otlp-metric-s1" } },
                                    { "key": "type", "value": { "stringValue": "output" } }
                                ]
                            }
                        ]
                    }
                }]
            }]
        }]
    });

    let metrics_out =
        ingest_otlp_metrics_payload(&storage, &metrics_payload).expect("ingest otlp metrics");
    assert_eq!(metrics_out.received, 1);
    assert_eq!(metrics_out.inserted, 1);

    // 5. Verify total persisted tokens (2500+500 + 1200+300 = 4500) across 2 requests
    let filter = AnalyticsFilter {
        start_ms: 0,
        end_ms: i64::MAX / 2,
        provider_id: Some(provider_ids::CLAUDE_CODE.to_string()),
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };
    let ov = storage
        .query_overview(&filter, 1_800_000_000_000)
        .expect("overview");
    assert_eq!(ov.total_requests, 2);
    assert_eq!(ov.total_tokens, 4_500);

    handle.stop().await;
}

/// Codex parser rooted at one Codex home inside a temp dir instead of the developer's real ones.
struct CodexParserAt {
    home: PathBuf,
    codex: CodexParser,
}

impl tokvane_collectors::providers::ProviderLogParser for CodexParserAt {
    fn provider_id(&self) -> &str {
        provider_ids::CODEX
    }
    fn default_roots(&self) -> Vec<PathBuf> {
        vec![self.home.join("sessions"), self.home.join("archived_sessions")]
    }
    fn matches_file(&self, path: &std::path::Path) -> bool {
        self.codex.matches_file(path)
    }
    fn init_context(
        &self,
        path: &std::path::Path,
        device_id: &str,
    ) -> tokvane_collectors::providers::FileParseContext {
        self.codex.init_context(path, device_id)
    }
    fn parse_line(
        &self,
        line: &str,
        ctx: &mut tokvane_collectors::providers::FileParseContext,
    ) -> Option<tokvane_collectors::providers::ParsedLineResult> {
        self.codex.parse_line(line, ctx)
    }
}

/// Usage from Cindy's Codex home reaches the model shares, survives a restart plus archiving
/// without being counted twice. Its quota readings only count once Cindy uses the login of `~/.codex`.
#[test]
fn cindy_codex_usage_is_counted_once_and_quota_only_for_the_same_login() {
    // Neither event has cumulative totals, so event ids fall back to the line number.
    let token_count = |second: u32| {
        format!(
            r#"{{"timestamp":"2026-12-20T06:37:{second}Z","type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":2000,"cached_input_tokens":1500,"output_tokens":300,"reasoning_output_tokens":60}}}},"rate_limits":{{"primary":{{"used_percent":40.0,"window_minutes":300}},"secondary":{{"used_percent":50.0,"window_minutes":10080}},"credits":{{"has_credits":true,"balance":"5"}}}}}}}}"#
        )
    };
    let filter = AnalyticsFilter {
        start_ms: 0,
        end_ms: i64::MAX / 2,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: false,
    };

    // `padding` pushes the resume point past the 64 KB warmup window in the second case.
    for (home, linked_on, padding, keeps_quota) in [
        ("CindyGlobal/codex-home", None, 0, false),
        ("CindyGlobal/codex-home", None, 2_000, false),
        #[cfg(unix)]
        ("CindyGlobal/codex-home", Some("202612190000"), 0, true),
        // Linked after the readings were logged: they may come from the account used before.
        #[cfg(unix)]
        ("CindyGlobal/codex-home", Some("202612220000"), 0, false),
        (".codex", None::<&str>, 0, true),
    ] {
        let dir = tempdir().expect("tempdir");
        let codex_home = dir.path().join(home);
        let own_home = dir.path().join(".codex");
        std::fs::create_dir_all(&own_home).expect("mkdir own home");
        std::fs::create_dir_all(&codex_home).expect("mkdir codex home");
        std::fs::write(own_home.join("auth.json"), "{}").expect("own login");
        let login = codex_home.join("auth.json");
        if let Some(_date) = linked_on {
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(own_home.join("auth.json"), &login).expect("link login");
                let dated = std::process::Command::new("touch")
                    .args(["-h", "-t", _date])
                    .arg(&login)
                    .status();
                assert!(dated.expect("run touch").success());
            }
        } else {
            std::fs::write(&login, "{}").expect("separate login");
        }
        let name = "rollout-2026-12-20T14-37-44-sess-astra.jsonl";
        let live = codex_home.join("sessions").join("2026").join("12").join("20").join(name);
        let archived = codex_home.join("archived_sessions").join(name);
        std::fs::create_dir_all(live.parent().unwrap()).expect("mkdir sessions");
        std::fs::create_dir_all(archived.parent().unwrap()).expect("mkdir archived");

        let storage = Storage::open_in_memory().expect("in-memory db");
        // A fresh coordinator has no cached parse state, like the app after a restart.
        let restarted = || {
            CollectorCoordinator::with_parsers(
                storage.clone(),
                vec![Arc::new(CodexParserAt {
                    home: codex_home.clone(),
                    codex: CodexParser::with_own_home(own_home.clone()),
                })],
            )
        };
        let astra_tokens = || {
            // "Now" is 2026-12-20T07:00Z: the model shares only cover the current day.
            let ov = storage.query_overview(&filter, 1_797_750_000_000).expect("overview");
            assert_eq!(ov.top_model_shares.len(), 1);
            assert_eq!(ov.top_model_shares[0].label, "gpt-6.3-astra");
            ov.total_tokens
        };

        let mut content = String::from(concat!(
            r#"{"timestamp":"2026-12-20T06:37:44Z","type":"session_meta","payload":{"id":"sess-astra","cwd":"/work/demo"}}"#,
            "\n",
            r#"{"timestamp":"2026-12-20T06:37:45Z","type":"turn_context","payload":{"model":"gpt-6.3-astra"}}"#,
            "\n",
        ));
        for _ in 0..padding {
            content.push_str(r#"{"timestamp":"2026-12-20T06:37:46Z","type":"event_msg","payload":{"type":"noise"}}"#);
            content.push('\n');
        }
        content.push_str(&format!("{}\n", token_count(50)));
        std::fs::write(&live, &content).expect("write rollout");
        assert_eq!(restarted().scan_now().expect("first scan").events_inserted, 1);
        assert_eq!(astra_tokens(), 2_300);

        content.push_str(&format!("{}\n", token_count(55)));
        std::fs::write(&live, &content).expect("append rollout");
        let appended = restarted()
            .scan_dirty_paths(std::slice::from_ref(&live))
            .expect("dirty scan");
        assert_eq!(appended.events_inserted, 1);
        assert_eq!(astra_tokens(), 4_600);

        std::fs::rename(&live, &archived).expect("archive rollout");
        assert_eq!(restarted().scan_now().expect("archive scan").events_inserted, 0);
        assert_eq!(astra_tokens(), 4_600);

        let limits = storage.list_observed_rate_limits().expect("limits");
        let balances = storage.list_provider_balances().expect("balances");
        let windows = if keeps_quota { 2 } else { 0 };
        assert_eq!(limits.len(), windows, "{home}, linked {linked_on:?}: {limits:?}");
        assert_eq!(!balances.is_empty(), keeps_quota, "{home}, linked {linked_on:?}: {balances:?}");
    }
}

/// An undated line would otherwise pass for a reading taken now, whichever account wrote it.
#[cfg(unix)]
#[test]
fn undated_quota_in_cindy_logs_is_ignored() {
    use tokvane_collectors::providers::ProviderLogParser as _;

    let dir = tempdir().expect("tempdir");
    let own_home = dir.path().join(".codex");
    let cindy_home = dir.path().join("CindyGlobal/codex-home");
    std::fs::create_dir_all(&own_home).expect("mkdir own home");
    std::fs::create_dir_all(&cindy_home).expect("mkdir cindy home");
    std::fs::write(own_home.join("auth.json"), "{}").expect("own login");
    std::os::unix::fs::symlink(own_home.join("auth.json"), cindy_home.join("auth.json"))
        .expect("link login");

    let codex = CodexParserAt {
        home: cindy_home.clone(),
        codex: CodexParser::with_own_home(own_home),
    };
    let log = cindy_home.join("archived_sessions").join("rollout-a.jsonl");
    for (timestamp, readings) in [
        (r#""timestamp":"2099-01-01T00:00:00Z","#, 1),
        (r#""timestamp":"bad","#, 0),
        ("", 0),
    ] {
        let line = format!(
            r#"{{{timestamp}"type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":20,"output_tokens":3}}}},"rate_limits":{{"primary":{{"used_percent":40.0,"window_minutes":300}},"credits":{{"has_credits":true,"balance":"5"}}}}}}}}"#
        );
        let mut ctx = codex.init_context(&log, "device");
        let parsed = codex.parse_line(&line, &mut ctx).expect("usage still counts");
        assert!(parsed.event.is_some());
        assert_eq!(parsed.rate_limits.len(), readings, "{timestamp}");
        assert_eq!(parsed.balance.is_some(), readings > 0, "{timestamp}");
    }
}

/// Kimi's `step.end` re-emits the preceding `usage.record`; without a message id both sides must
/// agree on the line number even when the app restarts between any two lines.
#[test]
fn kimi_step_end_after_restart_updates_usage_instead_of_duplicating_it() {
    let usage = r#"{"type":"usage.record","timestamp":"2026-12-20T06:37:50Z","model":"k3.1-pro","usage":{"input_tokens":100,"output_tokens":20}}"#;
    let step_end = r#"{"type":"context.append_loop_event","event":{"type":"step.end","usage":{"input_tokens":100,"output_tokens":20},"llmServerFirstTokenMs":200,"llmServerDecodeMs":1000}}"#;
    let noise = |len: usize| format!(r#"{{"type":"noise","pad":"{}"}}"#, "x".repeat(len));
    // Exactly the 64 KB window: the resume point of the last append then falls on a line start.
    let aligned = noise(64 * 1024 - usage.len() - 1 - noise(0).len() - 1);

    for prefix in [
        vec![noise(70_000)],
        vec![noise(10), aligned],
        vec![noise(100); 2_000],
        vec![noise(10)],
    ] {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("wire.jsonl");
        let storage = Storage::open_in_memory().expect("in-memory db");
        let dev_id = storage.local_device().expect("device").device_id;
        let mut lines = prefix;
        let mut inserted = Vec::new();
        for next in [None, Some(usage), Some(step_end)] {
            lines.extend(next.map(str::to_string));
            std::fs::write(&path, format!("{}\n", lines.join("\n"))).expect("write wire log");
            // Tailing without a cache rebuilds the parse state, like the app after a restart.
            let out = tail_file_incremental(&storage, &KimiCodeParser::new(), &path, &dev_id)
                .expect("tail kimi");
            inserted.push(out.events_inserted);
        }
        assert_eq!(inserted, [0, 1, 0]);
    }
}

/// Claude Code parser restricted to configured custom paths: `default_roots` is
/// emptied so tests never walk the developer's real `~/.claude/projects`.
struct FixtureOnlyClaudeParser(ClaudeCodeParser);

impl tokvane_collectors::providers::ProviderLogParser for FixtureOnlyClaudeParser {
    fn provider_id(&self) -> &str {
        self.0.provider_id()
    }
    fn default_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn matches_file(&self, path: &std::path::Path) -> bool {
        self.0.matches_file(path)
    }
    fn init_context(
        &self,
        path: &std::path::Path,
        device_id: &str,
    ) -> tokvane_collectors::providers::FileParseContext {
        self.0.init_context(path, device_id)
    }
    fn parse_line(
        &self,
        line: &str,
        ctx: &mut tokvane_collectors::providers::FileParseContext,
    ) -> Option<tokvane_collectors::providers::ParsedLineResult> {
        self.0.parse_line(line, ctx)
    }
    fn finalize_batch(
        &self,
        events: Vec<tokvane_core::domain::NormalizedUsageEvent>,
    ) -> Vec<tokvane_core::domain::NormalizedUsageEvent> {
        self.0.finalize_batch(events)
    }
}

#[test]
fn background_watcher_spawns_from_non_tokio_main_thread_without_panic() {
    use std::sync::mpsc;
    use std::time::Duration;
    use tokvane_collectors::CollectorCoordinator;

    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("watcher-boot.db");
    let storage = Storage::open_file(&db_path).expect("db");

    // Disable default log roots and point Claude Code at a controlled fixture copy
    let cc_dir = dir.path().join("cc_logs");
    std::fs::create_dir_all(&cc_dir).expect("mkdir");
    let cc_log = cc_dir.join("sess-boot.jsonl");
    std::fs::write(
        &cc_log,
        concat!(
            r#"{"type":"assistant","timestamp":"2026-11-15T12:00:00Z","sessionId":"s-boot","uuid":"u-boot-1","message":{"id":"m-boot-1","model":"claude-sonnet-4-5","usage":{"input_tokens":120,"output_tokens":30}}}"#,
            "\n"
        ),
    )
    .expect("write log");

    for pid in [
        provider_ids::CLAUDE_CODE,
        provider_ids::CODEX,
        provider_ids::ANTIGRAVITY,
    ] {
        let mut cfg = tokvane_core::domain::ProviderConfig {
            provider_id: pid.to_string(),
            enabled: pid == provider_ids::CLAUDE_CODE,
            collection_mode: tokvane_core::domain::CollectionMode::LocalLog,
            custom_log_paths: if pid == provider_ids::CLAUDE_CODE {
                vec![cc_log.to_string_lossy().to_string()]
            } else {
                Vec::new()
            },
            has_credential: false,
            last_sync_at_ms: None,
            last_error: None,
            cli_auth_paused_reason: None,
            updated_at_ms: 0,
        };
        if pid == provider_ids::CLAUDE_CODE {
            cfg.enabled = true;
        }
        storage.upsert_provider_config(&cfg).expect("upsert cfg");
    }

    // Hermetic parser set: only the fixture log is scanned, never real home-directory logs.
    let coord = CollectorCoordinator::with_parsers(
        storage.clone(),
        vec![Arc::new(FixtureOnlyClaudeParser(ClaudeCodeParser::new()))],
    );
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let rt_handle = rt.handle().clone();

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (scan_done_tx, scan_done_rx) = mpsc::channel::<usize>();

    // Simulate Tauri `.setup(...)`: plain OS thread with NO entered Tokio runtime context.
    let spawn_thread = std::thread::spawn(move || {
        assert!(tokio::runtime::Handle::try_current().is_err());
        rt_handle.spawn(coord.run_background_watcher_with_hook(shutdown_rx, move |report| {
            let _ = scan_done_tx.send(report.events_inserted);
        }))
    });

    let watcher_task = spawn_thread
        .join()
        .expect("spawning watcher from non-Tokio thread must not panic");

    let inserted = scan_done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("initial startup scan should complete");
    assert!(inserted >= 1);

    shutdown_tx.send(true).expect("signal shutdown");
    rt.block_on(watcher_task)
        .expect("watcher task should exit cleanly");
}

#[tokio::test]
async fn catalog_sync_handles_primary_fallback_offline_and_locks() {
    use std::sync::Mutex;
    use tokvane_collectors::catalog_sync::BoxFuture;
    use tokvane_collectors::{
        sync_catalog_and_rate_with_fetcher, CatalogSyncEndpoints, ReqwestTextFetcher,
        TextHttpFetcher,
    };
    use tokvane_core::domain::{compute_event_id, ModelPricingEntry, NormalizedUsageEvent};

    // Ensure production reqwest client builds cleanly with rustls + timeout settings.
    assert!(ReqwestTextFetcher::new().is_ok());

    let sample_models_dev = serde_json::json!({
        "anthropic": {
            "id": "anthropic",
            "models": {
                "claude-sonnet-4-5": {
                    "id": "claude-sonnet-4-5",
                    "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.3, "cache_write": 3.75 }
                },
                "claude-opus-4-6": {
                    "id": "claude-opus-4-6",
                    "cost": { "input": 15.0, "output": 75.0, "cache_read": 1.5, "cache_write": 18.75 }
                }
            }
        },
        "openai": {
            "id": "openai",
            "models": {
                "gpt-5-codex": {
                    "id": "gpt-5-codex",
                    "cost": { "input": 2.5, "output": 12.0, "cache_read": 0.25 }
                },
                "gpt-5.2-codex": {
                    "id": "gpt-5.2-codex",
                    "cost": { "input": 1.75, "output": 14.0, "cache_read": 0.175 }
                }
            }
        },
        "google": {
            "id": "google",
            "models": {
                "gemini-3-flash": {
                    "id": "gemini-3-flash",
                    "cost": { "input": 0.5, "output": 3.0, "cache_read": 0.05 }
                }
            }
        }
    })
    .to_string();

    let sample_litellm = serde_json::json!({
        "claude-sonnet-4-5": {
            "litellm_provider": "anthropic",
            "mode": "chat",
            "input_cost_per_token": 0.000003,
            "output_cost_per_token": 0.000015,
            "cache_read_input_token_cost": 0.0000003
        },
        "claude-haiku-4-5": {
            "litellm_provider": "anthropic",
            "mode": "chat",
            "input_cost_per_token": 0.000001,
            "output_cost_per_token": 0.000005
        },
        "gpt-5-codex": {
            "litellm_provider": "openai",
            "mode": "chat",
            "input_cost_per_token": 0.0000015,
            "output_cost_per_token": 0.000012
        },
        "gemini-2.5-pro": {
            "litellm_provider": "gemini",
            "mode": "chat",
            "input_cost_per_token": 0.00000125,
            "output_cost_per_token": 0.00001
        },
        "deepseek/deepseek-chat": {
            "litellm_provider": "deepseek",
            "mode": "chat",
            "input_cost_per_token": 0.00000028,
            "output_cost_per_token": 0.00000042
        }
    })
    .to_string();

    let mut sample_sub_plans: Vec<serde_json::Value> =
        tokvane_core::subscription::subscription_plan_templates()
            .into_iter()
            .take(12)
            .map(|mut t| {
                if t.template_id == "google_ai_ultra" {
                    t.plan_name = "Google AI Ultra 20x".to_string();
                }
                let mut v = serde_json::to_value(&t).expect("json");
                v.as_object_mut()
                    .expect("obj")
                    .insert("status".to_string(), serde_json::json!("active"));
                v
            })
            .collect();
    sample_sub_plans.push(serde_json::json!({
        "template_id": "cursor_plus",
        "provider_id": "cursor",
        "plan_name": "Cursor Plus",
        "monthly_fee_micro_usd": 20000000,
        "windows": [],
        "description": "Cursor Plus plan",
        "status": "active"
    }));
    let sample_sub_catalog = serde_json::json!({
        "schema_version": "1.0.0",
        "plans": sample_sub_plans
    })
    .to_string();

    struct MockHttpFetcher {
        models_dev_body: String,
        litellm_body: String,
        sub_catalog_body: String,
        requests: Mutex<Vec<String>>,
    }

    impl TextHttpFetcher for MockHttpFetcher {
        fn fetch_text<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<String, String>> {
            if let Ok(mut guard) = self.requests.lock() {
                guard.push(url.to_string());
            }
            let res = match url {
                "https://mock.local/frankfurter" => {
                    Ok(r#"{"amount":1.0,"base":"USD","rates":{"CNY":7.1852}}"#.to_string())
                }
                "https://mock.local/open-er" => {
                    Ok(r#"{"result":"success","base_code":"USD","rates":{"CNY":7.2100}}"#.to_string())
                }
                "https://mock.local/models-dev" => Ok(self.models_dev_body.clone()),
                "https://mock.local/litellm" => Ok(self.litellm_body.clone()),
                "https://mock.local/sub-pages.github.io"
                | "https://cdn.jsdelivr.net/mock-sub" => Ok(self.sub_catalog_body.clone()),
                _ => Err("HTTP 500".to_string()),
            };
            Box::pin(async move { res })
        }
    }

    let fetcher = MockHttpFetcher {
        models_dev_body: sample_models_dev,
        litellm_body: sample_litellm,
        sub_catalog_body: sample_sub_catalog,
        requests: Mutex::new(Vec::new()),
    };

    // Scenario 1: Primary endpoints succeed, recomputing existing codex event cost
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("dev").device_id;
    let ts = 1_760_000_000_000i64;
    storage
        .ingest_events_with_cursor(
            &[NormalizedUsageEvent {
                event_id: compute_event_id("codex", "s-sync", "m-sync", ts),
                device_id: dev,
                provider_id: provider_ids::CODEX.to_string(),
                session_id: "s-sync".to_string(),
                project_label: "proj".to_string(),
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
            }],
            None,
            &[],
        )
        .expect("ingest");

    let primary_endpoints = CatalogSyncEndpoints {
        frankfurter_url: "https://mock.local/frankfurter".to_string(),
        open_er_url: "https://mock.local/open-er".to_string(),
        models_dev_url: "https://mock.local/models-dev".to_string(),
        litellm_url: "https://mock.local/litellm".to_string(),
        subscription_catalog_urls: vec![
            "https://mock.local/sub-pages.github.io".to_string(),
            "https://cdn.jsdelivr.net/mock-sub".to_string(),
        ],
    };
    let res1 = sync_catalog_and_rate_with_fetcher(&storage, true, &primary_endpoints, &fetcher)
        .await
        .expect("primary sync");
    assert!(res1.rate_updated, "expected rate_updated in res1: {res1:?}");
    assert_eq!(res1.usd_to_cny_rate, "7.1852");
    assert!(res1.pricing_updated);
    assert_eq!(res1.recomputed_events_count, 1);
    assert_eq!(res1.rate_source.as_deref(), Some("frankfurter.dev"));
    assert_eq!(res1.pricing_source.as_deref(), Some("models.dev"));
    assert!(res1.subscriptions_updated);
    assert_eq!(res1.synced_plans_count, 13);
    assert_eq!(res1.subscription_source.as_deref(), Some("github-pages"));
    assert!(res1.warning.is_none());

    let synced_templates = storage.query_subscription_templates(ts).expect("templates");
    assert!(synced_templates.iter().any(|t| t.template_id == "cursor_plus"));
    let ultra_tpl = synced_templates
        .iter()
        .find(|t| t.template_id == "google_ai_ultra")
        .expect("ultra");
    assert_eq!(ultra_tpl.plan_name, "Google AI Ultra");

    // Subsequent non-forced call within 12h/24h TTL makes ZERO HTTP requests
    let calls_before = fetcher.requests.lock().expect("lock").len();
    let res_ttl = sync_catalog_and_rate_with_fetcher(&storage, false, &primary_endpoints, &fetcher)
        .await
        .expect("ttl skip");
    assert!(!res_ttl.rate_updated);
    assert!(!res_ttl.pricing_updated);
    assert!(!res_ttl.subscriptions_updated);
    assert_eq!(fetcher.requests.lock().expect("lock").len(), calls_before);

    // Scenario 2: Primary HTTP 500 -> automatic fallback to open.er-api + litellm + jsdelivr
    let fallback_endpoints = CatalogSyncEndpoints {
        frankfurter_url: "https://mock.local/fail".to_string(),
        open_er_url: "https://mock.local/open-er".to_string(),
        models_dev_url: "https://mock.local/fail".to_string(),
        litellm_url: "https://mock.local/litellm".to_string(),
        subscription_catalog_urls: vec![
            "https://mock.local/fail".to_string(),
            "https://cdn.jsdelivr.net/mock-sub".to_string(),
        ],
    };
    let res2 = sync_catalog_and_rate_with_fetcher(&storage, true, &fallback_endpoints, &fetcher)
        .await
        .expect("fallback sync");
    assert!(res2.rate_updated);
    assert_eq!(res2.usd_to_cny_rate, "7.21");
    assert!(res2.pricing_updated);
    assert_eq!(res2.rate_source.as_deref(), Some("open.er-api.com"));
    assert_eq!(res2.pricing_source.as_deref(), Some("litellm"));
    assert_eq!(res2.subscription_source.as_deref(), Some("jsdelivr"));
    assert!(res2.warning.is_none());

    // Scenario 3: Both endpoints fail -> graceful offline fallback with warning, cached data intact
    let offline_endpoints = CatalogSyncEndpoints {
        frankfurter_url: "https://mock.local/fail".to_string(),
        open_er_url: "https://mock.local/fail".to_string(),
        models_dev_url: "https://mock.local/fail".to_string(),
        litellm_url: "https://mock.local/fail".to_string(),
        subscription_catalog_urls: vec!["https://mock.local/fail".to_string()],
    };
    let res3 = sync_catalog_and_rate_with_fetcher(&storage, true, &offline_endpoints, &fetcher)
        .await
        .expect("offline fallback");
    assert!(!res3.rate_updated);
    assert!(!res3.pricing_updated);
    assert!(!res3.subscriptions_updated);
    assert_eq!(res3.usd_to_cny_rate, "7.21");
    assert!(res3.warning.is_some());

    // Scenario 4: Manual exchange rate lock + pricing user override remain protected on force sync
    let mut prefs = storage.get_preferences().expect("prefs");
    prefs.exchange_rate_auto = false;
    prefs.usd_to_cny_rate = "7.40".to_string();
    storage.update_preferences(&prefs).expect("save locked");

    storage
        .upsert_model_pricing(&ModelPricingEntry {
            model_pattern: "gpt-5-codex".to_string(),
            provider_id: provider_ids::CODEX.to_string(),
            input_per_m_micro_usd: 9_000_000,
            output_per_m_micro_usd: 18_000_000,
            cache_read_per_m_micro_usd: 900_000,
            cache_write_per_m_micro_usd: 0,
            reasoning_per_m_micro_usd: 18_000_000,
            is_user_override: true,
            effective_from: "2026-11-16".to_string(),
        })
        .expect("user pricing override");

    let res4 = sync_catalog_and_rate_with_fetcher(&storage, true, &primary_endpoints, &fetcher)
        .await
        .expect("sync with locks");
    assert!(!res4.rate_updated);
    assert_eq!(res4.usd_to_cny_rate, "7.40");
    let catalog = storage.list_model_pricing().expect("catalog");
    let codex_entry = catalog
        .iter()
        .find(|p| p.model_pattern == "gpt-5-codex")
        .expect("codex");
    assert!(codex_entry.is_user_override);
    assert_eq!(codex_entry.input_per_m_micro_usd, 9_000_000);
}

#[test]
fn replays_phase2_five_providers_and_preserves_prefix_cache_and_routed_models() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let dev_id = storage.local_device().expect("device").device_id;
    let fx = fixtures_dir();

    // 1. Kimi Code
    let kimi = KimiCodeParser::new();
    let kimi_out = tail_file_incremental(
        &storage,
        &kimi,
        &fx.join("kimi_code").join("sess-kimi-001.jsonl"),
        &dev_id,
    )
    .expect("kimi tail");
    assert_eq!(kimi_out.events_inserted, 2);

    // 2. Workbuddy (multi-backend routed models)
    let wb = WorkbuddyParser::new();
    let wb_out = tail_file_incremental(
        &storage,
        &wb,
        &fx.join("workbuddy").join("sess-wb-001.jsonl"),
        &dev_id,
    )
    .expect("workbuddy tail");
    assert_eq!(wb_out.events_inserted, 2);

    // 3. DeepSeek Harness (Prefix Cache hit vs miss + reasoning)
    let dsh = DeepSeekHarnessParser::new();
    let dsh_out = tail_file_incremental(
        &storage,
        &dsh,
        &fx.join("deepseek_harness").join("dsh-001.jsonl"),
        &dev_id,
    )
    .expect("dsh tail");
    assert_eq!(dsh_out.events_inserted, 2);

    // 4. QCode (gateway multi-model)
    let qcode = QCodeParser::new();
    let qc_out = tail_file_incremental(
        &storage,
        &qcode,
        &fx.join("qcode").join("sess-qc-001.jsonl"),
        &dev_id,
    )
    .expect("qcode tail");
    assert_eq!(qc_out.events_inserted, 2);

    // 5. MiniMax Code (Anthropic-compatible usage)
    let mm = MiniMaxCodeParser::new();
    let mm_out = tail_file_incremental(
        &storage,
        &mm,
        &fx.join("minimax_code").join("sess-mm-001.jsonl"),
        &dev_id,
    )
    .expect("minimax tail");
    assert_eq!(mm_out.events_inserted, 1);

    let filter = AnalyticsFilter {
        start_ms: 0,
        end_ms: i64::MAX / 2,
        provider_id: None,
        device_id: None,
        tz_offset_minutes: 480,
        all_time: true,
    };
    let ov = storage
        .query_overview(&filter, 1_800_000_000_000)
        .expect("overview");
    assert_eq!(ov.total_requests, 9);

    // Verify Workbuddy routed model breakdown contains claude-sonnet-4-5 & deepseek-chat
    let wb_filter = AnalyticsFilter {
        provider_id: Some(provider_ids::WORKBUDDY.to_string()),
        ..filter.clone()
    };
    let wb_models = storage.query_models_pricing(&wb_filter).expect("wb models");
    assert!(wb_models.rows.iter().any(|m| m.model_id == "claude-sonnet-4-5"));
    assert!(wb_models.rows.iter().any(|m| m.model_id == "deepseek-chat"));

    // Verify DeepSeek Harness Prefix Cache separation: hit=8000+2500=10500, miss=2000+500=2500, reasoning=300
    let dsh_filter = AnalyticsFilter {
        provider_id: Some(provider_ids::DEEPSEEK_HARNESS.to_string()),
        ..filter.clone()
    };
    let dsh_models = storage.query_models_pricing(&dsh_filter).expect("dsh models");
    let ds_reasoner = dsh_models
        .rows
        .iter()
        .find(|m| m.model_id == "deepseek-reasoner")
        .expect("deepseek-reasoner row");
    assert_eq!(ds_reasoner.input_tokens, 2000);
    assert_eq!(ds_reasoner.cache_read_tokens, 8000);
    assert_eq!(ds_reasoner.reasoning_tokens, 300);
    assert_eq!(ds_reasoner.output_tokens, 500);

    // Re-running is idempotent
    let dsh_re = tail_file_incremental(
        &storage,
        &dsh,
        &fx.join("deepseek_harness").join("dsh-001.jsonl"),
        &dev_id,
    )
    .expect("dsh re-tail");
    assert_eq!(dsh_re.events_inserted, 0);
}

#[test]
fn custom_declarative_rules_and_phase2_otlp_ingest_cleanly() {
    let dir = tempdir().expect("tempdir");
    let log_file = dir.path().join("custom.ndjson");
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)
        .expect("open log");
    // First write incomplete trailing line (no newline)
    write!(
        f,
        r#"{{"ts":1763210000,"meta":{{"model":"custom-coder-v1"}},"tok":{{"in":120,"out":80,"cached":300}}}}"#
    )
    .expect("write partial");
    f.flush().expect("flush");

    let storage = Storage::open_in_memory().expect("in-memory db");
    for mut cfg in storage.list_provider_configs().expect("list configs") {
        cfg.enabled = false;
        storage.upsert_provider_config(&cfg).expect("disable default");
    }
    let rule = CustomProviderRule {
        rule_id: "local_gateway".to_string(),
        display_name: "My Local Gateway".to_string(),
        enabled: true,
        protocol_kind: CustomProtocolKind::DeclarativeJsonl,
        log_roots: vec![dir.path().to_string_lossy().to_string()],
        mapping_spec: DeclarativeMappingSpec {
            provider_id_override: None,
            file_extensions: vec!["ndjson".to_string()],
            timestamp_path: Some("/ts".to_string()),
            model_path: Some("/meta/model".to_string()),
            session_id_path: None,
            request_id_path: None,
            input_tokens_path: Some("/tok/in".to_string()),
            output_tokens_path: Some("/tok/out".to_string()),
            cache_read_tokens_path: Some("/tok/cached".to_string()),
            cache_write_tokens_path: None,
            reasoning_tokens_path: None,
            duration_ms_path: None,
            ttft_ms_path: None,
        },
        updated_at_ms: 1_763_210_000_000,
    };
    storage
        .upsert_custom_provider_rule(&rule)
        .expect("save rule");

    // Hermetic: no built-in parsers, so only the custom rule's temp directory is
    // scanned and real AI tool logs on the developer machine never leak in.
    let coordinator = CollectorCoordinator::with_parsers(storage.clone(), Vec::new());
    let rep1 = coordinator.scan_now().expect("scan partial");
    assert_eq!(rep1.events_inserted, 0);

    // Complete first line with newline + append second line
    writeln!(f).expect("newline");
    writeln!(
        f,
        r#"{{"ts":1763210005,"meta":{{"model":"custom-coder-v1"}},"tok":{{"in":200,"out":50,"cached":100}}}}"#
    )
    .expect("line 2");
    f.flush().expect("flush 2");

    let rep2 = coordinator.scan_now().expect("scan full");
    assert_eq!(rep2.events_inserted, 2);

    // Also verify Phase 2 OTLP system attribution
    let otlp_dsh = serde_json::json!({
        "resourceLogs": [{
            "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "deepseek-harness" } }] },
            "scopeLogs": [{
                "logRecords": [{
                    "timeUnixNano": "1763210010000000000",
                    "attributes": [
                        { "key": "event.name", "value": { "stringValue": "dsh.api_request" } },
                        { "key": "model", "value": { "stringValue": "deepseek-chat" } },
                        { "key": "input_tokens", "value": { "intValue": "500" } },
                        { "key": "output_tokens", "value": { "intValue": "150" } }
                    ]
                }]
            }]
        }]
    });
    let otlp_out = ingest_otlp_logs_payload(&storage, &otlp_dsh).expect("otlp dsh");
    assert_eq!(otlp_out.inserted, 1);

    let ov = storage
        .query_overview(
            &AnalyticsFilter {
                start_ms: 0,
                end_ms: i64::MAX / 2,
                provider_id: Some(provider_ids::DEEPSEEK_HARNESS.to_string()),
                device_id: None,
                tz_offset_minutes: 480,
                all_time: true,
            },
            1_800_000_000_000,
        )
        .expect("dsh otlp overview");
    assert_eq!(ov.total_tokens, 650);
}

struct MockAuthFetcher {
    responses: Mutex<HashMap<String, (u16, String)>>,
    calls: Mutex<Vec<(String, String)>>,
}

impl AuthHttpFetcher for MockAuthFetcher {
    fn fetch_bearer_get<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> tokvane_collectors::providers::official_api::BoxFuture<'a, Result<(u16, String), String>>
    {
        let u = url.to_string();
        let tok = bearer_token.to_string();
        Box::pin(async move {
            self.calls.lock().expect("lock").push((u.clone(), tok));
            let map = self.responses.lock().expect("lock");
            map.get(&u)
                .cloned()
                .ok_or_else(|| format!("unexpected mock url {u}"))
        })
    }
}

#[tokio::test]
async fn official_balance_api_parses_all_vendors_and_enforces_60s_cooldown() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let creds = MemoryCredentialStore::new();
    creds
        .set_api_key(provider_ids::KIMI_CODE, "sk-moonshot-test")
        .expect("set kimi");
    creds
        .set_api_key(provider_ids::DEEPSEEK_HARNESS, "sk-ds-test")
        .expect("set ds");
    creds
        .set_api_key(provider_ids::QCODE, "qot_qcode-test")
        .expect("set qcode");
    creds
        .set_api_key(provider_ids::MINIMAX_CODE, "sk-mm-test")
        .expect("set mm");

    let endpoints = BalanceApiEndpoints {
        moonshot_url: "https://api.moonshot.cn/v1/users/me/balance".to_string(),
        moonshot_global_url: "https://api.moonshot.ai/v1/users/me/balance".to_string(),
        kimi_coding_url: "https://api.kimi.com/coding/v1/usages".to_string(),
        deepseek_url: "https://api.deepseek.com/user/balance".to_string(),
        qcode_url: "https://api.qcode.cc/api/v1/usage".to_string(),
        minimax_url: "https://www.minimaxi.com/v1/token_plan/remains".to_string(),
    };

    let mut responses = HashMap::new();
    responses.insert(
        endpoints.moonshot_url.clone(),
        (
            200,
            serde_json::json!({
                "code": 0,
                "status": true,
                "data": {
                    "available_balance": 49.5,
                    "voucher_balance": 40.0,
                    "cash_balance": 9.5
                }
            })
            .to_string(),
        ),
    );
    responses.insert(
        endpoints.deepseek_url.clone(),
        (
            200,
            serde_json::json!({
                "is_available": true,
                "balance_infos": [{
                    "currency": "CNY",
                    "total_balance": "120.25",
                    "granted_balance": "20.25",
                    "topped_up_balance": "100.00"
                }]
            })
            .to_string(),
        ),
    );
    responses.insert(
        endpoints.qcode_url.clone(),
        (
            200,
            serde_json::json!({
                "data": {
                    "balance": 18.5,
                    "daily_used": 2.4,
                    "daily_limit": 10.0,
                    "currency": "USD"
                }
            })
            .to_string(),
        ),
    );
    responses.insert(
        endpoints.minimax_url.clone(),
        (
            200,
            serde_json::json!({
                "base_resp": { "status_code": 0, "status_msg": "success" },
                "model_remains": [{
                    "model_name": "MiniMax-M2.5",
                    "current_interval_total_count": 1000,
                    "current_interval_usage_count": 250,
                    "remains_time": 7200
                }]
            })
            .to_string(),
        ),
    );

    let fetcher = Arc::new(MockAuthFetcher {
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    });

    let now_ms = 1_763_300_000_000i64;
    let kimi_res = refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::KIMI_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect("kimi balance");
    assert!(!kimi_res.from_cache);
    assert_eq!(kimi_res.snapshot.currency, "CNY");
    assert_eq!(kimi_res.snapshot.total_balance_micro, Some(49_500_000));
    assert_eq!(kimi_res.snapshot.granted_balance_micro, Some(40_000_000));
    assert_eq!(kimi_res.snapshot.topped_up_balance_micro, Some(9_500_000));

    // Cooldown: calling again 10s later returns cached balance with 0 additional HTTP requests
    let calls_before = fetcher.calls.lock().expect("lock").len();
    let kimi_cached = refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::KIMI_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms + 10_000,
    )
    .await
    .expect("kimi cached");
    assert!(kimi_cached.from_cache);
    assert_eq!(kimi_cached.cooldown_remaining_secs, 50);
    assert_eq!(fetcher.calls.lock().expect("lock").len(), calls_before);

    let ds_res = refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::DEEPSEEK_HARNESS,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect("deepseek balance");
    assert_eq!(ds_res.snapshot.total_balance_micro, Some(120_250_000));

    let qc_res = refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::QCODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect("qcode balance");
    assert_eq!(qc_res.snapshot.daily_quota_used_micro, Some(2_400_000));
    assert_eq!(qc_res.snapshot.daily_quota_limit_micro, Some(10_000_000));

    let mm_res = refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::MINIMAX_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect("minimax remains");
    assert_eq!(mm_res.rate_limits_updated, 1);
    let obs = storage.list_observed_rate_limits().expect("rate limits");
    assert!(obs
        .iter()
        .any(|o| o.provider_id == provider_ids::MINIMAX_CODE && (o.used_percent - 25.0).abs() < 0.01));

    // Unsupported provider strictly rejected for compliance
    let err = refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::WORKBUDDY,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect_err("workbuddy must reject balance api");
    assert!(err.to_string().contains("Compliance") || err.to_string().contains("public REST"));

    assert_eq!(storage.list_provider_balances().expect("list balances").len(), 4);
}

#[derive(Default)]
struct MockPlaintextDeviceState {
    display_name: String,
    last_seq_ms: i64,
    generated_at_ms: i64,
    full_replace_seq_ms: i64,
    hourly: BTreeMap<(String, String, i64), (i64, serde_json::Value)>,
    deleted: BTreeMap<(String, String, i64), (i64, serde_json::Value)>,
    subs: serde_json::Value,
    payg: serde_json::Value,
}

#[derive(Default)]
struct MockWorkerTransportState {
    expected_token: String,
    legacy_worker: AtomicBool,
    next_seq: AtomicUsize,
    records: Mutex<Vec<(i64, String, serde_json::Value)>>,
    plaintext_devices: Mutex<BTreeMap<String, MockPlaintextDeviceState>>,
    raw_push_bodies: Mutex<Vec<String>>,
    /// Uploads that are stored but answered with HTTP 502, as if the answer got lost.
    lost_answers: AtomicUsize,
    /// Every event stream ends right after it opened.
    flapping_stream: AtomicBool,
    sse_txs: Mutex<Vec<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>>,
    /// Offers the live channel, like a current Worker.
    live_channel: AtomicBool,
    live_peers: Mutex<Vec<MockLivePeer>>,
    live_urls: Mutex<Vec<String>>,
    /// Every address that was contacted, with the token it received.
    contacts: Mutex<Vec<(String, String)>>,
    /// Attempts to open the live channel that are still answered with HTTP 503.
    refused_live: AtomicUsize,
    failing_pulls: AtomicBool,
    /// How long the answer to a pull takes after its content was read.
    pull_delay_secs: AtomicUsize,
    /// Every `usage` message devices sent over the live channel.
    live_usage: Mutex<Vec<String>>,
}

struct MockLivePeer {
    device_id: String,
    watching: bool,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl MockWorkerTransportState {
    fn record_contact(&self, url: &str, token: &str) {
        let host = reqwest::Url::parse(url).expect("url").host_str().expect("host").to_string();
        self.contacts.lock().expect("contacts").push((host, token.to_string()));
    }

    fn receive_live(&self, device_id: &str, text: &str) {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        let mut peers = self.live_peers.lock().expect("peers lock");
        if message["type"] == "usage" {
            self.live_usage.lock().expect("usage lock").push(text.to_string());
            let payload = &message["payload"];
            let frame = serde_json::json!({ "type": "usage", "item": {
                "mode": payload["mode"],
                "seq_ms": 1,
                "device_id": device_id,
                "envelope": payload["envelope"],
                "encrypted_envelope": payload["encrypted_envelope"],
            }});
            for peer in peers.iter().filter(|p| p.watching && p.device_id != device_id) {
                let _ = peer.tx.send(frame.to_string());
            }
        } else if message["type"] == "watch" {
            for peer in peers.iter_mut().filter(|p| p.device_id == device_id) {
                peer.watching = message["on"] == true;
            }
            for peer in peers.iter() {
                let count = peers
                    .iter()
                    .filter(|p| p.watching && p.device_id != peer.device_id)
                    .count();
                let frame = serde_json::json!({ "type": "viewers", "count": count });
                let _ = peer.tx.send(frame.to_string());
            }
        }
    }
}

struct MockWorkerTransport {
    state: Arc<MockWorkerTransportState>,
}

struct ChannelSseStream {
    rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
}

impl tokvane_collectors::SseByteStream for ChannelSseStream {
    fn next_chunk(
        &mut self,
    ) -> tokvane_collectors::SyncBoxFuture<'_, tokvane_collectors::CollectorResult<Option<Vec<u8>>>>
    {
        Box::pin(async move { Ok(self.rx.recv().await) })
    }
}

impl tokvane_collectors::SyncHttpTransport for MockWorkerTransport {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
        json_body: &'a str,
    ) -> tokvane_collectors::SyncBoxFuture<'a, tokvane_collectors::CollectorResult<(u16, String)>>
    {
        let body_text = json_body.to_string();
        self.state.record_contact(url, bearer_token);
        Box::pin(async move {
            if bearer_token.trim() != self.state.expected_token {
                return Ok((
                    401,
                    serde_json::json!({ "ok": false, "message": "Unauthorized" }).to_string(),
                ));
            }
            assert!(url.ends_with("/v1/sync/push"));
            // Lets paused test time advance even if uploads were to trigger each other forever.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;

            for forbidden in [
                "\"session_id\"",
                "\"file_path\"",
                "\"source_path\"",
                "\"project_label\"",
                "\"prompt\"",
                "\"messages\"",
            ] {
                assert!(
                    !body_text.contains(forbidden),
                    "Compliance violation: push payload contained {forbidden}: {body_text}"
                );
            }

            self.state
                .raw_push_bodies
                .lock()
                .expect("raw bodies lock")
                .push(body_text.clone());

            let parsed: serde_json::Value = serde_json::from_str(&body_text)?;
            let is_legacy = self.state.legacy_worker.load(Ordering::SeqCst);
            let seq = (self.state.next_seq.fetch_add(1, Ordering::SeqCst) as i64 + 1) * 1000;
            let mode = parsed
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("plaintext")
                .to_string();

            let device_id = if mode == "e2ee" {
                parsed["encrypted_envelope"]["device_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            } else {
                parsed["envelope"]["device_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            };

            if mode == "e2ee" {
                self.state
                    .plaintext_devices
                    .lock()
                    .expect("pt lock")
                    .remove(&device_id);

                let replace_device = !is_legacy
                    && parsed
                        .get("replace_device_rollups")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                let item = serde_json::json!({
                    "mode": "e2ee",
                    "seq_ms": seq,
                    "device_id": device_id,
                    "encrypted_envelope": parsed["encrypted_envelope"]
                });
                let mut records_guard = self.state.records.lock().expect("records lock");
                if replace_device {
                    records_guard.retain(|(_, dev, _)| dev != &device_id);
                }
                records_guard.push((seq, device_id.clone(), item));
            } else {
                self.state
                    .records
                    .lock()
                    .expect("records lock")
                    .retain(|(_, dev, item)| dev != &device_id || item["mode"] != "e2ee");
                let env = &parsed["envelope"];
                let replace_all = !is_legacy
                    && env
                        .get("replace_all_rollups")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                let display_name = env
                    .get("device_display_name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&device_id)
                    .to_string();

                {
                    let mut pt_guard = self.state.plaintext_devices.lock().expect("pt lock");
                    let dev = pt_guard.entry(device_id.clone()).or_default();
                    let values = |snapshots: &serde_json::Value| {
                        let mut snapshots = snapshots.clone();
                        for snapshot in snapshots.as_array_mut().into_iter().flatten() {
                            snapshot["updated_at_ms"] = serde_json::Value::Null;
                            snapshot["observed_at_ms"] = serde_json::Value::Null;
                        }
                        snapshots
                    };
                    let is_empty = |key: &str| env[key].as_array().is_none_or(Vec::is_empty);
                    if !is_legacy
                        && !replace_all
                        && parsed["refresh_snapshots"] != true
                        && is_empty("hourly_deltas")
                        && is_empty("deleted_hourly_buckets")
                        && values(&dev.subs) == values(&env["subscription_snapshots"])
                        && values(&dev.payg) == values(&env["payg_snapshots"])
                    {
                        let unchanged = serde_json::json!({
                            "ok": true, "server_seq_ms": dev.last_seq_ms, "mode": mode,
                            "rollup_replace_supported": true
                        });
                        return Ok((200, unchanged.to_string()));
                    }
                    dev.display_name = display_name;
                    dev.generated_at_ms = env["generated_at_ms"].as_i64().unwrap_or(0);
                    dev.last_seq_ms = seq;
                    if replace_all {
                        dev.full_replace_seq_ms = seq;
                        dev.hourly.clear();
                        dev.deleted.clear();
                    }

                    if let Some(deltas) = env.get("hourly_deltas").and_then(|v| v.as_array()) {
                        for delta in deltas {
                            let key = (
                                delta["provider_id"].as_str().unwrap_or_default().to_string(),
                                delta["model_id"].as_str().unwrap_or_default().to_string(),
                                delta["bucket_start_ms"].as_i64().unwrap_or(0),
                            );
                            dev.hourly.insert(key.clone(), (seq, delta.clone()));
                            if !replace_all && !is_legacy {
                                dev.deleted.remove(&key);
                            }
                        }
                    }

                    if !replace_all && !is_legacy {
                        if let Some(dels) =
                            env.get("deleted_hourly_buckets").and_then(|v| v.as_array())
                        {
                            for del in dels {
                                let key = (
                                    del["provider_id"].as_str().unwrap_or_default().to_string(),
                                    del["model_id"].as_str().unwrap_or_default().to_string(),
                                    del["bucket_start_ms"].as_i64().unwrap_or(0),
                                );
                                let deleted_at = del["deleted_at_ms"].as_i64().unwrap_or(0);
                                let should_delete = dev.hourly.get(&key).is_some_and(|(_, v)| {
                                    v["updated_at_ms"].as_i64().unwrap_or(0) <= deleted_at
                                });
                                if should_delete {
                                    dev.hourly.remove(&key);
                                }
                                let should_upsert_tomb =
                                    dev.deleted.get(&key).is_none_or(|(_, v)| {
                                        deleted_at >= v["deleted_at_ms"].as_i64().unwrap_or(0)
                                    });
                                if should_upsert_tomb {
                                    dev.deleted.insert(key, (seq, del.clone()));
                                }
                            }
                        }
                    }

                    dev.subs = env
                        .get("subscription_snapshots")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([]));
                    dev.payg = env
                        .get("payg_snapshots")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([]));
                }

                let marker = serde_json::json!({
                    "mode": "plaintext",
                    "seq_ms": seq,
                    "device_id": device_id,
                    "envelope": env
                });
                self.state
                    .records
                    .lock()
                    .expect("records lock")
                    .push((seq, device_id.clone(), marker));
            }

            let frame = format!(
                "event: sync_update\ndata: {{\"seq_ms\":{seq},\"device_id\":\"{device_id}\",\"mode\":\"{mode}\"}}\n\n"
            );
            self.state
                .sse_txs
                .lock()
                .expect("sse lock")
                .retain(|tx| tx.send(frame.clone().into_bytes()).is_ok());

            let live_frame = serde_json::json!({
                "type": "sync_update", "seq_ms": seq, "device_id": device_id, "mode": mode
            });
            for peer in self.state.live_peers.lock().expect("peers lock").iter() {
                let _ = peer.tx.send(live_frame.to_string());
            }

            let lost = self
                .state
                .lost_answers
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            if lost.is_ok() {
                return Ok((502, "bad gateway".to_string()));
            }

            let mut resp_obj = serde_json::json!({
                "ok": true,
                "server_seq_ms": seq,
                "mode": mode
            });
            if !is_legacy {
                resp_obj["rollup_replace_supported"] = serde_json::Value::Bool(true);
            }
            Ok((200, resp_obj.to_string()))
        })
    }

    fn get_with_bearer<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> tokvane_collectors::SyncBoxFuture<'a, tokvane_collectors::CollectorResult<(u16, String)>>
    {
        self.state.record_contact(url, bearer_token);
        Box::pin(async move {
            if bearer_token.trim() != self.state.expected_token {
                return Ok((
                    401,
                    serde_json::json!({ "ok": false, "message": "Unauthorized" }).to_string(),
                ));
            }
            if self.state.failing_pulls.load(Ordering::SeqCst) {
                return Ok((502, "bad gateway".to_string()));
            }
            let parsed_url = reqwest::Url::parse(url).expect("valid pull url");
            let params: HashMap<String, String> = parsed_url
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let since: i64 = params
                .get("since")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
                .max(0);
            let history_since: i64 = params
                .get("history_since")
                .and_then(|s| s.parse::<i64>().ok())
                .map(|h| h.max(0).min(since))
                .unwrap_or(since);
            let limit: usize = params
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .map(|n| n.clamp(1, 200))
                .unwrap_or(100);
            let exclude = params.get("exclude_device").map(String::as_str).unwrap_or("");
            let is_legacy = self.state.legacy_worker.load(Ordering::SeqCst);

            let mut max_seq = since;
            let mut items: Vec<serde_json::Value> = Vec::new();

            {
                let pt_guard = self.state.plaintext_devices.lock().expect("pt lock");
                for (dev_id, dev) in pt_guard.iter() {
                    if dev.last_seq_ms > max_seq {
                        max_seq = dev.last_seq_ms;
                    }
                    if dev.last_seq_ms <= since || dev_id == exclude {
                        continue;
                    }
                    let should_replace = !is_legacy && dev.full_replace_seq_ms > history_since;
                    let read_whole_history = should_replace || history_since == 0;
                    let mut hourly_deltas: Vec<serde_json::Value> = dev
                        .hourly
                        .values()
                        .filter(|(row_seq, _)| read_whole_history || *row_seq > history_since)
                        .map(|(_, val)| val.clone())
                        .collect();
                    hourly_deltas.sort_by_key(|v| v["bucket_start_ms"].as_i64().unwrap_or(0));
                    let deleted_buckets: Vec<serde_json::Value> = if should_replace || is_legacy {
                        Vec::new()
                    } else {
                        dev.deleted
                            .values()
                            .filter(|(row_seq, _)| *row_seq > history_since)
                            .map(|(_, val)| val.clone())
                            .collect()
                    };
                    let mut env_obj = serde_json::json!({
                        "schema_version": 1,
                        "device_id": dev_id,
                        "device_display_name": dev.display_name,
                        "generated_at_ms": dev.generated_at_ms,
                        "since_watermark_ms": history_since,
                        "hourly_deltas": hourly_deltas,
                        "subscription_snapshots": dev.subs,
                        "payg_snapshots": dev.payg,
                    });
                    if should_replace {
                        env_obj["replace_all_rollups"] = serde_json::Value::Bool(true);
                    }
                    if !deleted_buckets.is_empty() {
                        env_obj["deleted_hourly_buckets"] = serde_json::Value::Array(deleted_buckets);
                    }
                    items.push(serde_json::json!({
                        "mode": "plaintext",
                        "seq_ms": dev.last_seq_ms,
                        "device_id": dev_id,
                        "envelope": env_obj,
                    }));
                }
            }

            {
                let guard = self.state.records.lock().expect("records lock");
                if let Some(rec_max) = guard.iter().map(|(seq, _, _)| *seq).max() {
                    max_seq = max_seq.max(rec_max);
                }
                for (seq, dev_id, item) in guard.iter() {
                    if item["mode"].as_str() == Some("e2ee") && *seq > since && dev_id != exclude {
                        items.push(item.clone());
                    }
                }
            }

            items.sort_by_key(|v| v["seq_ms"].as_i64().unwrap_or(0));
            let has_more = items.len() > limit;
            if has_more {
                items.truncate(limit);
            }
            let next_since = if has_more {
                items
                    .last()
                    .and_then(|v| v["seq_ms"].as_i64())
                    .unwrap_or(since)
            } else {
                max_seq.max(since)
            };
            let delay = self.state.pull_delay_secs.load(Ordering::SeqCst) as u64;
            if delay > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
            }

            Ok((
                200,
                serde_json::json!({
                    "ok": true,
                    "server_seq_ms": max_seq,
                    "next_since_ms": next_since,
                    "has_more": has_more,
                    "items": items
                })
                .to_string(),
            ))
        })
    }

    fn open_sse_stream<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> tokvane_collectors::SyncBoxFuture<
        'a,
        tokvane_collectors::CollectorResult<(u16, Box<dyn tokvane_collectors::SseByteStream>)>,
    > {
        self.state.record_contact(url, bearer_token);
        Box::pin(async move {
            assert!(url.ends_with("/v1/sync/events"));
            if bearer_token.trim() != self.state.expected_token {
                let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
                return Ok((
                    401,
                    Box::new(ChannelSseStream { rx }) as Box<dyn tokvane_collectors::SseByteStream>,
                ));
            }
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let _ = tx.send(b": connected\n\n".to_vec());
            if !self.state.flapping_stream.load(Ordering::SeqCst) {
                self.state.sse_txs.lock().expect("sse lock").push(tx);
            }
            Ok((
                200,
                Box::new(ChannelSseStream { rx }) as Box<dyn tokvane_collectors::SseByteStream>,
            ))
        })
    }

    fn open_live<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> tokvane_collectors::SyncBoxFuture<
        'a,
        tokvane_collectors::CollectorResult<(u16, Option<tokvane_collectors::LiveConnection>)>,
    > {
        self.state.record_contact(url, bearer_token);
        Box::pin(async move {
            if !self.state.live_channel.load(Ordering::SeqCst) {
                return Ok((404, None));
            }
            if bearer_token != self.state.expected_token {
                return Ok((401, None));
            }
            let refused = self
                .state
                .refused_live
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            if refused.is_ok() {
                return Ok((503, None));
            }
            let (_, device_id) = url.split_once("/v1/sync/live?device_id=").expect("live url");
            let device_id = device_id.to_string();
            self.state.live_urls.lock().expect("urls lock").push(url.to_string());
            let (outgoing, mut from_client) = tokio::sync::mpsc::unbounded_channel::<String>();
            let (tx, incoming) = tokio::sync::mpsc::unbounded_channel();
            self.state.live_peers.lock().expect("peers lock").push(MockLivePeer {
                device_id: device_id.clone(),
                watching: false,
                tx: tx.clone(),
            });
            let state = Arc::clone(&self.state);
            tokio::spawn(async move {
                while let Some(text) = from_client.recv().await {
                    if text == "ping" {
                        let _ = tx.send("pong".to_string());
                    } else {
                        state.receive_live(&device_id, &text);
                    }
                }
            });
            Ok((101, Some(tokvane_collectors::LiveConnection { outgoing, incoming })))
        })
    }
}

fn seed_device_usage_event(storage: &Storage, seed_id: &str, input_tokens: i64, ts_ms: i64) {
    let dev = storage.local_device().expect("local device");
    let ev = tokvane_core::domain::NormalizedUsageEvent {
        event_id: seed_id.to_string(),
        device_id: dev.device_id,
        provider_id: provider_ids::CLAUDE_CODE.to_string(),
        session_id: "secret-session-should-never-sync".to_string(),
        project_label: "private-secret-project".to_string(),
        model_id: "claude-sonnet-4-5".to_string(),
        timestamp_ms: ts_ms,
        input_tokens,
        output_tokens: 400,
        cache_read_tokens: 150,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        observable_only: false,
        duration_ms: Some(1_500),
        ttft_ms: Some(250),
        output_tps: Some(80.0),
        estimated_cost_micro_usd: 0,
        cache_saved_micro_usd: 0,
    };
    storage
        .ingest_events_with_cursor(&[ev], None, &[])
        .expect("insert usage");
}

#[tokio::test]
async fn cloud_sync_client_supports_plaintext_e2ee_and_realtime_sse() {
    use tokvane_collectors::{
        run_sync_cycle_with_transport, set_sync_credentials, SyncClientHandle, SyncHttpTransport,
    };
    use tokvane_core::analytics::AnalyticsFilter;
    use tokvane_core::domain::{QuotaUnit, SubscriptionPlan, SubscriptionWindowRule};

    let worker_url = "https://sync.example.workers.dev";
    let hub_state = Arc::new(MockWorkerTransportState {
        expected_token: "sync-test-secret".to_string(),
        ..Default::default()
    });
    let transport: Arc<dyn SyncHttpTransport> = Arc::new(MockWorkerTransport {
        state: Arc::clone(&hub_state),
    });
    let now_ms = chrono::Utc::now().timestamp_millis();

    // 1. Plaintext sync from Device A -> Device B (verifying desensitization + remote sub snapshots)
    let storage_a = Storage::open_in_memory().expect("db a");
    storage_a
        .update_preferences(&{
            let mut p = storage_a.get_preferences().expect("prefs a");
            p.device_display_name = "Workstation A".to_string();
            p
        })
        .expect("save prefs a");
    seed_device_usage_event(&storage_a, "ev-a-1", 2_500, now_ms - 60_000);
    storage_a
        .upsert_subscription_plan(&SubscriptionPlan {
            plan_id: "plan-a-claude".to_string(),
            provider_id: provider_ids::CLAUDE_CODE.to_string(),
            plan_name: "Claude Pro A".to_string(),
            enabled: true,
            monthly_fee_micro_usd: 20_000_000,
            is_user_configured: true,
            auto_source: None,
            updated_at_ms: now_ms,
            windows: vec![SubscriptionWindowRule {
                window_id: "5h".to_string(),
                label: "5h Rolling".to_string(),
                duration_hours: 5,
                rolling: true,
                unit: QuotaUnit::Tokens,
                limit_value: 100_000,
                warning_percent: 80,
                critical_percent: 95,
            }],
        })
        .expect("upsert plan a");
    storage_a
        .upsert_observed_rate_limits(&[tokvane_core::domain::ObservedRateLimitWindow {
            provider_id: provider_ids::CLAUDE_CODE.to_string(),
            window_name: "5h".to_string(),
            used_percent: 32.0,
            window_minutes: Some(300),
            resets_at_ms: Some(now_ms + 3_600_000),
            observed_at_ms: now_ms,
            source: Some("official_api".to_string()),
            plan_hint: Some("pro".to_string()),
            account_key: None,
        }])
        .expect("upsert authoritative observed snapshot");

    let creds_a = MemoryCredentialStore::new();
    set_sync_credentials(&creds_a, Some("sync-test-secret"), None).expect("creds a");
    storage_a
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("sync cfg a");

    let push_a = run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), true)
        .await
        .expect("device A push");
    assert_eq!(push_a.pushed_hourly_deltas, 1);
    assert_eq!(push_a.pushed_subscriptions, 1);

    // Device B pulls in plaintext mode
    let storage_b = Storage::open_in_memory().expect("db b");
    let creds_b = MemoryCredentialStore::new();
    set_sync_credentials(&creds_b, Some("sync-test-secret"), None).expect("creds b");
    storage_b
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("sync cfg b");

    let pull_b = run_sync_cycle_with_transport(&storage_b, &creds_b, transport.as_ref(), false)
        .await
        .expect("device B pull");
    assert_eq!(pull_b.pulled_items, 1);
    assert_eq!(pull_b.applied_hourly_buckets, 1);
    assert_eq!(pull_b.applied_subscriptions, 1);
    assert_eq!(storage_b.list_devices().expect("devices in b").len(), 2);
    assert_eq!(
        storage_b
            .list_remote_subscription_snapshots()
            .expect("remote subs")
            .len(),
        1
    );

    let overview_b = storage_b
        .query_overview(
            &AnalyticsFilter {
                start_ms: now_ms - 86_400_000,
                end_ms: now_ms + 60_000,
                provider_id: None,
                device_id: None,
                tz_offset_minutes: 0,
                all_time: false,
            },
            now_ms,
        )
        .expect("overview b");
    assert_eq!(overview_b.total_tokens, 3_050);

    // Confirm sensitive secrets never appeared in pushed JSON payloads
    {
        let raw_bodies = hub_state.raw_push_bodies.lock().expect("raw bodies");
        assert!(!raw_bodies.is_empty());
        for body in raw_bodies.iter() {
            assert!(!body.contains("secret-session-should-never-sync"));
            assert!(!body.contains("private-secret-project"));
        }
    }

    // 2. E2EE mode sync + wrong passphrase detection (isolated encrypted hub)
    let e2ee_hub_state = Arc::new(MockWorkerTransportState {
        expected_token: "sync-test-secret".to_string(),
        ..Default::default()
    });
    let e2ee_transport: Arc<dyn SyncHttpTransport> = Arc::new(MockWorkerTransport {
        state: Arc::clone(&e2ee_hub_state),
    });
    let storage_e1 = Storage::open_in_memory().expect("db e1");
    seed_device_usage_event(&storage_e1, "ev-e1", 5_000, now_ms - 30_000);
    let creds_e1 = MemoryCredentialStore::new();
    set_sync_credentials(&creds_e1, Some("sync-test-secret"), Some("correct-pass-99"))
        .expect("creds e1");
    storage_e1
        .update_sync_config_state(true, Some(worker_url), true, None)
        .expect("sync cfg e1");
    run_sync_cycle_with_transport(&storage_e1, &creds_e1, e2ee_transport.as_ref(), true)
        .await
        .expect("device e1 push e2ee");

    let storage_e2 = Storage::open_in_memory().expect("db e2");
    let creds_e2 = MemoryCredentialStore::new();
    set_sync_credentials(&creds_e2, Some("sync-test-secret"), Some("correct-pass-99"))
        .expect("creds e2");
    storage_e2
        .update_sync_config_state(true, Some(worker_url), true, None)
        .expect("sync cfg e2");
    let pull_e2 =
        run_sync_cycle_with_transport(&storage_e2, &creds_e2, e2ee_transport.as_ref(), false)
            .await
            .expect("device e2 pull e2ee");
    assert!(pull_e2.applied_hourly_buckets >= 1);

    let storage_wrong = Storage::open_in_memory().expect("db wrong");
    let creds_wrong = MemoryCredentialStore::new();
    set_sync_credentials(&creds_wrong, Some("sync-test-secret"), Some("wrong-pass"))
        .expect("creds wrong");
    storage_wrong
        .update_sync_config_state(true, Some(worker_url), true, None)
        .expect("sync cfg wrong");
    let err = run_sync_cycle_with_transport(
        &storage_wrong,
        &creds_wrong,
        e2ee_transport.as_ref(),
        false,
    )
    .await
    .expect_err("wrong passphrase must fail");
    assert!(
        err.to_string().contains("E2EE") || err.to_string().contains("passphrase"),
        "unexpected error: {err}"
    );
    assert!(storage_wrong
        .get_sync_config_state()
        .expect("cfg wrong")
        .last_sync_error
        .is_some());

    // 3. Real-time SSE sync_update triggers background SyncClientHandle pull
    let storage_sse = Storage::open_in_memory().expect("db sse");
    let creds_sse = Arc::new(MemoryCredentialStore::new());
    set_sync_credentials(creds_sse.as_ref(), Some("sync-test-secret"), Some("correct-pass-99"))
        .expect("creds sse");
    let current_max_seq = {
        let g = hub_state.records.lock().expect("lock");
        g.iter().map(|(seq, _, _)| *seq).max().unwrap_or(0)
    };
    storage_sse
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("sync cfg sse");
    storage_sse
        .record_sync_pull_success(current_max_seq, now_ms)
        .expect("advance watermark");

    let sse_handle = SyncClientHandle::with_transport(
        storage_sse.clone(),
        creds_sse,
        Arc::clone(&transport),
    );
    let applied_notify = Arc::new(tokio::sync::Notify::new());
    let applied_notify_cb = Arc::clone(&applied_notify);
    sse_handle.start_background(move |report| {
        if report.applied_hourly_buckets > 0 {
            applied_notify_cb.notify_one();
        }
    });

    // Wait briefly until SSE stream opens, then Device A pushes ev-a-2 causing SSE push frame
    for _ in 0..30 {
        if sse_handle.is_sse_connected() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(sse_handle.is_sse_connected());

    seed_device_usage_event(&storage_a, "ev-a-2", 900, now_ms - 10_000);
    run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), true)
        .await
        .expect("push ev-a-2");

    tokio::time::timeout(std::time::Duration::from_secs(5), applied_notify.notified())
        .await
        .expect("SSE sync_update must trigger remote pull within 5s");

    sse_handle.shutdown();

    // 4. Multi-run pagination across Desktop's 10-page cap (`10 * 100 = 1,000` encrypted items)
    //    must persist `pull_history_since_ms = Some(0)` so Run 2 (Page 11) passes `history_since=0`
    //    and rehydrates plaintext `Mac`'s full `[10, 2]` history without rewinding to 0.
    {
        use tokvane_core::domain::{SyncEnvelopeV1, SyncHourlyDelta};
        use tokvane_core::sync_crypto::encrypt_sync_envelope_v1;

        let cap_hub_state = Arc::new(MockWorkerTransportState {
            expected_token: "sync-test-secret".to_string(),
            ..Default::default()
        });
        let cap_transport: Arc<dyn SyncHttpTransport> = Arc::new(MockWorkerTransport {
            state: Arc::clone(&cap_hub_state),
        });
        let bucket_1 = (now_ms / 3_600_000) * 3_600_000 - 7_200_000;
        let bucket_2 = bucket_1 + 3_600_000;
        let make_delta = |bucket_ms: i64, reqs: i64, updated_ms: i64| SyncHourlyDelta {
            provider_id: "antigravity".to_string(),
            model_id: "gemini-4-neon".to_string(),
            bucket_start_ms: bucket_ms,
            request_count: reqs,
            observable_step_count: 0,
            input_tokens: reqs * 1_000,
            output_tokens: reqs * 100,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            estimated_cost_micro_usd: reqs * 4_500,
            cache_saved_micro_usd: 0,
            total_duration_ms: reqs * 100,
            tps_sample_count: reqs,
            tps_sum: reqs as f64 * 80.0,
            max_output_tps: 80.0,
            updated_at_ms: updated_ms,
        };

        // Step A: Plaintext Mac pushes full baseline of `10` in `bucket_1`.
        let mac_full = serde_json::json!({
            "mode": "plaintext",
            "envelope": SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "mac-plain".to_string(),
                device_display_name: "MacPlain".to_string(),
                generated_at_ms: bucket_1 + 1_000,
                since_watermark_ms: 0,
                hourly_deltas: vec![make_delta(bucket_1, 10, bucket_1 + 500)],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: true,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            },
            "replace_device_rollups": false,
            "refresh_snapshots": true,
        });
        cap_transport
            .post_json(
                &format!("{worker_url}/v1/sync/push"),
                "sync-test-secret",
                &mac_full.to_string(),
            )
            .await
            .expect("push mac full");

        // Step B: Two encrypted peers push 500 envelopes each (`1,000` E2EE items total).
        let pass = "cap-pass-123";
        let salt = "0123456789abcdef0123456789abcdef";
        let empty_enc_1 = encrypt_sync_envelope_v1(
            &SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "enc-peer-1".to_string(),
                device_display_name: "EncPeer1".to_string(),
                generated_at_ms: bucket_1 + 2_000,
                since_watermark_ms: 100,
                hourly_deltas: Vec::new(),
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            },
            pass,
            Some(salt),
            1,
        )
        .expect("encrypt peer 1");
        let empty_enc_2 = encrypt_sync_envelope_v1(
            &SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "enc-peer-2".to_string(),
                device_display_name: "EncPeer2".to_string(),
                generated_at_ms: bucket_1 + 2_000,
                since_watermark_ms: 100,
                hourly_deltas: Vec::new(),
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            },
            pass,
            Some(salt),
            1,
        )
        .expect("encrypt peer 2");
        for peer_enc in [&empty_enc_1, &empty_enc_2] {
            let body = serde_json::json!({
                "mode": "e2ee",
                "encrypted_envelope": peer_enc,
                "replace_device_rollups": false,
                "refresh_snapshots": false,
            })
            .to_string();
            for _ in 0..500 {
                cap_transport
                    .post_json(&format!("{worker_url}/v1/sync/push"), "sync-test-secret", &body)
                    .await
                    .expect("push e2ee filler");
            }
        }

        // Step C: Plaintext Mac pushes an incremental `2` in `bucket_2` (`last_seq_ms` is now after all 1,000 E2EE items).
        let mac_inc = serde_json::json!({
            "mode": "plaintext",
            "envelope": SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "mac-plain".to_string(),
                device_display_name: "MacPlain".to_string(),
                generated_at_ms: bucket_2 + 1_000,
                since_watermark_ms: bucket_1 + 1_000,
                hourly_deltas: vec![make_delta(bucket_2, 2, bucket_2 + 500)],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: Vec::new(),
            },
            "replace_device_rollups": false,
            "refresh_snapshots": false,
        });
        cap_transport
            .post_json(
                &format!("{worker_url}/v1/sync/push"),
                "sync-test-secret",
                &mac_inc.to_string(),
            )
            .await
            .expect("push mac inc");

        // Viewer starts with `mac-plain` pending v26 rehydration at `last_pull_watermark_ms = 0`.
        let viewer_db = tempfile::tempdir().expect("tempdir");
        let viewer = Storage::open_file(&viewer_db.path().join("viewer.db")).expect("viewer db");
        let viewer_creds = MemoryCredentialStore::new();
        set_sync_credentials(&viewer_creds, Some("sync-test-secret"), Some(pass))
            .expect("viewer creds");
        viewer
            .update_sync_config_state(true, Some(worker_url), false, None)
            .expect("viewer cfg");
        {
            let raw_conn = rusqlite::Connection::open(viewer_db.path().join("viewer.db"))
                .expect("raw viewer conn");
            raw_conn
                .execute(
                    "INSERT INTO devices (device_id, device_name, platform, created_at_ms) VALUES ('mac-plain', 'MacPlain', 'remote', ?1)",
                    rusqlite::params![bucket_1],
                )
                .expect("seed remote mac-plain");
            raw_conn
                .execute(
                    "INSERT INTO remote_devices_pending_rehydration (device_id, deferred_pull) VALUES ('mac-plain', 0)",
                    [],
                )
                .expect("seed pending mac-plain");
        }

        // Run 1 consumes 10 * 100 = 1,000 encrypted items and stops at Desktop's 10-page cap.
        let run1 =
            run_sync_cycle_with_transport(&viewer, &viewer_creds, cap_transport.as_ref(), false)
                .await
                .expect("run 1");
        assert_eq!(run1.pulled_items, 1_000);
        let cfg_after_run1 = viewer.get_sync_config_state().expect("cfg after run 1");
        assert!(cfg_after_run1.last_pull_watermark_ms > 0);
        assert_eq!(
            cfg_after_run1.pull_history_since_ms,
            Some(0),
            "unfinished 10-page walk must persist pull_history_since_ms = Some(0)"
        );

        // Run 2 (Page 11) must send `history_since=0`, receive `[10, 2]`, rehydrate `mac-plain`,
        // advance watermark past `mac-plain`, and clear `pull_history_since_ms` without rewinding!
        let run2 =
            run_sync_cycle_with_transport(&viewer, &viewer_creds, cap_transport.as_ref(), false)
                .await
                .expect("run 2");
        assert_eq!(run2.pulled_items, 1);
        assert_eq!(run2.applied_hourly_buckets, 2);
        let cfg_after_run2 = viewer.get_sync_config_state().expect("cfg after run 2");
        assert!(cfg_after_run2.last_pull_watermark_ms > cfg_after_run1.last_pull_watermark_ms);
        assert_eq!(cfg_after_run2.pull_history_since_ms, None);

        let raw_conn =
            rusqlite::Connection::open(viewer_db.path().join("viewer.db")).expect("verify conn");
        let mac_buckets: Vec<i64> = raw_conn
            .prepare("SELECT request_count FROM usage_hourly_rollups WHERE device_id = 'mac-plain' ORDER BY bucket_start_ms ASC")
            .expect("prep")
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("collect");
        assert_eq!(mac_buckets, vec![10, 2]);
        let pending_left: i64 = raw_conn
            .query_row("SELECT COUNT(*) FROM remote_devices_pending_rehydration", [], |r| r.get(0))
            .expect("pending count");
        assert_eq!(pending_left, 0);
    }
}

fn observe_quota(storage: &Storage, used_percent: f64, resets_at_ms: i64, observed_at_ms: i64) {
    storage
        .upsert_observed_rate_limits(&[tokvane_core::domain::ObservedRateLimitWindow {
            provider_id: provider_ids::CLAUDE_CODE.to_string(),
            window_name: "5h".to_string(),
            used_percent,
            window_minutes: Some(300),
            resets_at_ms: Some(resets_at_ms),
            observed_at_ms,
            source: Some("official_api".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("quota reading");
}

/// A desktop with one official quota reading, running its background sync against `hub`.
fn start_syncing_desktop(
    hub: &Arc<MockWorkerTransportState>,
) -> (Storage, tokvane_collectors::SyncClientHandle) {
    start_syncing_desktop_with(hub, None)
}

fn start_syncing_desktop_with(
    hub: &Arc<MockWorkerTransportState>,
    passphrase: Option<&str>,
) -> (Storage, tokvane_collectors::SyncClientHandle) {
    let storage = Storage::open_in_memory().expect("db");
    let now_ms = chrono::Utc::now().timestamp_millis();
    observe_quota(&storage, 32.0, now_ms + 3_600_000, now_ms);
    let creds = Arc::new(MemoryCredentialStore::new());
    tokvane_collectors::set_sync_credentials(creds.as_ref(), Some(&hub.expected_token), passphrase)
        .expect("creds");
    storage
        .update_sync_config_state(
            true,
            Some("https://sync.example.workers.dev"),
            passphrase.is_some(),
            None,
        )
        .expect("sync cfg");
    let client = tokvane_collectors::SyncClientHandle::with_transport(
        storage.clone(),
        creds,
        Arc::new(MockWorkerTransport {
            state: Arc::clone(hub),
        }),
    );
    client.start_background(|_| {});
    (storage, client)
}

#[tokio::test(start_paused = true)]
async fn desktops_do_not_answer_each_others_uploads() {
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "loop-secret".to_string(),
        ..Default::default()
    });
    let uploads = || hub.raw_push_bodies.lock().expect("raw bodies").len();
    let ten_minutes = std::time::Duration::from_secs(600);
    let (storage_a, client_a) = start_syncing_desktop(&hub);
    let (storage_b, client_b) = start_syncing_desktop(&hub);

    // Each uploads once; the event stream reconnects many times meanwhile without more uploads.
    tokio::time::sleep(ten_minutes).await;
    assert_eq!(uploads(), 2);

    let now_ms = chrono::Utc::now().timestamp_millis();
    seed_device_usage_event(&storage_a, "ev-loop", 2_000, now_ms - 1_000);
    client_a.notify_local_change();
    tokio::time::sleep(ten_minutes).await;
    assert_eq!(uploads(), 3, "one change must cause exactly one upload");
    assert_eq!(
        storage_b.list_remote_subscription_snapshots().expect("subs")[0].used_percent,
        32.0
    );
    let device_a = storage_a.local_device().expect("device a").device_id;
    assert!(storage_b
        .list_devices()
        .expect("devices")
        .iter()
        .any(|d| d.device_id == device_a));

    // A wake-up without any change uploads nothing.
    client_a.notify_local_change();
    tokio::time::sleep(ten_minutes).await;
    assert_eq!(uploads(), 3);

    client_a.shutdown();
    client_b.shutdown();
}

#[tokio::test(start_paused = true)]
async fn automatic_uploads_are_a_minute_apart_while_manual_sync_is_immediate() {
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "pace-secret".to_string(),
        ..Default::default()
    });
    let uploads = || hub.raw_push_bodies.lock().expect("raw bodies").len();
    let seconds = std::time::Duration::from_secs;
    let (storage, client) = start_syncing_desktop(&hub);
    tokio::time::sleep(seconds(120)).await;
    assert_eq!(uploads(), 1);

    // Busy for ten minutes: a change every five seconds.
    let now_ms = chrono::Utc::now().timestamp_millis();
    for i in 0..120 {
        seed_device_usage_event(&storage, &format!("ev-{i}"), 100, now_ms - 1_000);
        client.notify_local_change();
        tokio::time::sleep(seconds(5)).await;
    }
    let busy = uploads() - 1;
    assert!((9..=11).contains(&busy), "{busy} uploads in ten minutes");

    // Nothing is lost: the last changes follow once the minute is over.
    tokio::time::sleep(seconds(120)).await;
    let last: serde_json::Value =
        serde_json::from_str(hub.raw_push_bodies.lock().expect("raw").last().expect("push"))
            .expect("json");
    let requests: i64 = last["envelope"]["hourly_deltas"]
        .as_array()
        .expect("deltas")
        .iter()
        .filter_map(|d| d["request_count"].as_i64())
        .sum();
    assert!(requests >= 120, "{requests} of 120 requests uploaded");

    // Two manual syncs and a rename right after each other all go out at once.
    let before = uploads();
    client.trigger_now().await.expect("manual sync");
    client.trigger_now().await.expect("manual sync");
    assert_eq!(uploads(), before + 2);
    client.notify_force_push();
    tokio::time::sleep(seconds(5)).await;
    assert_eq!(uploads(), before + 3);

    client.shutdown();
}

#[tokio::test(start_paused = true)]
async fn uploads_survive_a_stream_that_keeps_dropping_and_constant_changes() {
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "flap-secret".to_string(),
        flapping_stream: AtomicBool::new(true),
        ..Default::default()
    });
    let uploads = || hub.raw_push_bodies.lock().expect("raw bodies").len();
    let (storage, client) = start_syncing_desktop(&hub);
    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    assert_eq!(uploads(), 1);

    // Notified more often than the debounce window, without a pause.
    for _ in 0..600 {
        client.notify_local_change();
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    assert_eq!(uploads(), 1, "nothing changed");
    let now_ms = chrono::Utc::now().timestamp_millis();
    seed_device_usage_event(&storage, "ev-flap", 100, now_ms - 1_000);
    for _ in 0..120 {
        client.notify_local_change();
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    assert_eq!(uploads(), 2);
    client.shutdown();
}

#[tokio::test(start_paused = true)]
async fn an_upload_whose_answer_got_lost_is_repeated() {
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "lost-secret".to_string(),
        ..Default::default()
    });
    let uploaded_percent = || {
        let bodies = hub.raw_push_bodies.lock().expect("raw bodies");
        let body: serde_json::Value =
            serde_json::from_str(bodies.last().expect("upload")).expect("json");
        let percent = body["envelope"]["subscription_snapshots"][0]["used_percent"].as_f64();
        (bodies.len(), percent)
    };
    let seconds = std::time::Duration::from_secs;
    let (storage, client) = start_syncing_desktop(&hub);
    let reset = chrono::Utc::now().timestamp_millis() + 3_600_000;
    observe_quota(&storage, 32.0, reset, reset - 3_600_000);
    tokio::time::sleep(seconds(120)).await;
    assert_eq!(uploaded_percent(), (1, Some(32.0)));

    // The Worker stores 40 % but its answer is lost; meanwhile the value is back at 32 %.
    hub.lost_answers.store(1, Ordering::SeqCst);
    observe_quota(&storage, 40.0, reset, reset - 3_599_000);
    client.notify_local_change();
    tokio::time::sleep(seconds(10)).await;
    assert_eq!(uploaded_percent(), (2, Some(40.0)));
    let error = || storage.get_sync_config_state().expect("cfg").last_sync_error;
    assert!(error().is_some());
    observe_quota(&storage, 32.0, reset, reset - 3_598_000);

    // Retried without any further change, and only once.
    tokio::time::sleep(seconds(600)).await;
    assert_eq!(uploaded_percent(), (3, Some(32.0)));
    assert_eq!(error(), None);
    client.shutdown();
}

#[tokio::test(start_paused = true)]
async fn a_new_reading_time_alone_is_uploaded_rarely() {
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "time-secret".to_string(),
        ..Default::default()
    });
    let uploads = || hub.raw_push_bodies.lock().expect("raw bodies").len();
    let (storage, client) = start_syncing_desktop(&hub);
    let observed = chrono::Utc::now().timestamp_millis();
    let reset = observed + 3_600_000;
    observe_quota(&storage, 32.0, reset, observed);
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    assert_eq!(uploads(), 1);

    // One hour of readings a minute apart that all show the same value.
    for i in 1..=60 {
        observe_quota(&storage, 32.0, reset, observed + i);
        client.notify_local_change();
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
    assert!((4..=5).contains(&uploads()), "{} uploads", uploads());
    client.shutdown();
}

#[tokio::test]
async fn switching_encryption_uploads_the_whole_history_again() {
    use tokvane_collectors::{
        run_sync_cycle_with_transport, save_sync_connection, set_sync_credentials, SyncConnection,
        SyncHttpTransport,
    };

    let url = Some("https://sync.example.workers.dev");
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "mode-secret".to_string(),
        ..Default::default()
    });
    let transport: Arc<dyn SyncHttpTransport> = Arc::new(MockWorkerTransport {
        state: Arc::clone(&hub),
    });
    let storage = Storage::open_in_memory().expect("db");
    let now_ms = chrono::Utc::now().timestamp_millis();
    seed_device_usage_event(&storage, "ev-mode", 1_000, now_ms - 60_000);
    let creds = MemoryCredentialStore::new();

    let steps = [(false, "first"), (true, "first"), (true, "second"), (false, "second")];
    for (encrypted, passphrase) in steps {
        let connection = SyncConnection {
            enabled: true,
            worker_url: url.map(ToString::to_string),
            bearer_token: Some("mode-secret".to_string()),
            e2ee_enabled: encrypted,
            e2ee_passphrase: Some(passphrase.to_string()),
        };
        save_sync_connection(&storage, &creds, &connection).expect("save");
        run_sync_cycle_with_transport(&storage, &creds, transport.as_ref(), false)
            .await
            .expect("push");

        // A device that joins now gets everything.
        let joining = Storage::open_in_memory().expect("joining db");
        let joining_creds = MemoryCredentialStore::new();
        set_sync_credentials(&joining_creds, Some("mode-secret"), Some(passphrase))
            .expect("joining creds");
        joining
            .update_sync_config_state(true, url, encrypted, None)
            .expect("joining cfg");
        let report = run_sync_cycle_with_transport(
            &joining,
            &joining_creds,
            transport.as_ref(),
            false,
        )
        .await
        .unwrap_or_else(|e| panic!("encrypted={encrypted} {passphrase}: {e}"));
        assert_eq!(report.applied_hourly_buckets, 1, "encrypted={encrypted} {passphrase}");
        let joined_id = joining.local_device().expect("device").device_id;
        hub.plaintext_devices.lock().expect("pt").remove(&joined_id);
        hub.records.lock().expect("records").retain(|(_, id, _)| *id != joined_id);
    }
}

#[tokio::test]
async fn cloud_sync_pushes_payg_only_updates_when_watermark_nonzero() {
    use tokvane_collectors::{
        run_sync_cycle_with_transport, set_sync_credentials, SyncHttpTransport,
    };
    use tokvane_core::domain::PaygAccount;

    let worker_url = "https://sync.example.workers.dev";
    let hub_state = Arc::new(MockWorkerTransportState {
        expected_token: "sync-payg-secret".to_string(),
        ..Default::default()
    });
    let transport: Arc<dyn SyncHttpTransport> = Arc::new(MockWorkerTransport {
        state: Arc::clone(&hub_state),
    });
    let now_ms = chrono::Utc::now().timestamp_millis();

    let storage_a = Storage::open_in_memory().expect("db a");
    let creds_a = MemoryCredentialStore::new();
    set_sync_credentials(&creds_a, Some("sync-payg-secret"), None).expect("creds a");
    storage_a
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("sync cfg a");
    // Simulate an already-synced device whose watermark is non-zero.
    storage_a
        .record_sync_push_success(now_ms - 60_000, now_ms - 60_000)
        .expect("advance push watermark");

    // Add only a PAYG account (no new hourly deltas or subscription snapshots).
    storage_a
        .upsert_payg_account(&PaygAccount {
            account_id: "payg_ds_only".to_string(),
            provider_id: provider_ids::DEEPSEEK_HARNESS.to_string(),
            account_name: "DeepSeek PAYG".to_string(),
            enabled: true,
            manual_balance_micro_usd: Some(25_000_000),
            balance_anchor_ms: Some(now_ms),
            monthly_budget_micro_usd: Some(50_000_000),
            is_auto: false,
            updated_at_ms: now_ms,
        })
        .expect("upsert payg");

    let push_report = run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), false)
        .await
        .expect("payg-only push");
    assert!(push_report.server_seq_ms.is_some());

    let storage_b = Storage::open_in_memory().expect("db b");
    let creds_b = MemoryCredentialStore::new();
    set_sync_credentials(&creds_b, Some("sync-payg-secret"), None).expect("creds b");
    storage_b
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("sync cfg b");

    let _pull = run_sync_cycle_with_transport(&storage_b, &creds_b, transport.as_ref(), false)
        .await
        .expect("device b pull");
    let remote_payg = storage_b
        .list_remote_payg_snapshots()
        .expect("remote payg");
    assert_eq!(remote_payg.len(), 1);
    assert_eq!(remote_payg[0].account_id, "payg_ds_only");
    assert_eq!(remote_payg[0].remaining_manual_balance_micro_usd, Some(25_000_000));
}

#[tokio::test]
async fn cloud_sync_full_replace_and_incremental_tombstones_purge_stale_buckets_plaintext_and_e2ee() {
    use tokvane_collectors::{
        run_sync_cycle_with_transport, set_sync_credentials, SyncHttpTransport,
    };

    let worker_url = "https://sync.example.workers.dev";
    let now_ms = chrono::Utc::now().timestamp_millis();
    let bucket_ms = (now_ms / 3_600_000) * 3_600_000;

    // 1. Plaintext: recompute_all_costs triggers full_replace purging stale model buckets,
    //    and single-bucket model upgrade triggers incremental deleted_hourly_buckets tombstone.
    let hub_state = Arc::new(MockWorkerTransportState {
        expected_token: "sync-replace-secret".to_string(),
        ..Default::default()
    });
    let transport: Arc<dyn SyncHttpTransport> = Arc::new(MockWorkerTransport {
        state: Arc::clone(&hub_state),
    });

    let storage_a = Storage::open_in_memory().expect("db a");
    let creds_a = MemoryCredentialStore::new();
    set_sync_credentials(&creds_a, Some("sync-replace-secret"), None).expect("creds a");
    storage_a
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("cfg a");

    // Seed Device A with an Antigravity event and push it, then plant a legacy worker row directly on Worker
    // to simulate an earlier pre-v0.5.9 sync before recompute/migration ran.
    seed_device_usage_event(&storage_a, "ev-rep-1", 2_000, bucket_ms + 1_000);
    run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), false)
        .await
        .expect("initial push");

    let dev_a_id = storage_a.local_device().expect("dev a").device_id;
    {
        let mut pt = hub_state.plaintext_devices.lock().expect("pt lock");
        let dev = pt.get_mut(&dev_a_id).expect("dev a entry");
        dev.hourly.insert(
            ("antigravity".to_string(), "gemini-flash-worker".to_string(), bucket_ms),
            (
                dev.last_seq_ms,
                serde_json::json!({
                    "provider_id": "antigravity",
                    "model_id": "gemini-flash-worker",
                    "bucket_start_ms": bucket_ms,
                    "request_count": 4,
                    "observable_step_count": 4,
                    "input_tokens": 9_999,
                    "output_tokens": 100,
                    "cache_read_tokens": 0,
                    "cache_write_tokens": 0,
                    "reasoning_tokens": 0,
                    "estimated_cost_micro_usd": 5_000,
                    "cache_saved_micro_usd": 0,
                    "total_duration_ms": 1_000,
                    "tps_sample_count": 1,
                    "tps_sum": 50.0,
                    "max_output_tps": 50.0,
                    "updated_at_ms": bucket_ms + 1_000
                }),
            ),
        );
    }

    let storage_b = Storage::open_in_memory().expect("db b");
    let creds_b = MemoryCredentialStore::new();
    set_sync_credentials(&creds_b, Some("sync-replace-secret"), None).expect("creds b");
    storage_b
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("cfg b");
    run_sync_cycle_with_transport(&storage_b, &creds_b, transport.as_ref(), false)
        .await
        .expect("initial pull b");
    let before_ov_b = storage_b
        .query_overview(
            &AnalyticsFilter {
                start_ms: bucket_ms - 3_600_000,
                end_ms: bucket_ms + 3_600_000,
                provider_id: None,
                device_id: None,
                tz_offset_minutes: 0,
                all_time: false,
            },
            now_ms,
        )
        .expect("ov b before");
    assert_eq!(before_ov_b.total_tokens, 2_550 + 10_099);

    // Recompute on Device A sets full_rollup_push_state = 1 -> next sync cycle pushes replace_all_rollups=true.
    storage_a.recompute_all_costs_and_rollups().expect("recompute a");
    let push_rep = run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), false)
        .await
        .expect("replace push a");
    assert_eq!(push_rep.pushed_hourly_deltas, 1);
    assert_eq!(
        storage_a.get_sync_config_state().expect("cfg a").full_rollup_push_state,
        0
    );

    let pull_rep_b = run_sync_cycle_with_transport(&storage_b, &creds_b, transport.as_ref(), false)
        .await
        .expect("replace pull b");
    assert_eq!(pull_rep_b.deleted_hourly_buckets, 2);
    let after_ov_b = storage_b
        .query_overview(
            &AnalyticsFilter {
                start_ms: bucket_ms - 3_600_000,
                end_ms: bucket_ms + 3_600_000,
                provider_id: None,
                device_id: None,
                tz_offset_minutes: 0,
                all_time: false,
            },
            now_ms,
        )
        .expect("ov b after");
    assert_eq!(after_ov_b.total_tokens, 2_550);

    // Now simulate a single-bucket model upgrade (`codex-unknown` -> `gpt-5.3-codex`) on Device A.
    let mut codex_ev = tokvane_core::domain::NormalizedUsageEvent {
        event_id: "ev-codex-single".to_string(),
        device_id: dev_a_id.clone(),
        provider_id: provider_ids::CODEX.to_string(),
        session_id: "s-codex".to_string(),
        project_label: "proj".to_string(),
        model_id: "codex-unknown".to_string(),
        timestamp_ms: bucket_ms + 2_000,
        input_tokens: 1_000,
        output_tokens: 200,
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
    storage_a
        .ingest_events_with_cursor(&[codex_ev.clone()], None, &[])
        .expect("ingest unknown");
    run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), false)
        .await
        .expect("push unknown");
    run_sync_cycle_with_transport(&storage_b, &creds_b, transport.as_ref(), false)
        .await
        .expect("pull unknown");

    codex_ev.model_id = "gpt-5.3-codex".to_string();
    storage_a
        .ingest_events_with_cursor(&[codex_ev], None, &[])
        .expect("upgrade codex model");
    let push_tomb = run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), false)
        .await
        .expect("push tombstone");
    assert_eq!(push_tomb.pushed_deleted_buckets, 1);

    let pull_tomb = run_sync_cycle_with_transport(&storage_b, &creds_b, transport.as_ref(), false)
        .await
        .expect("pull tombstone");
    assert_eq!(pull_tomb.deleted_hourly_buckets, 1);
    let b_models_report = storage_b
        .query_models_pricing(&AnalyticsFilter {
            start_ms: bucket_ms - 3_600_000,
            end_ms: bucket_ms + 3_600_000,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: 0,
            all_time: false,
        })
        .expect("query b models");
    let mut b_models: Vec<String> = b_models_report
        .rows
        .into_iter()
        .map(|m| m.model_id)
        .collect();
    b_models.sort();
    assert_eq!(
        b_models,
        vec!["claude-sonnet-4-5".to_string(), "gpt-5.3-codex".to_string()]
    );

    // 2. E2EE mode: recompute clears stale encrypted Worker envelopes and prunes Device B on pull.
    let e2ee_state = Arc::new(MockWorkerTransportState {
        expected_token: "sync-e2ee-secret".to_string(),
        ..Default::default()
    });
    let e2ee_transport: Arc<dyn SyncHttpTransport> = Arc::new(MockWorkerTransport {
        state: Arc::clone(&e2ee_state),
    });
    let storage_e1 = Storage::open_in_memory().expect("e1");
    let creds_e1 = MemoryCredentialStore::new();
    set_sync_credentials(&creds_e1, Some("sync-e2ee-secret"), Some("e2ee-pass-1"))
        .expect("creds e1");
    storage_e1
        .update_sync_config_state(true, Some(worker_url), true, None)
        .expect("cfg e1");
    seed_device_usage_event(&storage_e1, "ev-e-1", 4_000, bucket_ms + 3_000);
    run_sync_cycle_with_transport(&storage_e1, &creds_e1, e2ee_transport.as_ref(), false)
        .await
        .expect("e1 initial push");
    assert_eq!(e2ee_state.records.lock().expect("rec").len(), 1);

    storage_e1
        .recompute_all_costs_and_rollups()
        .expect("e1 recompute");
    run_sync_cycle_with_transport(&storage_e1, &creds_e1, e2ee_transport.as_ref(), false)
        .await
        .expect("e1 replace push");
    // Prior E2EE envelope was pruned via replace_device_rollups=true, leaving only 1 fresh snapshot.
    assert_eq!(e2ee_state.records.lock().expect("rec").len(), 1);
}

#[tokio::test]
async fn cloud_sync_handles_legacy_worker_gracefully_until_upgraded_and_forced() {
    use tokvane_collectors::{
        run_sync_cycle_with_transport, set_sync_credentials, SyncHttpTransport,
    };

    let worker_url = "https://sync.example.workers.dev";
    let now_ms = chrono::Utc::now().timestamp_millis();
    let bucket_ms = (now_ms / 3_600_000) * 3_600_000;

    let hub_state = Arc::new(MockWorkerTransportState {
        expected_token: "sync-legacy-secret".to_string(),
        legacy_worker: AtomicBool::new(true),
        ..Default::default()
    });
    let transport: Arc<dyn SyncHttpTransport> = Arc::new(MockWorkerTransport {
        state: Arc::clone(&hub_state),
    });

    let storage_a = Storage::open_in_memory().expect("db a");
    let creds_a = MemoryCredentialStore::new();
    set_sync_credentials(&creds_a, Some("sync-legacy-secret"), None).expect("creds a");
    storage_a
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("cfg a");
    seed_device_usage_event(&storage_a, "ev-leg-1", 1_000, bucket_ms + 1_000);

    run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), false)
        .await
        .expect("initial legacy push");
    // Legacy worker omits rollup_replace_supported -> state transitions to 2 (PendingWorkerUpgrade).
    assert_eq!(
        storage_a.get_sync_config_state().expect("cfg").full_rollup_push_state,
        2
    );

    // Plant stale worker bucket directly in legacy Worker store.
    let dev_a_id = storage_a.local_device().expect("dev a").device_id;
    {
        let mut pt = hub_state.plaintext_devices.lock().expect("pt lock");
        let dev = pt.get_mut(&dev_a_id).expect("dev a");
        dev.hourly.insert(
            ("antigravity".to_string(), "gemini-flash-worker".to_string(), bucket_ms),
            (
                dev.last_seq_ms,
                serde_json::json!({
                    "provider_id": "antigravity",
                    "model_id": "gemini-flash-worker",
                    "bucket_start_ms": bucket_ms,
                    "request_count": 2,
                    "observable_step_count": 2,
                    "input_tokens": 8_000,
                    "output_tokens": 200,
                    "cache_read_tokens": 0,
                    "cache_write_tokens": 0,
                    "reasoning_tokens": 0,
                    "estimated_cost_micro_usd": 4_000,
                    "cache_saved_micro_usd": 0,
                    "total_duration_ms": 1_000,
                    "tps_sample_count": 1,
                    "tps_sum": 40.0,
                    "max_output_tps": 40.0,
                    "updated_at_ms": bucket_ms + 1_000
                }),
            ),
        );
    }

    // Subsequent background sync (force_push=false) must NOT loop full-replace when state == 2.
    let bg_rep = run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), false)
        .await
        .expect("background incremental push");
    assert_eq!(bg_rep.pushed_hourly_deltas, 0);
    assert_eq!(
        storage_a.get_sync_config_state().expect("cfg").full_rollup_push_state,
        2
    );

    // Worker gets upgraded (legacy_worker = false) and user clicks Sync Now (force_push = true).
    hub_state.legacy_worker.store(false, Ordering::SeqCst);
    let upgrade_rep =
        run_sync_cycle_with_transport(&storage_a, &creds_a, transport.as_ref(), true)
            .await
            .expect("forced upgrade push");
    assert_eq!(upgrade_rep.pushed_hourly_deltas, 1);
    assert_eq!(
        storage_a.get_sync_config_state().expect("cfg").full_rollup_push_state,
        0
    );

    let storage_b = Storage::open_in_memory().expect("db b");
    let creds_b = MemoryCredentialStore::new();
    set_sync_credentials(&creds_b, Some("sync-legacy-secret"), None).expect("creds b");
    storage_b
        .update_sync_config_state(true, Some(worker_url), false, None)
        .expect("cfg b");
    run_sync_cycle_with_transport(&storage_b, &creds_b, transport.as_ref(), false)
        .await
        .expect("pull b after upgrade");
    let b_models_report = storage_b
        .query_models_pricing(&AnalyticsFilter {
            start_ms: bucket_ms - 3_600_000,
            end_ms: bucket_ms + 3_600_000,
            provider_id: None,
            device_id: None,
            tz_offset_minutes: 0,
            all_time: false,
        })
        .expect("models b");
    let b_models: Vec<String> = b_models_report
        .rows
        .into_iter()
        .map(|m| m.model_id)
        .collect();
    assert_eq!(b_models, vec!["claude-sonnet-4-5".to_string()]);
}

#[test]
fn kimi_code_wire_and_context_logs_parse_without_double_counting() {
    use tokvane_collectors::providers::kimi_code::KimiCodeParser;
    use tokvane_collectors::providers::ProviderLogParser;
    use tokvane_collectors::watcher::tailer::tail_file_incremental;

    let tmp = tempdir().expect("tmpdir");
    let session_dir = tmp
        .path()
        .join(".kimi-code")
        .join("sessions")
        .join("a1b2c3d4")
        .join("sess-kimi-99");
    std::fs::create_dir_all(&session_dir).expect("mkdir");
    std::fs::write(
        session_dir.join("metadata.json"),
        r#"{"work_dir":"C:\\Projects\\my-kimi-app","model":"kimi-for-coding"}"#,
    )
    .expect("write metadata");

    let wire_path = session_dir.join("wire.jsonl");
    let wire_lines = [
        r#"{"timestamp":1763300000.0,"message":{"type":"TurnBegin","payload":{"user_input":"Refactor Kimi auth module"}}}"#,
        r#"{"timestamp":1763300002.5,"message":{"type":"StatusUpdate","payload":{"token_usage":{"input_other":1200,"output":300,"input_cache_read":800,"input_cache_creation":200}}}}"#,
        r#"{"jsonrpc":"2.0","method":"event","timestamp":1763300005.0,"params":{"type":"StatusUpdate","payload":{"token_usage":{"inputOther":500,"outputTokens":150,"inputCacheRead":250,"inputCacheCreation":0}}}}"#,
        r#"{"timestamp":1763300006.0,"type":"usage.record","scope":"session","usage":{"inputOther":1700,"output":450}}"#,
    ]
    .join("\n");
    std::fs::write(&wire_path, format!("{wire_lines}\n")).expect("write wire.jsonl");

    // Sibling context.jsonl alongside wire.jsonl must be skipped to prevent double-counting.
    let context_sibling = session_dir.join("context.jsonl");
    std::fs::write(
        &context_sibling,
        "{\"role\":\"_usage\",\"token_count\":2500}\n",
    )
    .expect("write sibling context.jsonl");

    // Separate legacy session with ONLY context.jsonl (no wire.jsonl) must parse deltas accurately.
    let legacy_dir = tmp
        .path()
        .join(".kimi")
        .join("sessions")
        .join("legacy-ws")
        .join("sess-legacy-1");
    std::fs::create_dir_all(&legacy_dir).expect("mkdir legacy");
    let legacy_context = legacy_dir.join("context.jsonl");
    std::fs::write(
        &legacy_context,
        "{\"role\":\"_usage\",\"token_count\":1000,\"timestamp\":1763300010}\n{\"role\":\"_usage\",\"token_count\":1800,\"timestamp\":1763300020}\n",
    )
    .expect("write legacy context");

    let parser = KimiCodeParser::new();
    assert!(parser.matches_file(&wire_path));
    assert!(!parser.matches_file(&context_sibling));
    assert!(parser.matches_file(&legacy_context));

    let wire_ctx = parser.init_context(&wire_path, "dev-test");
    assert_eq!(wire_ctx.session_id, "sess-kimi-99");
    assert_eq!(wire_ctx.project_label, "my-kimi-app");
    assert_eq!(wire_ctx.current_model.as_deref(), Some("kimi-for-coding"));

    let storage = Storage::open_in_memory().expect("db");
    let dev_id = storage.local_device().expect("device").device_id;

    let out_wire = tail_file_incremental(&storage, &parser, &wire_path, &dev_id).expect("tail wire");
    assert_eq!(out_wire.events_inserted, 2);

    let out_legacy =
        tail_file_incremental(&storage, &parser, &legacy_context, &dev_id).expect("tail legacy");
    assert_eq!(out_legacy.events_inserted, 2);

    let ov = storage
        .query_overview(
            &AnalyticsFilter {
                start_ms: 1_763_000_000_000,
                end_ms: 1_764_000_000_000,
                provider_id: Some(provider_ids::KIMI_CODE.to_string()),
                device_id: None,
                tz_offset_minutes: 480,
                all_time: false,
            },
            1_763_300_100_000,
        )
        .expect("kimi overview");
    // wire: (1200+300+800+200=2500) + (500+150+250=900) = 3400; legacy deltas: 1000 + 800 = 1800; total = 5200
    assert_eq!(ov.total_tokens, 5_200);
    assert!(ov.active_sessions.iter().any(|s| {
        s.provider_id == provider_ids::KIMI_CODE
            && s.project_label == "my-kimi-app"
            && s.model_id == "kimi-for-coding"
            && s.session_title.as_deref() == Some("Refactor Kimi auth module")
            && s.total_tokens == 3_400
    }));

    // Verify Codex rollout with injected AGENTS.md / 工作偏好 preamble resolves the real user_message title
    let codex_file = tmp.path().join("rollout-2025-11-16T13-33-00-sess-codex-99.jsonl");
    let codex_lines = [
        r#"{"timestamp":"2025-11-16T13:33:20Z","type":"session_meta","payload":{"id":"019a9000-1111-7222-8333-444455556666","cwd":"C:\\Projects\\TokenVane"}}"#,
        r##"{"timestamp":"2025-11-16T13:33:21Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for C:\\Projects\\TokenVane\n\n<INSTRUCTIONS>\n# 工作偏好\n\n这些是跨项目的工作偏好，默认长期有效。\n</INSTRUCTIONS>"},{"type":"input_text","text":"<environment_context>\n  <cwd>C:\\Projects\\TokenVane</cwd>\n</environment_context>"}]}}"##,
        r#"{"timestamp":"2025-11-16T13:33:22Z","type":"event_msg","payload":{"type":"user_message","message":"修复悬浮窗与会话名称读取问题"}}"#,
        r#"{"timestamp":"2025-11-16T13:33:25Z","type":"event_msg","payload":{"type":"token_count","info":{"model":"gpt-5.2-codex","last_token_usage":{"input_tokens":2000,"cached_input_tokens":1500,"output_tokens":300,"reasoning_output_tokens":60}}}}"#,
    ]
    .join("\n");
    std::fs::write(&codex_file, format!("{codex_lines}\n")).expect("write codex rollout");
    let codex_parser = CodexParser::new();
    tail_file_incremental(&storage, &codex_parser, &codex_file, &dev_id).expect("tail codex");
    let codex_ov = storage
        .query_overview(
            &AnalyticsFilter {
                start_ms: 1_763_000_000_000,
                end_ms: 1_764_000_000_000,
                provider_id: Some(provider_ids::CODEX.to_string()),
                device_id: None,
                tz_offset_minutes: 480,
                all_time: false,
            },
            1_763_300_100_000,
        )
        .expect("codex overview");
    assert_eq!(
        codex_ov.active_sessions[0].session_title.as_deref(),
        Some("修复悬浮窗与会话名称读取问题")
    );
}

#[tokio::test]
async fn kimi_coding_usages_api_and_qcode_auto_materialize_subscriptions() {
    use tokvane_collectors::credentials::MemoryCredentialStore;
    use tokvane_collectors::providers::official_api::refresh_provider_balance_with_fetcher_inner;

    let storage = Storage::open_in_memory().expect("db");
    let creds = MemoryCredentialStore::new();
    let endpoints = BalanceApiEndpoints::default();
    let now_ms = 1_763_300_000_000i64;

    creds
        .set_api_key(provider_ids::KIMI_CODE, "sk-kimi-live-membership-key")
        .expect("set kimi coding key");
    creds
        .set_api_key(provider_ids::QCODE, "qot-qcode-key")
        .expect("set qcode key");

    let mut responses = HashMap::new();
    // Profile endpoint: only the plan level may be read; the other fields must be ignored.
    responses.insert(
        "https://api.kimi.com/coding/v1/me".to_string(),
        (
            200,
            serde_json::json!({
                "user_id": "u-test",
                "nickname": "tester",
                "user_level": 50,
                "user_level_name": "Allegro"
            })
            .to_string(),
        ),
    );
    responses.insert(
        endpoints.kimi_coding_url.clone(),
        (
            200,
            serde_json::json!({
                "user": { "membership": { "level": "LEVEL_INTERMEDIATE" } },
                "usage": {
                    "limit": "200",
                    "used": "40",
                    "remaining": "160",
                    "resetTime": "2026-11-22T00:00:00Z"
                },
                "limits": [
                    {
                        "window": { "duration": 300, "timeUnit": "TIME_UNIT_MINUTE" },
                        "detail": {
                            "limit": "100",
                            "used": "30",
                            "remaining": "70",
                            "resetTime": "2026-11-16T05:00:00Z"
                        }
                    }
                ]
            })
            .to_string(),
        ),
    );
    responses.insert(
        endpoints.qcode_url.clone(),
        (
            200,
            serde_json::json!({
                "data": {
                    "balance": 12.0,
                    "daily_used": 3.0,
                    "daily_limit": 10.0,
                    "currency": "USD"
                }
            })
            .to_string(),
        ),
    );

    let fetcher = MockAuthFetcher {
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    };

    let kimi_res = refresh_provider_balance_with_fetcher_inner(
        &storage,
        provider_ids::KIMI_CODE,
        &creds,
        &fetcher,
        &endpoints,
        now_ms,
        true,
    )
    .await
    .expect("kimi coding usages");
    assert_eq!(kimi_res.endpoint, endpoints.kimi_coding_url);
    assert_eq!(kimi_res.snapshot.currency, "QUOTA");
    assert_eq!(kimi_res.rate_limits_updated, 2);

    let qcode_res = refresh_provider_balance_with_fetcher_inner(
        &storage,
        provider_ids::QCODE,
        &creds,
        &fetcher,
        &endpoints,
        now_ms,
        true,
    )
    .await
    .expect("qcode usage");
    assert_eq!(qcode_res.rate_limits_updated, 1);

    let subs = storage.query_subscriptions(now_ms).expect("auto subs");
    let kimi_sub = subs
        .iter()
        .find(|s| s.plan.provider_id == provider_ids::KIMI_CODE)
        .expect("kimi auto sub present");
    assert_eq!(kimi_sub.plan.plan_id, "auto_kimi_code");
    assert_eq!(kimi_sub.plan.auto_source.as_deref(), Some("official_api"));
    // The profile level wins over the legacy usages hint.
    assert_eq!(kimi_sub.plan.plan_name, "Kimi Max (Allegro)");
    assert_eq!(kimi_sub.plan.monthly_fee_micro_usd, 99_000_000);
    assert_eq!(kimi_sub.windows.len(), 2);

    let qcode_sub = subs
        .iter()
        .find(|s| s.plan.provider_id == provider_ids::QCODE)
        .expect("qcode auto sub present");
    assert_eq!(qcode_sub.plan.plan_id, "auto_qcode");
    assert_eq!(qcode_sub.windows[0].limit_value, 10_000_000);
    assert!((qcode_sub.windows[0].used_percent - 30.0).abs() < 0.01);
}

#[test]
fn incremental_tailing_past_large_gap_preserves_codex_model_switches_without_gpt5_codex_fallback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let rollout_path = dir.path().join("rollout-large-gap.jsonl");
    let storage = Storage::open_in_memory().expect("db");
    let dev = storage.local_device().expect("dev").device_id;
    let parser = CodexParser::new();

    // 1. Write session_meta (no model), user_message, initial turn_context (gpt-5.3-codex),
    //    >80KB of bulky tool output lines + mid-file turn_context switch to gpt-5.4.
    let mut initial_content = String::new();
    initial_content.push_str(
        r#"{"timestamp":"2026-11-16T05:00:00.000Z","type":"session_meta","payload":{"id":"codex-gap-s1","cwd":"C:/Projects/TokenVane"}}"#,
    );
    initial_content.push('\n');
    initial_content.push_str(
        r#"{"timestamp":"2026-11-16T05:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"Inspect tailer model switch"}}"#,
    );
    initial_content.push('\n');
    initial_content.push_str(
        r#"{"timestamp":"2026-11-16T05:00:02.000Z","type":"turn_context","payload":{"model":"gpt-5.3-codex"}}"#,
    );
    initial_content.push('\n');
    let big_pad = "x".repeat(4_096);
    for idx in 0..10 {
        initial_content.push_str(&format!(
            r#"{{"timestamp":"2026-11-16T05:00:03.000Z","type":"response_item","payload":{{"role":"assistant","content":"step-{idx}-{big_pad}"}}}}"#
        ));
        initial_content.push('\n');
    }
    initial_content.push_str(
        r#"{"timestamp":"2026-11-16T05:01:00.000Z","type":"turn_context","payload":{"collaboration_mode":{"settings":{"model":"gpt-5.4"}}}}"#,
    );
    initial_content.push('\n');
    for idx in 10..32 {
        initial_content.push_str(&format!(
            r#"{{"timestamp":"2026-11-16T05:01:05.000Z","type":"response_item","payload":{{"role":"assistant","content":"post-{idx}-{big_pad}"}}}}"#
        ));
        initial_content.push('\n');
    }
    std::fs::write(&rollout_path, &initial_content).expect("write initial");

    // Advance cursor past 100KB with zero token_count events yet
    let first_pass =
        tail_file_incremental(&storage, &parser, &rollout_path, &dev).expect("initial tail");
    assert_eq!(first_pass.events_inserted, 0);

    // Append token_count event AFTER >90KB gap since gpt-5.4 turn_context
    let mut updated = initial_content;
    updated.push_str(
        r#"{"timestamp":"2026-11-16T05:02:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":200,"output_tokens":300,"reasoning_output_tokens":50},"total_token_usage":{"input_tokens":1200,"cached_input_tokens":200,"output_tokens":300,"reasoning_output_tokens":50}}}}"#,
    );
    updated.push('\n');
    std::fs::write(&rollout_path, updated).expect("append token_count");

    let second_pass =
        tail_file_incremental(&storage, &parser, &rollout_path, &dev).expect("second tail");
    assert_eq!(second_pass.events_inserted, 1);

    let report = storage
        .query_models_pricing(&AnalyticsFilter {
            start_ms: 0,
            end_ms: i64::MAX / 2,
            provider_id: Some("codex".to_string()),
            device_id: None,
            tz_offset_minutes: 480,
            all_time: true,
        })
        .expect("query models");
    assert_eq!(report.rows.len(), 1);
    assert_eq!(report.rows[0].model_id, "gpt-5.4");
}

#[tokio::test]
async fn antigravity_cli_quota_refresh_persists_pools_and_honors_cooldown() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokvane_collectors::providers::antigravity::parse_antigravity_cli_usage_output;
    use tokvane_collectors::providers::official_api::{
        refresh_antigravity_cli_quota_with_runner, ANTIGRAVITY_CLI_ENDPOINT,
    };

    let storage = Storage::open_in_memory().expect("db");
    let now_ms = 1_794_840_000_000i64;
    let calls = AtomicUsize::new(0);

    let first = refresh_antigravity_cli_quota_with_runner(&storage, now_ms, false, || {
        calls.fetch_add(1, Ordering::SeqCst);
        async move {
            let sample = r#"{
              "status": "SUCCESS",
              "command": {
                "name": "usage",
                "data": {
                  "groups": [
                    {
                      "name": "Gemini Models",
                      "buckets": [
                        {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.635, "reset_time": "2026-11-16T17:13:50Z"},
                        {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.361, "reset_time": "2026-11-22T14:36:11Z"}
                      ]
                    },
                    {
                      "name": "Claude and GPT models",
                      "buckets": [
                        {"id": "3p-5h", "window": "5h", "remaining_fraction": 1.0, "reset_time": "2026-11-16T20:57:37Z"},
                        {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.995, "reset_time": "2026-11-22T16:34:57Z"}
                      ]
                    }
                  ]
                }
              }
            }"#;
            parse_antigravity_cli_usage_output(sample, now_ms, Some("ultra".to_string()))
        }
    })
    .await
    .expect("first refresh succeeds");

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!first.from_cache);
    assert_eq!(first.rate_limits_updated, 4);
    assert_eq!(first.endpoint, ANTIGRAVITY_CLI_ENDPOINT);
    assert_eq!(first.snapshot.currency, "QUOTA");

    let subs = storage.query_subscriptions(now_ms).expect("subs");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].plan.plan_name, "Google AI Ultra");
    assert_eq!(subs[0].plan.auto_source.as_deref(), Some("official_cli"));
    assert_eq!(subs[0].windows.len(), 4);
    assert_eq!(subs[0].windows[0].source, "official_cli");

    // Second call 10 seconds later returns 60s cooldown cache without spawning CLI again
    let cached = refresh_antigravity_cli_quota_with_runner(&storage, now_ms + 10_000, false, || {
        calls.fetch_add(1, Ordering::SeqCst);
        async { unreachable!("must use cooldown cache") }
    })
    .await
    .expect("cooldown cache hit");
    assert!(cached.from_cache);
    assert_eq!(cached.cooldown_remaining_secs, 50);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Auth failure persists cli_auth_paused_reason in SQLite and blocks future runs until cleared
    let err = refresh_antigravity_cli_quota_with_runner(&storage, now_ms + 70_000, true, || {
        calls.fetch_add(1, Ordering::SeqCst);
        async {
            Err(tokvane_collectors::CollectorError::Compliance(
                "agy CLI 返回状态 ERROR: Not signed in".to_string(),
            ))
        }
    })
    .await
    .expect_err("auth error fails");
    assert!(err.to_string().contains("Not signed in"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(storage
        .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
        .expect("query pause")
        .is_some());

    // Subsequent attempt short-circuits before invoking runner
    let skipped = refresh_antigravity_cli_quota_with_runner(&storage, now_ms + 140_000, true, || {
        calls.fetch_add(1, Ordering::SeqCst);
        async { unreachable!("must skip while cli_auth_paused_reason is set") }
    })
    .await
    .expect_err("paused probe short-circuits");
    assert!(skipped.to_string().contains("Not signed in"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Clearing the persisted pause (manual sync/login) resumes probing and succeeds
    storage
        .set_cli_auth_paused_reason(provider_ids::ANTIGRAVITY, None)
        .expect("clear pause");
    let resumed = refresh_antigravity_cli_quota_with_runner(&storage, now_ms + 200_000, true, || {
        calls.fetch_add(1, Ordering::SeqCst);
        async move {
            let sample = r#"{
              "status": "SUCCESS",
              "command": {
                "name": "usage",
                "data": {
                  "groups": [
                    {
                      "name": "Gemini Models",
                      "buckets": [
                        {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.8, "reset_time": "2026-11-16T17:13:50Z"}
                      ]
                    }
                  ]
                }
              }
            }"#;
            parse_antigravity_cli_usage_output(sample, now_ms + 200_000, None)
        }
    })
    .await
    .expect("resumed refresh succeeds");
    assert_eq!(resumed.rate_limits_updated, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("cleared after success"),
        None
    );

    // Transient timeout must NOT persist cli_auth_paused_reason in SQLite
    let timeout_err =
        refresh_antigravity_cli_quota_with_runner(&storage, now_ms + 270_000, true, || {
            calls.fetch_add(1, Ordering::SeqCst);
            async {
                Err(tokvane_collectors::CollectorError::Compliance(
                    "调用官方 agy CLI /usage 超时（>40s），请确认网络连通及 CLI 登录状态"
                        .to_string(),
                ))
            }
        })
        .await
        .expect_err("timeout fails");
    assert!(timeout_err.to_string().contains("超时"));
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("timeout does not persist auth pause"),
        None
    );

    // Transient EOF hitting Google's OAuth userinfo URL must NOT persist cli_auth_paused_reason
    let eof_err =
        refresh_antigravity_cli_quota_with_runner(&storage, now_ms + 275_000, true, || {
            calls.fetch_add(1, Ordering::SeqCst);
            async {
                Err(tokvane_collectors::CollectorError::Compliance(
                    r#"agy CLI /usage 退出失败 (exit code: 1): error: Eligibility check failed: Get "https://www.googleapis.com/oauth2/v2/userinfo": EOF"#
                        .to_string(),
                ))
            }
        })
        .await
        .expect_err("transient EOF fails");
    assert!(eof_err.to_string().contains("EOF"));
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("transient EOF on oauth2 URL does not persist auth pause"),
        None
    );

    // Pre-existing stale non-auth pause persisted by older versions self-heals on next refresh
    storage
        .set_cli_auth_paused_reason(
            provider_ids::ANTIGRAVITY,
            Some(
                r#"Compliance or configuration error: agy CLI /usage 退出失败 (exit code: 1): error: Eligibility check failed: Get "https://www.googleapis.com/oauth2/v2/userinfo": EOF"#,
            ),
        )
        .expect("seed stale pause");
    let healed =
        refresh_antigravity_cli_quota_with_runner(&storage, now_ms + 278_000, true, || {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let sample = r#"{
                  "status": "SUCCESS",
                  "command": {
                    "name": "usage",
                    "data": {
                      "groups": [
                        {
                          "name": "Gemini Models",
                          "buckets": [
                            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.9, "reset_time": "2026-11-16T17:13:50Z"}
                          ]
                        }
                      ]
                    }
                  }
                }"#;
                parse_antigravity_cli_usage_output(sample, now_ms + 278_000, None)
            }
        })
        .await
        .expect("stale non-auth pause clears and refresh succeeds");
    assert_eq!(healed.rate_limits_updated, 1);
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
            .expect("stale pause cleared after self-heal"),
        None
    );

    // Same for Claude Code: transient timeout does not persist pause, while explicit auth error does
    let claude_timeout = tokvane_collectors::refresh_cli_quota_with_runner(
        &storage,
        provider_ids::CLAUDE_CODE,
        tokvane_collectors::providers::claude_cli::CLAUDE_CLI_ENDPOINT,
        now_ms + 280_000,
        true,
        || async {
            Err(tokvane_collectors::CollectorError::Compliance(
                "调用 Claude Code CLI 超时（>40s）".to_string(),
            ))
        },
    )
    .await
    .expect_err("claude timeout");
    assert!(claude_timeout.to_string().contains("超时"));
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::CLAUDE_CODE)
            .expect("claude timeout does not persist auth pause"),
        None
    );

    let _ = tokvane_collectors::refresh_cli_quota_with_runner(
        &storage,
        provider_ids::CLAUDE_CODE,
        tokvane_collectors::providers::claude_cli::CLAUDE_CLI_ENDPOINT,
        now_ms + 350_000,
        true,
        || async {
            Err(tokvane_collectors::CollectorError::Compliance(
                "Claude Code 待登录".to_string(),
            ))
        },
    )
    .await
    .expect_err("claude auth error");
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::CLAUDE_CODE)
            .expect("claude auth error persists pause")
            .as_deref(),
        Some("Compliance or configuration error: Claude Code 待登录")
    );
}

#[tokio::test]
async fn antigravity_cli_auth_failure_suppresses_last_error_when_local_usage_is_active() {
    let storage = Storage::open_in_memory().expect("in-memory db");
    let dev = storage.local_device().expect("local device");
    let now_ms = 1_797_600_000_000i64;

    storage
        .ingest_events_with_cursor(
            &[tokvane_core::domain::NormalizedUsageEvent {
                event_id: tokvane_core::domain::compute_event_id(
                    provider_ids::ANTIGRAVITY,
                    "sess-local",
                    "step-1",
                    now_ms - 10_000,
                ),
                device_id: dev.device_id,
                provider_id: provider_ids::ANTIGRAVITY.to_string(),
                session_id: "sess-local".to_string(),
                project_label: "antigravity".to_string(),
                model_id: "gemini-4-carbon".to_string(),
                timestamp_ms: now_ms - 10_000,
                input_tokens: 1_500,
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
            }],
            None,
            &[],
        )
        .expect("ingest local antigravity event");

    // Seed a stale CLI-auth last_error to verify it is cleared when CLI refresh fails with auth error.
    storage
        .set_provider_sync_status(
            provider_ids::ANTIGRAVITY,
            Some(now_ms - 10_000),
            Some("Antigravity CLI 登录已失效，请在应用内重新登录并完成授权"),
        )
        .expect("seed stale auth last_error");

    let err = tokvane_collectors::providers::official_api::refresh_antigravity_cli_quota_with_runner(&storage, now_ms, true, || async {
        Err(tokvane_collectors::CollectorError::Compliance(
            "Antigravity CLI 登录已失效，请在应用内重新登录并完成授权".to_string(),
        ))
    })
    .await
    .expect_err("auth error returned");
    assert!(err.to_string().contains("登录已失效"));

    // Pause reason is still persisted in SQLite to gate background CLI probing...
    assert!(storage
        .get_cli_auth_paused_reason(provider_ids::ANTIGRAVITY)
        .expect("read pause")
        .is_some());
    // ...while last_error is cleared because local Antigravity collection is active.
    let ag_cfg = storage
        .list_provider_configs()
        .expect("list configs")
        .into_iter()
        .find(|c| c.provider_id == provider_ids::ANTIGRAVITY)
        .expect("ag cfg");
    assert_eq!(ag_cfg.last_error, None);
}

#[test]
fn coordinator_ingests_both_antigravity_desktop_and_agy_cli_brains_and_dirty_paths() {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tokvane_collectors::providers::{FileParseContext, ParsedLineResult, ProviderLogParser};

    struct ScopedAntigravityParser {
        roots: Vec<PathBuf>,
        inner: AntigravityParser,
    }

    impl ProviderLogParser for ScopedAntigravityParser {
        fn provider_id(&self) -> &str {
            self.inner.provider_id()
        }
        fn default_roots(&self) -> Vec<PathBuf> {
            self.roots.clone()
        }
        fn matches_file(&self, path: &Path) -> bool {
            self.inner.matches_file(path)
        }
        fn should_descend_dir(&self, dir: &Path) -> bool {
            self.inner.should_descend_dir(dir)
        }
        fn init_context(&self, path: &Path, device_id: &str) -> FileParseContext {
            self.inner.init_context(path, device_id)
        }
        fn parse_line(&self, line: &str, ctx: &mut FileParseContext) -> Option<ParsedLineResult> {
            self.inner.parse_line(line, ctx)
        }
        fn finalize_batch(
            &self,
            events: Vec<tokvane_core::domain::NormalizedUsageEvent>,
        ) -> Vec<tokvane_core::domain::NormalizedUsageEvent> {
            self.inner.finalize_batch(events)
        }
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let ide_brain = tmp.path().join(".gemini").join("antigravity").join("brain");
    let cli_brain = tmp
        .path()
        .join(".gemini")
        .join("antigravity-cli")
        .join("brain");
    let t3_brain = tmp
        .path()
        .join(".t3")
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join("ac0a3dfd6dddb209")
        .join("antigravity-acp")
        .join("brain");

    let ide_transcript = ide_brain
        .join("ide-conv-1")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let cli_transcript = cli_brain
        .join("lody-cli-conv-1")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let cli_bg_transcript = cli_brain
        .join("lody-title-conv-2")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let t3_transcript = t3_brain
        .join("t3-acp-conv-3")
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    let cli_task_log = cli_brain
        .join("lody-cli-conv-1")
        .join(".system_generated")
        .join("tasks")
        .join("task-1.log");

    for p in [&ide_transcript, &cli_transcript, &cli_bg_transcript, &t3_transcript, &cli_task_log] {
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    }

    let now = chrono::Utc::now();
    let now_ms = now.timestamp_millis();
    let now_rfc3339 = now.to_rfc3339();
    std::fs::write(
        &ide_transcript,
        format!(
            concat!(
                "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"content\":\"<USER_REQUEST>IDE session</USER_REQUEST>\\n<USER_SETTINGS_CHANGE>\\nThe user changed setting `Model Selection` from None to Gemini Neon (High).\\n</USER_SETTINGS_CHANGE>\"}}\n",
                "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"model\":\"gemini-4-neon-xhigh\",\"input_tokens\":3000,\"cache_read_tokens\":500,\"output_tokens\":150}}\n",
                "{{\"step_index\":2,\"source\":\"SYSTEM\",\"type\":\"CHECKPOINT\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"input_tokens\":2000,\"cache_read_tokens\":500,\"output_tokens\":50}}\n"
            ),
            ts = now_rfc3339
        ),
    )
    .expect("write ide transcript");

    std::fs::write(
        &cli_transcript,
        format!(
            concat!(
                "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"content\":\"<USER_REQUEST>Lody CLI task\\n\\nUse the available Lody MCP tools when relevant.</USER_REQUEST>\"}}\n",
                "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"model\":\"gemini-pro-orchestrator-neon\",\"input_tokens\":12000,\"cache_read_tokens\":3000,\"output_tokens\":450}}\n"
            ),
            ts = now_rfc3339
        ),
    )
    .expect("write cli transcript");

    std::fs::write(
        &cli_bg_transcript,
        format!(
            concat!(
                "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"content\":\"<USER_REQUEST>/plan You generate titles for coding sessions.</USER_REQUEST>\"}}\n",
                "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"model\":\"gemini-4-neon-low\",\"input_tokens\":8000,\"cache_read_tokens\":0,\"output_tokens\":100}}\n"
            ),
            ts = now_rfc3339
        ),
    )
    .expect("write bg transcript");
    std::fs::write(
        &t3_transcript,
        format!(
            concat!(
                "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"content\":\"<USER_REQUEST>\\n<t3_code_instructions>\\n## T3 Code interaction mode: Default\\n</t3_code_instructions>\\n\\n<user_request>\\nT3 Code ACP task\\n</user_request><runtime_info>T3 Code</runtime_info>\\n</USER_REQUEST>\"}}\n",
                "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":5000,\"cache_read_tokens\":2000,\"output_tokens\":250}}\n"
            ),
            ts = now_rfc3339
        ),
    )
    .expect("write t3 transcript");
    std::fs::write(&cli_task_log, "irrelevant task output\n").expect("write task log");

    let storage = Storage::open_in_memory().expect("storage");
    let coordinator = CollectorCoordinator::with_parsers(
        storage.clone(),
        vec![Arc::new(ScopedAntigravityParser {
            roots: vec![ide_brain, cli_brain, t3_brain],
            inner: AntigravityParser::new(),
        })],
    );

    let report = coordinator.scan_now().expect("initial scan");
    assert_eq!(report.files_scanned, 4);
    assert_eq!(report.events_inserted, 5);
    assert_eq!(report.active_providers, vec![provider_ids::ANTIGRAVITY.to_string()]);

    let filter = AnalyticsFilter {
        start_ms: now_ms - 86_400_000,
        end_ms: now_ms + 60_000,
        provider_id: Some(provider_ids::ANTIGRAVITY.to_string()),
        device_id: None,
        tz_offset_minutes: 0,
        all_time: false,
    };

    let overview = storage.query_overview(&filter, now_ms).expect("overview");
    // All 4 sessions contribute tokens: (5000+1000+200) + (12000+3000+450) + (8000+100) + (5000+2000+250) = 37000
    assert_eq!(overview.total_tokens, 37_000);
    // Background title-generator session is hidden from active_sessions, while IDE + Lody CLI + T3 Code ACP remain
    assert_eq!(overview.active_sessions.len(), 3);
    let active_titles: Vec<Option<&str>> = overview
        .active_sessions
        .iter()
        .map(|s| s.session_title.as_deref())
        .collect();
    assert!(active_titles.contains(&Some("IDE session")));
    assert!(active_titles.contains(&Some("Lody CLI task")));
    assert!(active_titles.contains(&Some("T3 Code ACP task")));
    assert!(!active_titles.contains(&Some("Session title generator")));

    // Storage canonicalizes IDE effort variants, Lody title-gen effort variants, and Orchestrator wrappers into pure underlying Gemini 4 slugs.
    let models_report = storage.query_models_pricing(&filter).expect("models pricing");
    let model_ids: Vec<&str> = models_report
        .rows
        .iter()
        .map(|r| r.model_id.as_str())
        .collect();
    assert_eq!(model_ids, vec!["gemini-4-neon"]);
    assert!(!model_ids.contains(&"gemini-neon"));
    assert!(!model_ids.contains(&"gemini-4-neon-xhigh"));
    assert!(!model_ids.contains(&"gemini-4-neon-low"));
    assert!(!model_ids.contains(&"orchestrator-neon"));
    assert!(!model_ids.contains(&"gemini-pro-orchestrator-neon"));

    // Append another turn to the agy CLI and T3 Code ACP transcripts and verify incremental dirty-path scan picks them up
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&cli_transcript)
        .expect("open append");
    writeln!(
        f,
        "{{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"model\":\"gemini-pro-orchestrator-neon\",\"input_tokens\":2000,\"cache_read_tokens\":5000,\"output_tokens\":300}}",
        ts = now_rfc3339
    )
    .expect("append cli step");
    drop(f);

    let mut t3_f = std::fs::OpenOptions::new()
        .append(true)
        .open(&t3_transcript)
        .expect("open t3 append");
    writeln!(
        t3_f,
        "{{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":1000,\"cache_read_tokens\":500,\"output_tokens\":200}}",
        ts = now_rfc3339
    )
    .expect("append t3 step");
    drop(t3_f);

    let dirty_report = coordinator
        .scan_dirty_paths(&[cli_transcript, t3_transcript])
        .expect("dirty scan");
    assert_eq!(dirty_report.events_inserted, 2);

    let overview_after = storage
        .query_overview(&filter, now_ms)
        .expect("overview after dirty scan");
    assert_eq!(overview_after.total_tokens, 37_000 + 7_300 + 1_700);
}

#[tokio::test]
async fn official_api_auth_pause_persists_short_circuits_and_recovers_for_all_api_plans() {
    use tokvane_collectors::providers::official_api::refresh_provider_balance_with_fetcher_inner;

    let storage = Storage::open_in_memory().expect("in-memory db");
    let creds = MemoryCredentialStore::new();
    creds
        .set_api_key(provider_ids::KIMI_CODE, "sk-kimi-expired")
        .expect("set kimi");
    creds
        .set_api_key(provider_ids::MINIMAX_CODE, "sk-mm-test")
        .expect("set mm");
    creds
        .set_api_key(provider_ids::QCODE, "qot_bad")
        .expect("set qcode");
    creds
        .set_api_key(provider_ids::DEEPSEEK_HARNESS, "sk-ds-bad")
        .expect("set ds");

    let endpoints = BalanceApiEndpoints {
        moonshot_url: "https://api.moonshot.cn/v1/users/me/balance".to_string(),
        moonshot_global_url: "https://api.moonshot.ai/v1/users/me/balance".to_string(),
        kimi_coding_url: "https://api.kimi.com/coding/v1/usages".to_string(),
        deepseek_url: "https://api.deepseek.com/user/balance".to_string(),
        qcode_url: "https://api.qcode.cc/api/v1/usage".to_string(),
        minimax_url: "https://www.minimaxi.com/v1/token_plan/remains".to_string(),
    };

    let mut responses = HashMap::new();
    responses.insert(
        endpoints.kimi_coding_url.clone(),
        (
            401,
            r#"{"error":{"type":"invalid_authentication_error","message":"Invalid API key sk-kimi-SUPERSECRET-LEAK"}}"#
                .to_string(),
        ),
    );
    responses.insert(
        endpoints.minimax_url.clone(),
        (
            200,
            r#"{"base_resp":{"status_code":1002,"status_msg":"rate limit invalid token"}}"#
                .to_string(),
        ),
    );
    responses.insert(
        endpoints.qcode_url.clone(),
        (403, r#"{"message":"forbidden qot_SUPERSECRET_LEAK"}"#.to_string()),
    );
    responses.insert(
        endpoints.deepseek_url.clone(),
        (401, r#"{"error":{"message":"Authentication Fails sk-ds-SUPERSECRET"}}"#.to_string()),
    );

    let fetcher = Arc::new(MockAuthFetcher {
        responses: Mutex::new(responses),
        calls: Mutex::new(Vec::new()),
    });
    let now_ms = 1_763_400_000_000i64;

    // 1. Kimi HTTP 401 -> persists sanitized pause without echoing secret or URL, and short-circuits
    let kimi_err = refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::KIMI_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect_err("kimi 401");
    assert!(kimi_err.to_string().contains("401"));
    assert!(!kimi_err.to_string().contains("SUPERSECRET"));
    let kimi_pause = storage
        .get_cli_auth_paused_reason(provider_ids::KIMI_CODE)
        .expect("read kimi pause")
        .expect("kimi pause present");
    assert!(!kimi_pause.contains("SUPERSECRET"));
    assert!(!kimi_pause.contains(&endpoints.kimi_coding_url));

    let calls_before_short = fetcher.calls.lock().expect("lock").len();
    refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::KIMI_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms + 70_000,
    )
    .await
    .expect_err("kimi paused short-circuit");
    assert_eq!(fetcher.calls.lock().expect("lock").len(), calls_before_short);

    // 2. MiniMax 1002 (rate limit) does NOT pause; 1004 and 2049 DO pause and short-circuit
    refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::MINIMAX_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect_err("minimax 1002");
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::MINIMAX_CODE)
            .expect("read mm pause after 1002"),
        None
    );

    fetcher.responses.lock().expect("lock").insert(
        endpoints.minimax_url.clone(),
        (
            200,
            r#"{"base_resp":{"status_code":1004,"status_msg":"invalid api key sk-mm-SUPERSECRET-LEAK"}}"#.to_string(),
        ),
    );
    refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::MINIMAX_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms + 70_000,
    )
    .await
    .expect_err("minimax 1004");
    let mm_pause = storage
        .get_cli_auth_paused_reason(provider_ids::MINIMAX_CODE)
        .expect("read mm 1004 pause")
        .expect("mm pause present");
    assert!(mm_pause.contains("1004"));
    assert!(!mm_pause.contains("SUPERSECRET"));

    storage
        .set_cli_auth_paused_reason(provider_ids::MINIMAX_CODE, None)
        .expect("clear mm pause");
    fetcher.responses.lock().expect("lock").insert(
        endpoints.minimax_url.clone(),
        (
            200,
            r#"{"base_resp":{"status_code":2049,"status_msg":"invalid api key"}}"#.to_string(),
        ),
    );
    refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::MINIMAX_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms + 140_000,
    )
    .await
    .expect_err("minimax 2049");
    assert!(storage
        .get_cli_auth_paused_reason(provider_ids::MINIMAX_CODE)
        .expect("read mm 2049 pause")
        .is_some_and(|s| s.contains("2049")));

    // Prefix digits like 10040 / 20491 must NEVER match MiniMax 1004 / 2049
    assert!(!tokvane_collectors::is_cli_auth_pause_error(
        provider_ids::MINIMAX_CODE,
        "MiniMax API returned status_code 10040: invalid token"
    ));
    assert!(!tokvane_collectors::is_cli_auth_pause_error(
        provider_ids::MINIMAX_CODE,
        "MiniMax API returned status_code 20491: unauthorized"
    ));
    assert!(tokvane_collectors::is_cli_auth_pause_error(
        provider_ids::MINIMAX_CODE,
        "MiniMax API returned status_code 1004: request rejected"
    ));
    assert!(tokvane_collectors::is_cli_auth_pause_error(
        provider_ids::MINIMAX_CODE,
        "MiniMax API returned status_code 2049: invalid api key"
    ));

    // 3. QCode 403 and DeepSeek 401 persist auth pause
    refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::QCODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect_err("qcode 403");
    assert!(storage
        .get_cli_auth_paused_reason(provider_ids::QCODE)
        .expect("read qcode pause")
        .is_some());

    refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::DEEPSEEK_HARNESS,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms,
    )
    .await
    .expect_err("deepseek 401");
    assert!(storage
        .get_cli_auth_paused_reason(provider_ids::DEEPSEEK_HARNESS)
        .expect("read ds pause")
        .is_some());

    // 4. Stale transient error self-heals on retry and valid response clears pause
    storage
        .set_cli_auth_paused_reason(
            provider_ids::DEEPSEEK_HARNESS,
            Some("Network request failed: timeout"),
        )
        .expect("seed transient pause");
    fetcher.responses.lock().expect("lock").insert(
        endpoints.deepseek_url.clone(),
        (
            200,
            serde_json::json!({
                "is_available": true,
                "balance_infos": [{
                    "currency": "USD",
                    "total_balance": "12.50",
                    "granted_balance": "0.00",
                    "topped_up_balance": "12.50"
                }]
            })
            .to_string(),
        ),
    );
    let ds_ok = refresh_provider_balance_with_fetcher_inner(
        &storage,
        provider_ids::DEEPSEEK_HARNESS,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms + 210_000,
        true,
    )
    .await
    .expect("deepseek recovery succeeds");
    assert!(!ds_ok.from_cache);
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::DEEPSEEK_HARNESS)
            .expect("ds pause cleared"),
        None
    );

    // 5. Moonshot candidate fallback: transport error on .cn + 401 on .ai must NOT trigger pause
    storage
        .set_cli_auth_paused_reason(provider_ids::KIMI_CODE, None)
        .expect("clear kimi pause");
    creds
        .set_api_key(provider_ids::KIMI_CODE, "sk-moonshot-fallback")
        .expect("set moonshot key");
    {
        let mut map = fetcher.responses.lock().expect("lock");
        map.remove(&endpoints.moonshot_url); // returns transport Err in MockAuthFetcher
        map.insert(
            endpoints.moonshot_global_url.clone(),
            (401, r#"{"error":{"message":"invalid key"}}"#.to_string()),
        );
    }
    refresh_provider_balance_with_fetcher(
        &storage,
        provider_ids::KIMI_CODE,
        &creds,
        fetcher.as_ref(),
        &endpoints,
        now_ms + 280_000,
    )
    .await
    .expect_err("moonshot fallback error");
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::KIMI_CODE)
            .expect("mixed transient + 401 must not persist pause"),
        None
    );
}

#[tokio::test]
async fn stale_in_flight_refresh_does_not_overwrite_newer_auth_epoch() {
    use tokvane_collectors::providers::official_api::refresh_provider_balance_with_fetcher_inner;
    use tokvane_collectors::{bump_provider_auth_epoch, current_provider_auth_epoch};

    struct BlockingFetcher {
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        status: u16,
        body: String,
    }

    impl AuthHttpFetcher for BlockingFetcher {
        fn fetch_bearer_get<'a>(
            &'a self,
            _url: &'a str,
            _bearer_token: &'a str,
        ) -> tokvane_collectors::providers::official_api::BoxFuture<
            'a,
            Result<(u16, String), String>,
        > {
            Box::pin(async move {
                self.started.notify_one();
                self.release.notified().await;
                Ok((self.status, self.body.clone()))
            })
        }
    }

    let storage = Storage::open_in_memory().expect("in-memory db");
    let creds = MemoryCredentialStore::new();
    creds
        .set_api_key(provider_ids::DEEPSEEK_HARNESS, "sk-ds-old")
        .expect("set ds key");
    let endpoints = BalanceApiEndpoints::default();
    let now_ms = 1_763_450_000_000i64;

    // Case 1: Slow background 401 started on old key must not re-pause after user saves valid key
    let started1 = Arc::new(tokio::sync::Notify::new());
    let release1 = Arc::new(tokio::sync::Notify::new());
    let stale_401_fetcher = BlockingFetcher {
        started: Arc::clone(&started1),
        release: Arc::clone(&release1),
        status: 401,
        body: r#"{"error":{"message":"old key invalid"}}"#.to_string(),
    };

    let storage_bg = storage.clone();
    let creds_bg = creds.clone();
    let endpoints_bg = endpoints.clone();
    let stale_task = tokio::spawn(async move {
        refresh_provider_balance_with_fetcher_inner(
            &storage_bg,
            provider_ids::DEEPSEEK_HARNESS,
            &creds_bg,
            &stale_401_fetcher,
            &endpoints_bg,
            now_ms,
            true,
        )
        .await
    });

    started1.notified().await;

    // User updates key -> bumps epoch, saves valid balance
    creds
        .set_api_key(provider_ids::DEEPSEEK_HARNESS, "sk-ds-fresh")
        .expect("update ds key");
    storage
        .set_cli_auth_paused_reason(provider_ids::DEEPSEEK_HARNESS, None)
        .expect("clear pause");
    let epoch_after_save = bump_provider_auth_epoch(provider_ids::DEEPSEEK_HARNESS);
    let mut ok_map = HashMap::new();
    ok_map.insert(
        endpoints.deepseek_url.clone(),
        (
            200,
            serde_json::json!({
                "is_available": true,
                "balance_infos": [{
                    "currency": "USD",
                    "total_balance": "25.00",
                    "granted_balance": "0.00",
                    "topped_up_balance": "25.00"
                }]
            })
            .to_string(),
        ),
    );
    let ok_fetcher = MockAuthFetcher {
        responses: Mutex::new(ok_map),
        calls: Mutex::new(Vec::new()),
    };
    refresh_provider_balance_with_fetcher_inner(
        &storage,
        provider_ids::DEEPSEEK_HARNESS,
        &creds,
        &ok_fetcher,
        &endpoints,
        now_ms + 1_000,
        true,
    )
    .await
    .expect("fresh key refresh succeeds");
    assert_eq!(
        current_provider_auth_epoch(provider_ids::DEEPSEEK_HARNESS),
        epoch_after_save
    );

    release1.notify_one();
    let stale_res = stale_task.await.expect("join stale task");
    assert!(stale_res.is_err());
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::DEEPSEEK_HARNESS)
            .expect("pause must remain cleared"),
        None
    );

    // Case 2: Slow background 200 started before auth failure must not clear a newer pause
    let started2 = Arc::new(tokio::sync::Notify::new());
    let release2 = Arc::new(tokio::sync::Notify::new());
    let stale_200_fetcher = BlockingFetcher {
        started: Arc::clone(&started2),
        release: Arc::clone(&release2),
        status: 200,
        body: serde_json::json!({
            "is_available": true,
            "balance_infos": [{
                "currency": "USD",
                "total_balance": "25.00",
                "granted_balance": "0.00",
                "topped_up_balance": "25.00"
            }]
        })
        .to_string(),
    };
    let storage_bg2 = storage.clone();
    let creds_bg2 = creds.clone();
    let endpoints_bg2 = endpoints.clone();
    let stale_ok_task = tokio::spawn(async move {
        refresh_provider_balance_with_fetcher_inner(
            &storage_bg2,
            provider_ids::DEEPSEEK_HARNESS,
            &creds_bg2,
            &stale_200_fetcher,
            &endpoints_bg2,
            now_ms + 2_000,
            true,
        )
        .await
    });

    started2.notified().await;
    bump_provider_auth_epoch(provider_ids::DEEPSEEK_HARNESS);
    let pause_reason = "deepseek_harness 官方接口返回 HTTP 401: authentication failed";
    storage
        .set_cli_auth_paused_reason(provider_ids::DEEPSEEK_HARNESS, Some(pause_reason))
        .expect("persist newer pause");

    release2.notify_one();
    let stale_ok_res = stale_ok_task.await.expect("join stale ok task");
    assert!(stale_ok_res.is_err());
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::DEEPSEEK_HARNESS)
            .expect("newer pause must stay active")
            .as_deref(),
        Some(pause_reason)
    );

    // Case 3: Credential-read race (epoch bumps while reading old key before HTTP runs)
    struct EpochBumpingCredStore {
        key: String,
    }

    impl CredentialManager for EpochBumpingCredStore {
        fn set_api_key(
            &self,
            _provider_id: &str,
            _api_key: &str,
        ) -> tokvane_collectors::CollectorResult<()> {
            Ok(())
        }
        fn get_api_key(
            &self,
            provider_id: &str,
        ) -> tokvane_collectors::CollectorResult<Option<String>> {
            bump_provider_auth_epoch(provider_id);
            Ok(Some(self.key.clone()))
        }
        fn delete_api_key(&self, _provider_id: &str) -> tokvane_collectors::CollectorResult<()> {
            Ok(())
        }
        fn has_api_key(&self, _provider_id: &str) -> tokvane_collectors::CollectorResult<bool> {
            Ok(true)
        }
    }

    storage
        .set_cli_auth_paused_reason(provider_ids::DEEPSEEK_HARNESS, None)
        .expect("clear ds pause for case 3");
    let mut bad_map_c3 = HashMap::new();
    bad_map_c3.insert(
        endpoints.deepseek_url.clone(),
        (401, r#"{"error":{"message":"stale"}}"#.to_string()),
    );
    let fetcher_c3 = MockAuthFetcher {
        responses: Mutex::new(bad_map_c3),
        calls: Mutex::new(Vec::new()),
    };
    let cred_bumper = EpochBumpingCredStore {
        key: "sk-ds-stale".to_string(),
    };
    let stale_cred_res = refresh_provider_balance_with_fetcher_inner(
        &storage,
        provider_ids::DEEPSEEK_HARNESS,
        &cred_bumper,
        &fetcher_c3,
        &endpoints,
        now_ms + 3_000,
        true,
    )
    .await;
    assert!(stale_cred_res.is_err());
    assert!(fetcher_c3.calls.lock().expect("lock").is_empty());
    assert_eq!(
        storage
            .get_cli_auth_paused_reason(provider_ids::DEEPSEEK_HARNESS)
            .expect("cred read race must not persist pause"),
        None
    );

    // Case 4: Kimi `/me` profile fetch race must not persist stale tier_hint
    struct KimiMeBlockingFetcher {
        me_started: Arc<tokio::sync::Notify>,
        me_release: Arc<tokio::sync::Notify>,
    }

    impl AuthHttpFetcher for KimiMeBlockingFetcher {
        fn fetch_bearer_get<'a>(
            &'a self,
            url: &'a str,
            _bearer_token: &'a str,
        ) -> tokvane_collectors::providers::official_api::BoxFuture<
            'a,
            Result<(u16, String), String>,
        > {
            let u = url.to_string();
            Box::pin(async move {
                if u.ends_with("/me") {
                    self.me_started.notify_one();
                    self.me_release.notified().await;
                    return Ok((
                        200,
                        r#"{"user_level_name":"LEVEL_OLD_STALE"}"#.to_string(),
                    ));
                }
                Ok((
                    200,
                    serde_json::json!({
                        "usage": { "limit": "100", "used": "10" },
                        "limits": []
                    })
                    .to_string(),
                ))
            })
        }
    }

    creds
        .set_api_key(provider_ids::KIMI_CODE, "sk-kimi-me-race")
        .expect("set kimi key");
    let me_started = Arc::new(tokio::sync::Notify::new());
    let me_release = Arc::new(tokio::sync::Notify::new());
    let kimi_me_fetcher = KimiMeBlockingFetcher {
        me_started: Arc::clone(&me_started),
        me_release: Arc::clone(&me_release),
    };
    let storage_c4 = storage.clone();
    let creds_c4 = creds.clone();
    let ep_c4 = endpoints.clone();
    let me_task = tokio::spawn(async move {
        refresh_provider_balance_with_fetcher_inner(
            &storage_c4,
            provider_ids::KIMI_CODE,
            &creds_c4,
            &kimi_me_fetcher,
            &ep_c4,
            now_ms + 4_000,
            true,
        )
        .await
    });
    me_started.notified().await;
    bump_provider_auth_epoch(provider_ids::KIMI_CODE);
    me_release.notify_one();
    let stale_me_res = me_task.await.expect("join me task");
    assert!(stale_me_res.is_err());
    let obs_after_me = storage.list_observed_rate_limits().expect("read rate limits");
    assert!(
        !obs_after_me
            .iter()
            .any(|w| w.provider_id == provider_ids::KIMI_CODE && w.window_name == "tier_hint"),
        "superseded /me must not leak stale tier_hint into SQLite"
    );
}

/// A Kimi coding key is replaced by an ordinary Moonshot key, which has a balance but no plan.
#[tokio::test]
async fn kimi_plan_ends_with_its_key() {
    struct Kimi;
    impl AuthHttpFetcher for Kimi {
        fn fetch_bearer_get<'a>(
            &'a self,
            url: &'a str,
            _bearer_token: &'a str,
        ) -> tokvane_collectors::providers::official_api::BoxFuture<
            'a,
            Result<(u16, String), String>,
        > {
            let body = if url.ends_with("/me") {
                serde_json::json!({ "user_level_name": "Allegro" })
            } else if url.contains("/coding/") {
                serde_json::json!({ "usage": { "limit": "100", "used": "10" }, "limits": [] })
            } else {
                serde_json::json!({ "code": 0, "data": { "available_balance": 12.5, "voucher_balance": 0, "cash_balance": 12.5 } })
            };
            Box::pin(async move { Ok((200, body.to_string())) })
        }
    }

    let storage = Storage::open_in_memory().expect("db");
    let creds = MemoryCredentialStore::new();
    let endpoints = BalanceApiEndpoints::default();
    let now_ms = chrono::Utc::now().timestamp_millis() - 60_000;
    let mut fees = Vec::new();
    for (key, at) in [("sk-kimi-a", now_ms), ("sk-moonshot-b", now_ms + 1_000), ("sk-kimi-a", now_ms + 2_000)] {
        creds.set_api_key(provider_ids::KIMI_CODE, key).expect("key");
        tokvane_collectors::providers::official_api::refresh_provider_balance_with_fetcher_inner(
            &storage,
            provider_ids::KIMI_CODE,
            &creds,
            &Kimi,
            &endpoints,
            at,
            true,
        )
        .await
        .expect("refresh");
        let plans = storage.list_subscription_plans().expect("plans");
        fees.push(plans.iter().map(|p| p.monthly_fee_micro_usd).sum::<i64>());
        let sent = storage.build_sync_envelope_v1(0, at).expect("envelope").subscription_snapshots;
        assert_eq!(sent.is_empty(), key == "sk-moonshot-b");
    }
    assert!(fees[0] > 0);
    assert_eq!(fees, [fees[0], 0, fees[0]]);

    // 0.5.16 did not track accounts, and kept the plan level when the key was deleted.
    for is_key_deleted in [false, true] {
        let storage = Storage::open_in_memory().expect("db");
        let mut window = tokvane_core::pricing::kimi_profile_tier_hint(provider_ids::KIMI_CODE, "Allegro", now_ms);
        storage.upsert_observed_rate_limits(&[window.clone()]).expect("level");
        if !is_key_deleted {
            window.window_name = "7d".to_string();
            window.source = Some("official_api".to_string());
            storage.upsert_observed_rate_limits(&[window]).expect("window");
        }
        assert_eq!(storage.list_subscription_plans().expect("plans")[0].monthly_fee_micro_usd, fees[0]);
        creds.set_api_key(provider_ids::KIMI_CODE, "sk-moonshot-b").expect("key");
        for at in [now_ms + 1_000, now_ms + 2_000] {
            tokvane_collectors::providers::official_api::refresh_provider_balance_with_fetcher_inner(
                &storage,
                provider_ids::KIMI_CODE,
                &creds,
                &Kimi,
                &endpoints,
                at,
                true,
            )
            .await
            .expect("refresh");
            assert!(storage.list_subscription_plans().expect("plans").is_empty());
        }
    }
}

/// Credential store that refuses one value, like a keychain prompt the user denied.
struct FailingPassphraseStore {
    inner: Arc<MemoryCredentialStore>,
    rejected: String,
}

impl tokvane_collectors::CredentialManager for FailingPassphraseStore {
    fn set_api_key(&self, id: &str, value: &str) -> tokvane_collectors::CollectorResult<()> {
        if value == self.rejected {
            return Err(tokvane_collectors::CollectorError::Credential(
                "denied".to_string(),
            ));
        }
        self.inner.set_api_key(id, value)
    }
    fn get_api_key(&self, id: &str) -> tokvane_collectors::CollectorResult<Option<String>> {
        self.inner.get_api_key(id)
    }
    fn delete_api_key(&self, id: &str) -> tokvane_collectors::CollectorResult<()> {
        self.inner.delete_api_key(id)
    }
    fn has_api_key(&self, id: &str) -> tokvane_collectors::CollectorResult<bool> {
        self.inner.has_api_key(id)
    }
}

#[tokio::test]
async fn pairing_link_connects_a_device_that_previously_used_another_worker() {
    use tokvane_collectors::{
        apply_sync_pairing, build_sync_pairing_uri, parse_sync_pairing_link, set_sync_credentials,
        CredentialManager, SyncClientHandle, SyncHttpTransport, SYNC_BEARER_TOKEN_KEY,
        SYNC_E2EE_PASSPHRASE_KEY,
    };

    let hub = |token: &str, first_seq: usize| {
        Arc::new(MockWorkerTransportState {
            expected_token: token.to_string(),
            next_seq: AtomicUsize::new(first_seq),
            ..Default::default()
        })
    };
    let transport = |state: &Arc<MockWorkerTransportState>| -> Arc<dyn SyncHttpTransport> {
        Arc::new(MockWorkerTransport {
            state: Arc::clone(state),
        })
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let (url, token, pass) = ("https://hub.example.workers.dev", "hub+token/1=", "two words");

    // Device A set the Worker up and has already uploaded its history.
    let new_hub = hub(token, 0);
    let storage_a = Storage::open_in_memory().expect("db a");
    seed_device_usage_event(&storage_a, "ev-pair-a", 7_000, now_ms - 60_000);
    let creds_a = MemoryCredentialStore::new();
    set_sync_credentials(&creds_a, Some(token), Some(pass)).expect("creds a");
    storage_a
        .update_sync_config_state(true, Some(url), true, None)
        .expect("cfg a");
    tokvane_collectors::run_sync_cycle_with_transport(
        &storage_a,
        &creds_a,
        transport(&new_hub).as_ref(),
        true,
    )
    .await
    .expect("a push");

    // Device B used a different Worker whose watermarks are far ahead of the new one.
    let old_hub = hub("old-token", 1_000_000);
    let storage_b = Storage::open_in_memory().expect("db b");
    seed_device_usage_event(&storage_b, "ev-pair-b", 3_000, now_ms - 60_000);
    let creds_b = Arc::new(MemoryCredentialStore::new());
    set_sync_credentials(creds_b.as_ref(), Some("old-token"), Some("old-pass")).expect("creds b");
    storage_b
        .update_sync_config_state(true, Some("https://old.example.workers.dev"), true, None)
        .expect("cfg b");
    tokvane_collectors::run_sync_cycle_with_transport(
        &storage_b,
        creds_b.as_ref(),
        transport(&old_hub).as_ref(),
        true,
    )
    .await
    .expect("b old push");
    storage_b
        .record_sync_pull_success(1_000_000_000, now_ms)
        .expect("old watermark");
    let old_cfg = storage_b.get_sync_config_state().expect("old cfg");
    assert!(old_cfg.last_pull_watermark_ms >= 1_000_000_000);

    // A link without the passphrase must leave the working configuration untouched.
    let incomplete = build_sync_pairing_uri(url, token, true, None).expect("uri");
    let incomplete = parse_sync_pairing_link(&incomplete).expect("parse incomplete");
    assert!(apply_sync_pairing(&storage_b, creds_b.as_ref(), &incomplete).is_err());
    let untouched = storage_b.get_sync_config_state().expect("cfg");
    assert_eq!(
        untouched.worker_url.as_deref(),
        Some("https://old.example.workers.dev")
    );
    assert_eq!(
        untouched.last_pull_watermark_ms,
        old_cfg.last_pull_watermark_ms
    );
    assert_eq!(
        creds_b.get_api_key(SYNC_BEARER_TOKEN_KEY).expect("tok").as_deref(),
        Some("old-token")
    );

    // So must a link whose token the Worker rejects, and a credential store that fails halfway.
    let credentials: Arc<dyn CredentialManager> = creds_b.clone();
    let client = SyncClientHandle::with_transport(storage_b.clone(), credentials, transport(&new_hub));
    let revoked = build_sync_pairing_uri(url, "revoked", true, Some(pass)).expect("uri");
    assert!(client
        .connect_pairing(parse_sync_pairing_link(&revoked).expect("parse revoked"))
        .await
        .is_err());
    let complete = build_sync_pairing_uri(url, token, true, Some(pass)).expect("uri");
    let failing = FailingPassphraseStore {
        inner: creds_b.clone(),
        rejected: pass.to_string(),
    };
    assert!(apply_sync_pairing(
        &storage_b,
        &failing,
        &parse_sync_pairing_link(&complete).expect("parse complete")
    )
    .is_err());
    let untouched = storage_b.get_sync_config_state().expect("cfg");
    assert_eq!(
        untouched.worker_url.as_deref(),
        Some("https://old.example.workers.dev")
    );
    assert_eq!(
        creds_b.get_api_key(SYNC_BEARER_TOKEN_KEY).expect("tok").as_deref(),
        Some("old-token")
    );
    assert_eq!(
        creds_b.get_api_key(SYNC_E2EE_PASSPHRASE_KEY).expect("pass").as_deref(),
        Some("old-pass")
    );

    // One complete link is all device B needs.
    let uri = complete;
    client
        .connect_pairing(parse_sync_pairing_link(&uri).expect("parse"))
        .await
        .expect("connect");
    let report = client.trigger_now().await.expect("first sync");
    assert!(report.applied_hourly_buckets >= 1, "B must receive A's history");
    assert!(report.pushed_hourly_deltas >= 1, "B must upload its own history");
    assert_eq!(
        creds_b.get_api_key(SYNC_E2EE_PASSPHRASE_KEY).expect("pass").as_deref(),
        Some(pass)
    );

    // ...and device A sees B on its next cycle.
    let back = tokvane_collectors::run_sync_cycle_with_transport(
        &storage_a,
        &creds_a,
        transport(&new_hub).as_ref(),
        false,
    )
    .await
    .expect("a pull");
    assert!(back.applied_hourly_buckets >= 1);

    // Re-applying the same link keeps the pull position: no Worker change, no re-download.
    let before = storage_b.get_sync_config_state().expect("cfg").last_pull_watermark_ms;
    client
        .connect_pairing(parse_sync_pairing_link(&uri).expect("parse"))
        .await
        .expect("reconnect");
    assert_eq!(
        storage_b.get_sync_config_state().expect("cfg").last_pull_watermark_ms,
        before
    );
}

/// Requests `viewer` currently shows for the device behind `source`.
fn requests_seen(viewer: &Storage, source: &Storage) -> i64 {
    let filter = AnalyticsFilter {
        start_ms: 0,
        end_ms: i64::MAX / 2,
        all_time: true,
        device_id: Some(source.local_device().expect("device").device_id),
        provider_id: None,
        tz_offset_minutes: 0,
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let tokens = viewer.query_overview(&filter, now_ms).expect("overview").total_tokens;
    tokens / 650 // What `seed_device_usage_event` adds with 100 input tokens.
}

async fn live_numbers_follow_the_viewer(passphrase: Option<&str>) {
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "live-secret".to_string(),
        live_channel: AtomicBool::new(true),
        ..Default::default()
    });
    let uploads = || hub.raw_push_bodies.lock().expect("raw bodies").len();
    let live = || hub.live_usage.lock().expect("live usage").len();
    let millis = std::time::Duration::from_millis;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let (source, client_a) = start_syncing_desktop_with(&hub, passphrase);
    let (viewer, client_b) = start_syncing_desktop_with(&hub, passphrase);
    let change = |id: &str| {
        seed_device_usage_event(&source, id, 100, now_ms - 1_000);
        client_a.notify_local_change();
    };
    tokio::time::sleep(millis(120_000)).await;

    // Nobody is looking: only the regular upload runs, and the viewer still gets it.
    change("ev-unwatched");
    tokio::time::sleep(millis(30_000)).await;
    assert_eq!(live(), 0);
    assert_eq!(requests_seen(&viewer, &source), 1);

    // The minute until the next upload has just begun; opening the app shows the gap at once.
    change("ev-waiting");
    tokio::time::sleep(millis(1_000)).await;
    assert_eq!(requests_seen(&viewer, &source), 1);
    let uploads_before = uploads();
    let pulled_before = viewer.get_sync_config_state().expect("cfg").last_pull_watermark_ms;
    client_b.set_viewing(true);
    tokio::time::sleep(millis(500)).await;
    assert_eq!(requests_seen(&viewer, &source), 2);

    tokio::time::sleep(millis(2_000)).await;
    change("ev-watched");
    tokio::time::sleep(millis(500)).await;
    assert_eq!(requests_seen(&viewer, &source), 3);
    assert_eq!(uploads(), uploads_before, "live numbers need no upload");
    assert_eq!(
        viewer.get_sync_config_state().expect("cfg").last_pull_watermark_ms,
        pulled_before,
        "live numbers must not skip stored ones"
    );

    // Constant changes are bundled, and the last one always arrives.
    let live_before = live();
    for i in 0..100 {
        change(&format!("ev-burst-{i}"));
        tokio::time::sleep(millis(200)).await;
    }
    tokio::time::sleep(millis(2_000)).await;
    let sent = live() - live_before;
    assert!((8..=12).contains(&sent), "{sent} live messages in 20 seconds");
    assert_eq!(requests_seen(&viewer, &source), 103);

    // A change that alters no number, and any change after the viewer left, stay quiet.
    client_a.notify_local_change();
    tokio::time::sleep(millis(60_000)).await;
    let live_before = live();
    client_a.notify_local_change();
    client_b.set_viewing(false);
    tokio::time::sleep(millis(1_000)).await;
    change("ev-after");
    tokio::time::sleep(millis(90_000)).await;
    assert!(live() - live_before <= 1);
    assert_eq!(requests_seen(&viewer, &source), 104, "the regular upload brings it");

    let messages = hub.live_usage.lock().expect("live usage").join("\n");
    assert!(hub.sse_txs.lock().expect("sse lock").is_empty(), "the live channel suffices");
    assert!(!messages.contains("secret-session") && !messages.contains("private-secret"));
    assert_eq!(messages.contains("claude"), passphrase.is_none());
    client_a.shutdown();
    client_b.shutdown();
}

#[tokio::test(start_paused = true)]
async fn live_numbers_reach_a_viewer_within_seconds() {
    live_numbers_follow_the_viewer(None).await;
}

#[tokio::test(start_paused = true)]
async fn live_numbers_are_encrypted_when_sync_is() {
    live_numbers_follow_the_viewer(Some("correct horse battery")).await;
}

/// Two desktops on one Worker with the live channel; the second one is being looked at.
async fn source_and_viewer() -> (
    Arc<MockWorkerTransportState>,
    (Storage, tokvane_collectors::SyncClientHandle),
    (Storage, tokvane_collectors::SyncClientHandle),
) {
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "live-secret".to_string(),
        live_channel: AtomicBool::new(true),
        ..Default::default()
    });
    let source = start_syncing_desktop(&hub);
    let viewer = start_syncing_desktop(&hub);
    viewer.1.set_viewing(true);
    tokio::time::sleep(std::time::Duration::from_secs(120)).await;
    (hub, source, viewer)
}

/// A new reading of the quota window `start_syncing_desktop` created, later than everything so far.
fn change_quota(storage: &Storage, used_percent: f64) {
    // Paused time does not move the wall clock that timestamps come from.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let resets_at_ms = storage.list_observed_rate_limits().expect("limits")[0].resets_at_ms;
    let now_ms = chrono::Utc::now().timestamp_millis();
    observe_quota(storage, used_percent, resets_at_ms.expect("reset"), now_ms);
}

fn quota_seen(viewer: &Storage) -> f64 {
    viewer.list_remote_subscription_snapshots().expect("snapshots")[0].used_percent
}

#[tokio::test(start_paused = true)]
async fn a_slow_pull_does_not_undo_live_numbers() {
    let (hub, (source, client_a), (viewer, client_b)) = source_and_viewer().await;
    let seconds = std::time::Duration::from_secs;

    // The viewer is still receiving the stored copy while newer numbers arrive live.
    hub.pull_delay_secs.store(4, Ordering::SeqCst);
    source.request_full_rollup_push(0).expect("full push");
    let uploading = client_a.clone();
    let upload = tokio::spawn(async move { uploading.trigger_now().await });
    tokio::time::sleep(seconds(1)).await;
    // Paused time does not move the wall clock: without this the usage can carry the same millisecond
    // as the upload that is still running, and count as part of it.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let now_ms = chrono::Utc::now().timestamp_millis();
    seed_device_usage_event(&source, "ev-live", 100, now_ms - 1_000);
    change_quota(&source, 40.0);
    client_a.notify_local_change();
    tokio::time::sleep(seconds(2)).await;
    for second in 3..70 {
        let seen = (requests_seen(&viewer, &source), quota_seen(&viewer));
        assert_eq!(seen, (1, 40.0), "after {second} s");
        tokio::time::sleep(seconds(1)).await;
    }
    upload.await.expect("task").expect("upload");
    client_a.shutdown();
    client_b.shutdown();
}

#[tokio::test(start_paused = true)]
async fn a_quota_that_returns_to_its_stored_value_is_corrected_everywhere() {
    let (_hub, (source, client_a), (viewer, client_b)) = source_and_viewer().await;
    let seconds = std::time::Duration::from_secs;

    // Right after an upload, so the detour is only ever sent live.
    client_a.trigger_now().await.expect("upload");
    change_quota(&source, 40.0);
    client_a.notify_local_change();
    tokio::time::sleep(seconds(3)).await;
    assert_eq!(quota_seen(&viewer), 40.0);
    client_b.set_viewing(false);
    tokio::time::sleep(seconds(1)).await;
    change_quota(&source, 32.0);
    client_a.notify_local_change();
    tokio::time::sleep(seconds(90)).await;
    assert_eq!(quota_seen(&viewer), 32.0);
    client_a.shutdown();
    client_b.shutdown();
}

#[tokio::test(start_paused = true)]
async fn a_failed_pull_is_repeated_without_another_announcement() {
    for live in [true, false] {
        let hub = Arc::new(MockWorkerTransportState {
            expected_token: "retry-secret".to_string(),
            live_channel: AtomicBool::new(live),
            ..Default::default()
        });
        let seconds = std::time::Duration::from_secs;
        let (source, client_a) = start_syncing_desktop(&hub);
        let (viewer, client_b) = start_syncing_desktop(&hub);
        tokio::time::sleep(seconds(120)).await;

        hub.failing_pulls.store(true, Ordering::SeqCst);
        let now_ms = chrono::Utc::now().timestamp_millis();
        seed_device_usage_event(&source, "ev", 100, now_ms - 1_000);
        client_a.notify_local_change();
        tokio::time::sleep(seconds(10)).await;
        hub.failing_pulls.store(false, Ordering::SeqCst);
        assert_eq!(requests_seen(&viewer, &source), 0);
        tokio::time::sleep(seconds(60)).await;
        assert_eq!(requests_seen(&viewer, &source), 1, "live channel: {live}");
        client_a.shutdown();
        client_b.shutdown();
    }
}

#[tokio::test(start_paused = true)]
async fn the_live_channel_survives_outages() {
    for (refused, uses_event_stream) in [(1, false), (3, true)] {
        let hub = Arc::new(MockWorkerTransportState {
            expected_token: "outage-secret".to_string(),
            live_channel: AtomicBool::new(true),
            refused_live: AtomicUsize::new(refused),
            ..Default::default()
        });
        let (_storage, client) = start_syncing_desktop(&hub);
        let connected = || !hub.live_peers.lock().expect("peers lock").is_empty();
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        assert_eq!(hub.sse_txs.lock().expect("sse lock").len() == 1, uses_event_stream);
        assert_eq!(connected(), !uses_event_stream);
        // A healthy event stream must not keep the device off the live channel for good.
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_secs(25)).await;
            for tx in hub.sse_txs.lock().expect("sse lock").iter() {
                let _ = tx.send(b": keepalive\n\n".to_vec());
            }
        }
        assert!(connected());
        client.shutdown();
    }
}

/// Moves to another Worker while the background task is reading the credentials of the first one.
struct SwitchingCredentials {
    storage: Storage,
    client: Mutex<Option<tokvane_collectors::SyncClientHandle>>,
}

impl CredentialManager for SwitchingCredentials {
    fn set_api_key(&self, _: &str, _: &str) -> tokvane_collectors::CollectorResult<()> {
        unreachable!()
    }
    fn get_api_key(&self, _: &str) -> tokvane_collectors::CollectorResult<Option<String>> {
        if let Some(client) = self.client.lock().expect("client lock").take() {
            self.storage
                .update_sync_config_state(true, Some("https://new.example"), false, None)
                .expect("switch");
            client.reconfigure();
        }
        Ok(Some("switch-secret".to_string()))
    }
    fn delete_api_key(&self, _: &str) -> tokvane_collectors::CollectorResult<()> {
        unreachable!()
    }
    fn has_api_key(&self, _: &str) -> tokvane_collectors::CollectorResult<bool> {
        Ok(true)
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_never_outlives_the_settings_it_was_opened_with() {
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "switch-secret".to_string(),
        live_channel: AtomicBool::new(true),
        ..Default::default()
    });
    let storage = Storage::open_in_memory().expect("db");
    storage
        .update_sync_config_state(true, Some("https://old.example"), false, None)
        .expect("cfg");
    let credentials = Arc::new(SwitchingCredentials {
        storage: storage.clone(),
        client: Mutex::new(None),
    });
    let client = tokvane_collectors::SyncClientHandle::with_transport(
        storage.clone(),
        credentials.clone(),
        Arc::new(MockWorkerTransport { state: Arc::clone(&hub) }),
    );
    *credentials.client.lock().expect("client lock") = Some(client.clone());
    client.start_background(|_| {});
    tokio::time::sleep(std::time::Duration::from_secs(90)).await;
    let opened = hub.live_urls.lock().expect("urls lock").clone();
    assert!(opened.last().expect("connected").starts_with("https://new.example/"));
    let outdated_open = |hub: &MockWorkerTransportState| {
        let peers = hub.live_peers.lock().expect("peers lock");
        peers.iter().zip(&opened).any(|(peer, url)| {
            !url.starts_with("https://new.example/") && !peer.tx.is_closed()
        })
    };
    assert!(!outdated_open(&hub));

    // Closed as soon as a change begins, reopened only once it is complete.
    let guard = client.lock_configuration().await;
    tokio::time::sleep(std::time::Duration::from_secs(90)).await;
    let open = || hub.live_peers.lock().expect("peers lock").iter().any(|p| !p.tx.is_closed());
    assert!(!open());
    assert_eq!(hub.live_urls.lock().expect("urls lock").len(), opened.len());
    drop(guard);
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert!(open());
    client.shutdown();
}

/// Commits a change stamped before the running upload while that upload is on its way.
struct LateCommitTransport {
    worker: MockWorkerTransport,
    db: PathBuf,
    late: AtomicBool,
}

impl tokvane_collectors::SyncHttpTransport for LateCommitTransport {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
        json_body: &'a str,
    ) -> tokvane_collectors::SyncBoxFuture<'a, tokvane_collectors::CollectorResult<(u16, String)>>
    {
        if self.late.swap(false, Ordering::SeqCst) {
            let body: serde_json::Value = serde_json::from_str(json_body).expect("push body");
            rusqlite::Connection::open(&self.db)
                .and_then(|conn| {
                    conn.execute(
                        "UPDATE usage_hourly_rollups
                         SET request_count = request_count + 1, updated_at_ms = ?1",
                        [body["envelope"]["generated_at_ms"].as_i64()],
                    )
                })
                .expect("late commit");
        }
        self.worker.post_json(url, bearer_token, json_body)
    }

    fn get_with_bearer<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> tokvane_collectors::SyncBoxFuture<'a, tokvane_collectors::CollectorResult<(u16, String)>>
    {
        self.worker.get_with_bearer(url, bearer_token)
    }

    fn open_sse_stream<'a>(
        &'a self,
        url: &'a str,
        bearer_token: &'a str,
    ) -> tokvane_collectors::SyncBoxFuture<
        'a,
        tokvane_collectors::CollectorResult<(u16, Box<dyn tokvane_collectors::SseByteStream>)>,
    > {
        self.worker.open_sse_stream(url, bearer_token)
    }
}

#[tokio::test]
async fn a_change_committed_during_an_upload_is_sent_by_the_next_one() {
    let dir = tempdir().expect("dir");
    let db = dir.path().join("late.sqlite");
    let hub = Arc::new(MockWorkerTransportState {
        expected_token: "late-secret".to_string(),
        ..Default::default()
    });
    let storage = Storage::open_file(&db).expect("db");
    storage
        .update_sync_config_state(true, Some("https://sync.example.workers.dev"), false, None)
        .expect("cfg");
    let creds = Arc::new(MemoryCredentialStore::new());
    tokvane_collectors::set_sync_credentials(creds.as_ref(), Some("late-secret"), None)
        .expect("creds");
    let client = tokvane_collectors::SyncClientHandle::with_transport(
        storage.clone(),
        creds,
        Arc::new(LateCommitTransport {
            worker: MockWorkerTransport { state: Arc::clone(&hub) },
            db,
            late: AtomicBool::new(true),
        }),
    );
    seed_device_usage_event(&storage, "ev", 100, chrono::Utc::now().timestamp_millis() - 1_000);
    for expected in [1, 2] {
        client.trigger_now().await.expect("sync");
        let device_id = storage.local_device().expect("device").device_id;
        let devices = hub.plaintext_devices.lock().expect("pt lock");
        let stored = devices[&device_id].hourly.values().next().expect("bucket").1.clone();
        assert_eq!(stored["request_count"], expected);
    }
}

/// Credential store whose `budget`-th change and all later ones fail.
struct BrokenCredentials {
    inner: MemoryCredentialStore,
    budget: AtomicUsize,
}

impl BrokenCredentials {
    fn spend(&self) -> tokvane_collectors::CollectorResult<()> {
        self.budget
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
            .map(|_| ())
            .map_err(|_| tokvane_collectors::CollectorError::Credential("denied".to_string()))
    }
}

impl CredentialManager for BrokenCredentials {
    fn set_api_key(&self, id: &str, value: &str) -> tokvane_collectors::CollectorResult<()> {
        self.spend()?;
        self.inner.set_api_key(id, value)
    }
    fn get_api_key(&self, id: &str) -> tokvane_collectors::CollectorResult<Option<String>> {
        self.inner.get_api_key(id)
    }
    fn delete_api_key(&self, id: &str) -> tokvane_collectors::CollectorResult<()> {
        self.spend()?;
        self.inner.delete_api_key(id)
    }
    fn has_api_key(&self, id: &str) -> tokvane_collectors::CollectorResult<bool> {
        self.inner.has_api_key(id)
    }
}

#[tokio::test(start_paused = true)]
async fn a_token_is_only_ever_sent_to_its_own_worker() {
    use tokvane_collectors::{
        save_sync_connection, SyncConnection, SYNC_BEARER_TOKEN_KEY, SYNC_E2EE_PASSPHRASE_KEY,
    };

    let seconds = std::time::Duration::from_secs;
    let text = |value: &str| Some(value.to_string());
    let old = SyncConnection {
        enabled: true,
        worker_url: text("https://old.example/"),
        bearer_token: text("old-token"),
        e2ee_enabled: true,
        e2ee_passphrase: text("old-pass"),
    };
    let new = SyncConnection {
        worker_url: text("https://new.example"),
        bearer_token: text("new-token"),
        e2ee_passphrase: text("new-pass"),
        ..old.clone()
    };
    let without_passphrase = SyncConnection { e2ee_passphrase: None, ..new.clone() };
    let without_token = SyncConnection { bearer_token: text(" "), ..new.clone() };
    let disabled = SyncConnection { enabled: false, e2ee_passphrase: None, ..without_token.clone() };
    let same = SyncConnection { bearer_token: None, e2ee_passphrase: None, ..old.clone() };
    let retyped = old.clone();
    let rotated = SyncConnection {
        bearer_token: text("old-token2"),
        e2ee_passphrase: text("other-pass"),
        ..old.clone()
    };
    let decrypted = SyncConnection { e2ee_enabled: false, e2ee_passphrase: None, ..rotated.clone() };
    let everything = usize::MAX;

    // What the user enters, how many credential changes succeed, whether saving succeeds, and
    // the address, token and passphrase stored afterwards.
    type Stored = (&'static str, Option<&'static str>, Option<&'static str>);
    let untouched: Stored = ("https://old.example", Some("old-token"), Some("old-pass"));
    let no_token: Stored = ("https://old.example", None, Some("old-pass"));
    let cases: [(&SyncConnection, usize, bool, Stored); 16] = [
        (&without_passphrase, everything, false, untouched),
        (&without_token, everything, false, untouched),
        (&same, everything, true, untouched),
        (&disabled, everything, true, ("https://new.example", None, None)),
        (&new, everything, true, ("https://new.example", Some("new-token"), Some("new-pass"))),
        (&new, 0, false, untouched),
        (&new, 1, false, no_token),
        (&new, 2, false, ("https://new.example", None, Some("new-pass"))),
        (&new, 3, true, ("https://new.example", Some("new-token"), Some("new-pass"))),
        // At the same address nothing may be sent either unless everything was saved.
        (&retyped, 0, true, untouched),
        (&rotated, 0, false, untouched),
        (&rotated, 1, false, no_token),
        (&rotated, 2, false, ("https://old.example", None, Some("other-pass"))),
        (&rotated, 3, true, ("https://old.example", Some("old-token2"), Some("other-pass"))),
        (&decrypted, 1, false, no_token),
        (&decrypted, 2, true, ("https://old.example", Some("old-token2"), Some("old-pass"))),
    ];
    for (index, (entered, budget, succeeds, expected)) in cases.into_iter().enumerate() {
        let hub = Arc::new(MockWorkerTransportState {
            expected_token: "old-token".to_string(),
            live_channel: AtomicBool::new(true),
            ..Default::default()
        });
        let storage = Storage::open_in_memory().expect("db");
        let creds = Arc::new(BrokenCredentials {
            inner: MemoryCredentialStore::new(),
            budget: AtomicUsize::new(everything),
        });
        save_sync_connection(&storage, creds.as_ref(), &old).expect("old connection");
        let client = tokvane_collectors::SyncClientHandle::with_transport(
            storage.clone(),
            creds.clone(),
            Arc::new(MockWorkerTransport { state: Arc::clone(&hub) }),
        );
        client.start_background(|_| {});
        tokio::time::sleep(seconds(5)).await;
        let contacts_before = hub.contacts.lock().expect("contacts").len();

        creds.budget.store(budget, Ordering::SeqCst);
        {
            let _guard = client.lock_configuration().await;
            let saved = save_sync_connection(&storage, creds.as_ref(), entered);
            assert_eq!(saved.is_ok(), succeeds, "case {index}: {saved:?}");
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        seed_device_usage_event(&storage, "ev", 100, now_ms - 1_000);
        client.notify_local_change();
        tokio::time::sleep(seconds(60)).await;
        client.shutdown();

        let secret = |key| creds.get_api_key(key).expect("secret");
        let cfg = storage.get_sync_config_state().expect("cfg");
        let stored = (cfg.worker_url, secret(SYNC_BEARER_TOKEN_KEY), secret(SYNC_E2EE_PASSPHRASE_KEY));
        let (url, token, passphrase) = expected;
        assert_eq!(
            (stored.0.as_deref(), stored.1.as_deref(), stored.2.as_deref()),
            (Some(url), token, passphrase),
            "case {index}"
        );
        let contacts = hub.contacts.lock().expect("contacts");
        let used = |host: &str| contacts.iter().any(|(h, _)| h == host);
        assert_eq!(contacts.len() > contacts_before, token.is_some(), "case {index}");
        assert!(used("old.example"));
        assert_eq!(used("new.example"), token == Some("new-token"), "case {index}");
        for (host, token) in contacts.iter() {
            assert_eq!(host.split('.').next(), token.split('-').next(), "case {index}");
        }
        let bodies = hub.raw_push_bodies.lock().expect("raw bodies");
        assert!(bodies.iter().all(|b| b.contains("\"mode\":\"e2ee\"")), "case {index}");
    }
}

#[test]
fn codex_same_batch_switch_without_credits_object_does_not_leak_previous_account_credits() {
    let dir = tempdir().expect("tempdir");
    let storage = Storage::open_in_memory().expect("open");
    let rollout = dir.path().join("rollout-switch.jsonl");
    // Line 1 (account X, 04:00:05Z): 766.76 Credits + running 7d reset 1795000000.
    // Line 2 (account Y, 04:00:15Z): different running 7d reset 1795300000 and NO credits field.
    let contents = concat!(
        r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#,
        "\n",
        r#"{"timestamp":"2026-11-16T04:00:15.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1795300000}},"info":null}}"#,
        "\n",
    );
    std::fs::write(&rollout, contents).expect("write rollout");

    let parser = CodexParser::new();
    tail_file_incremental(&storage, &parser, &rollout, "dev-local").expect("tail switch batch");

    assert!(
        storage.get_provider_balance("codex").expect("bal").is_none(),
        "stale X credits from earlier in the same batch must not survive switch to Y"
    );
    assert!(
        storage
            .query_payg_accounts(1_795_000_000_000, 480)
            .expect("payg")
            .is_empty(),
        "auto_codex row must not be created from pre-switch X credits"
    );

    // 2. Single-batch X + 766.76 @ t, Y + 120.00 @ t+1s, then Y window-only @ t+2s must RETAIN Y's 120.00 Credits.
    let storage_batch = Storage::open_in_memory().expect("open batch");
    let rollout_3 = dir.path().join("rollout-x-y-y.jsonl");
    let contents_3 = concat!(
        r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#,
        "\n",
        r#"{"timestamp":"2026-11-16T04:00:06.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1795300000},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
        "\n",
        r#"{"timestamp":"2026-11-16T04:00:07.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":13.0,"window_minutes":10080,"resets_at":1795300000}},"info":null}}"#,
        "\n",
    );
    std::fs::write(&rollout_3, contents_3).expect("write rollout 3");
    tail_file_incremental(&storage_batch, &parser, &rollout_3, "dev-local")
        .expect("tail x-y-y batch");
    assert_eq!(
        storage_batch
            .get_provider_balance("codex")
            .expect("bal y")
            .and_then(|b| b.total_balance_micro),
        Some(120_000_000),
        "post-switch Y credits must survive subsequent window-only Y line in the same batch"
    );

    // 3. Reverse-order file scan: ingest newer Y window-only file first, then older X file with 766.76 Credits.
    //    Stale X credits must NOT be accepted or exported under Y's window.
    let storage_rev = Storage::open_in_memory().expect("open rev");
    let file_y = dir.path().join("rollout-newer-y.jsonl");
    let file_x = dir.path().join("rollout-older-x.jsonl");
    std::fs::write(
        &file_y,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:10.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":15.0,"window_minutes":10080,"resets_at":1795300000}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write file y");
    std::fs::write(
        &file_x,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:08.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write file x");
    tail_file_incremental(&storage_rev, &parser, &file_y, "dev-local").expect("tail newer y first");
    tail_file_incremental(&storage_rev, &parser, &file_x, "dev-local").expect("tail older x second");
    assert!(
        storage_rev.get_provider_balance("codex").expect("rev bal").is_none(),
        "reverse-order scan of older X file must not attach X credits to newer Y cycle"
    );
    assert!(
        storage_rev
            .build_sync_envelope_v1(0, 1_794_801_620_000)
            .expect("export rev")
            .payg_snapshots
            .is_empty(),
        "sync export must not pair X credits with Y window"
    );

    // 4. Reverse-order scan on the SAME account Y (`file_y` window-only at 04:00:10Z first, then older
    //    `file_y_older` with 120.00 Credits + matching reset 1795300000 at 04:00:08Z) DOES retain Y's 120.00 Credits.
    let file_y_older = dir.path().join("rollout-older-same-y.jsonl");
    std::fs::write(
        &file_y_older,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:08.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":14.0,"window_minutes":10080,"resets_at":1795300000},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write file y older");
    tail_file_incremental(&storage_rev, &parser, &file_y_older, "dev-local")
        .expect("tail older same-y file");
    assert_eq!(
        storage_rev
            .get_provider_balance("codex")
            .expect("same-y rev bal")
            .and_then(|b| b.total_balance_micro),
        Some(120_000_000)
    );

    // 5. Cross-file newer credits-only line on an older account X file must NOT attach X's balance to Y!
    //    File X logs reset 1795000000 at t (04:00:05Z), File Y logs reset 1795300000 + 120.00 Credits at t+1s (04:00:06Z),
    //    then File X appends a credits-only line (760.00 Credits, no window) at t+2s (04:00:07Z).
    let storage_cross = Storage::open_in_memory().expect("open cross");
    let mut cache = tokvane_collectors::watcher::TailCache::default();
    let cross_x = dir.path().join("rollout-cross-x.jsonl");
    let cross_y = dir.path().join("rollout-cross-y.jsonl");
    std::fs::write(
        &cross_x,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write cross x");
    std::fs::write(
        &cross_y,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:06.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1795300000},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write cross y");
    tokvane_collectors::watcher::tail_file_incremental_cached(
        &storage_cross,
        &parser,
        &cross_x,
        "dev-local",
        tokvane_collectors::watcher::CursorLookup::QueryStorage,
        Some(&mut cache),
    )
    .expect("tail cross x initial");
    tokvane_collectors::watcher::tail_file_incremental_cached(
        &storage_cross,
        &parser,
        &cross_y,
        "dev-local",
        tokvane_collectors::watcher::CursorLookup::QueryStorage,
        Some(&mut cache),
    )
    .expect("tail cross y");
    {
        let mut f = OpenOptions::new().append(true).open(&cross_x).expect("append cross x");
        writeln!(
            f,
            r#"{{"timestamp":"2026-11-16T04:00:07.000Z","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"credits":{{"has_credits":true,"unlimited":false,"balance":"760.00"}}}},"info":null}}}}"#
        )
        .expect("write appended x");
    }
    tokvane_collectors::watcher::tail_file_incremental_cached(
        &storage_cross,
        &parser,
        &cross_x,
        "dev-local",
        tokvane_collectors::watcher::CursorLookup::QueryStorage,
        Some(&mut cache),
    )
    .expect("tail cross x appended");
    assert_eq!(
        storage_cross
            .get_provider_balance("codex")
            .expect("cross bal")
            .and_then(|b| b.total_balance_micro),
        Some(120_000_000),
        "credits-only line appended to older X session must not overwrite active Y credits"
    );
    let cross_export = storage_cross
        .build_sync_envelope_v1(0, 1_794_801_620_000)
        .expect("cross export");
    assert_eq!(cross_export.payg_snapshots[0].total_balance_micro, Some(120_000_000));
    assert_eq!(cross_export.payg_snapshots[0].cycle_reset_ms, Some(1_795_300_000_000));

    // 6. Duration-based weekly windows (`primary` with `window_minutes: 10080` instead of `secondary`)
    //    must also trigger X -> Y switch detection!
    let storage_dur = Storage::open_in_memory().expect("open dur");
    let rollout_dur = dir.path().join("rollout-duration-primary-7d.jsonl");
    std::fs::write(
        &rollout_dur,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#,
            "\n",
            r#"{"timestamp":"2026-11-16T04:00:07.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1795300000}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write rollout dur");
    tail_file_incremental(&storage_dur, &parser, &rollout_dur, "dev-local").expect("tail dur");
    assert!(
        storage_dur.get_provider_balance("codex").expect("dur bal").is_none(),
        "duration-based 10080-minute primary window must trigger switch purge"
    );

    // 7. Out-of-order `CREDITS_NONE` sentinel (`has_credits: false`) from another account X at `t + 1s`
    //    after Y window-only at `t + 2s` and Y 120.00 Credits at `t` must NOT erase Y's 120.00 Credits!
    let storage_clear = Storage::open_in_memory().expect("open clear");
    let y_win_t2 = dir.path().join("rollout-y-t2.jsonl");
    let y_bal_t0 = dir.path().join("rollout-y-t0.jsonl");
    let x_none_t1 = dir.path().join("rollout-x-none-t1.jsonl");
    std::fs::write(
        &y_win_t2,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:07.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":15.0,"window_minutes":10080,"resets_at":1795300000}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write y t2");
    std::fs::write(
        &y_bal_t0,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":14.0,"window_minutes":10080,"resets_at":1795300000},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write y t0");
    std::fs::write(
        &x_none_t1,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:06.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":false,"unlimited":false,"balance":"0"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write x none t1");
    tail_file_incremental(&storage_clear, &parser, &y_win_t2, "dev-local").expect("tail y t2");
    tail_file_incremental(&storage_clear, &parser, &y_bal_t0, "dev-local").expect("tail y t0");
    tail_file_incremental(&storage_clear, &parser, &x_none_t1, "dev-local").expect("tail x none t1");
    assert_eq!(
        storage_clear
            .get_provider_balance("codex")
            .expect("clear bal")
            .and_then(|b| b.total_balance_micro),
        Some(120_000_000),
        "out-of-order CREDITS_NONE from conflicting account X must not erase Y's 120.00 Credits"
    );

    // 7b. Reordered clear scan: X `has_credits: false` at t+1s scanned FIRST, Y window-only at t+2s
    //     scanned SECOND (must purge X's CREDITS_NONE!), and Y 120.00 Credits at t scanned THIRD.
    let storage_clear_reordered = Storage::open_in_memory().expect("open clear reordered");
    tail_file_incremental(&storage_clear_reordered, &parser, &x_none_t1, "dev-local")
        .expect("tail x none t1 first");
    tail_file_incremental(&storage_clear_reordered, &parser, &y_win_t2, "dev-local")
        .expect("tail y t2 second");
    tail_file_incremental(&storage_clear_reordered, &parser, &y_bal_t0, "dev-local")
        .expect("tail y t0 third");
    assert_eq!(
        storage_clear_reordered
            .get_provider_balance("codex")
            .expect("reordered clear bal")
            .and_then(|b| b.total_balance_micro),
        Some(120_000_000),
        "incompatible CREDITS_NONE clear scanned before Y switch must be purged so Y's 120.00 Credits lands"
    );

    // 8. Cold-resume tailing (discarded TailCache across >64 KiB gap after 256+ header lines,
    //    where X's token_count has no model/title) must reconstruct `last_long_cycle_reset_ms`
    //    and block an appended credits-only line on X from overwriting Y!
    let storage_cold = Storage::open_in_memory().expect("open cold");
    let cold_x = dir.path().join("rollout-cold-x.jsonl");
    let cold_y = dir.path().join("rollout-cold-y.jsonl");
    {
        let mut f = std::fs::File::create(&cold_x).expect("create cold x");
        writeln!(
            f,
            r#"{{"timestamp":"2026-11-16T04:00:00.000Z","type":"session_meta","payload":{{"id":"sess-cold-x","cwd":"/tmp/proj","model":"gpt-5.3-codex","title":"Cold X Session"}}}}"#
        )
        .expect("meta");
        for i in 0..260 {
            writeln!(
                f,
                r#"{{"timestamp":"2026-11-16T04:00:01.000Z","type":"event_msg","payload":{{"type":"other_note","seq":{i}}}}}"#
            )
            .expect("pre-256 filler");
        }
        // Line 262 (>256): X's only weekly reset, with NO model/title fields!
        writeln!(
            f,
            r#"{{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"secondary":{{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000}},"credits":{{"has_credits":true,"unlimited":false,"balance":"766.76"}}}},"info":null}}}}"#
        )
        .expect("x cycle line");
        // >70 KiB of unrelated lines before the cursor so [header_pos, warmup_start) spans line 262.
        let pad = "p".repeat(120);
        for i in 0..600 {
            writeln!(
                f,
                r#"{{"timestamp":"2026-11-16T04:00:05.500Z","type":"event_msg","payload":{{"type":"other_note","seq":{i},"pad":"{pad}"}}}}"#
            )
            .expect("70kb filler");
        }
    }
    std::fs::write(
        &cold_y,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:06.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1795300000},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write cold y");
    tail_file_incremental(&storage_cold, &parser, &cold_x, "dev-local").expect("cold x initial");
    tail_file_incremental(&storage_cold, &parser, &cold_y, "dev-local").expect("cold y");
    {
        let mut f = OpenOptions::new().append(true).open(&cold_x).expect("append cold x");
        writeln!(
            f,
            r#"{{"timestamp":"2026-11-16T04:00:07.000Z","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"credits":{{"has_credits":true,"unlimited":false,"balance":"760.00"}}}},"info":null}}}}"#
        )
        .expect("append cold x 760");
    }
    // Resume WITHOUT TailCache (`tail_file_incremental` passes `cache: None`, simulating restart/eviction).
    tail_file_incremental(&storage_cold, &parser, &cold_x, "dev-local")
        .expect("cold x resume without cache");
    assert_eq!(
        storage_cold
            .get_provider_balance("codex")
            .expect("cold bal")
            .and_then(|b| b.total_balance_micro),
        Some(120_000_000),
        "cold-resume reconstruction across >64 KiB gap must restore X's cycle and protect Y's 120.00 Credits"
    );
    let cold_export = storage_cold
        .build_sync_envelope_v1(0, 1_794_801_620_000)
        .expect("cold export");
    assert_eq!(cold_export.payg_snapshots[0].total_balance_micro, Some(120_000_000));
    assert_eq!(cold_export.payg_snapshots[0].cycle_reset_ms, Some(1_795_300_000_000));

    // 9. Weekly window changing raw names across accounts (`secondary/10080` on X vs `primary/10080` on Y,
    //    omitting `secondary` on Y) must store AND export Y's 120.00 Credits in BOTH scan orders!
    let alias_x = dir.path().join("rollout-alias-x-secondary.jsonl");
    let alias_y = dir.path().join("rollout-alias-y-primary.jsonl");
    std::fs::write(
        &alias_x,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write alias x");
    std::fs::write(
        &alias_y,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:06.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1795300000},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write alias y");

    for (label, first, second) in [
        ("forward", &alias_x, &alias_y),
        ("reverse", &alias_y, &alias_x),
    ] {
        let storage_alias = Storage::open_in_memory().expect("open alias");
        tail_file_incremental(&storage_alias, &parser, first, "dev-local").expect("tail first");
        tail_file_incremental(&storage_alias, &parser, second, "dev-local").expect("tail second");
        assert_eq!(
            storage_alias
                .get_provider_balance("codex")
                .expect("alias bal")
                .and_then(|b| b.total_balance_micro),
            Some(120_000_000),
            "{label}: weekly window alias change secondary/10080 -> primary/10080 must store Y's 120.00 Credits"
        );
        let env = storage_alias
            .build_sync_envelope_v1(0, 1_794_801_620_000)
            .expect("alias export");
        assert_eq!(
            env.payg_snapshots.len(),
            1,
            "{label}: Y's 120.00 Credits must be exported"
        );
        assert_eq!(env.payg_snapshots[0].total_balance_micro, Some(120_000_000));
        assert_eq!(env.payg_snapshots[0].cycle_reset_ms, Some(1_795_300_000_000));
    }

    // 10. Incomplete window update on Y (`used_percent` present, NO `resets_at` / `resets_in_seconds`)
    //     must NOT wipe Y's reliable cycle evidence or allow an appended credits-only line on X to win!
    let storage_no_reset = Storage::open_in_memory().expect("open no reset");
    let nr_x = dir.path().join("rollout-noreset-x.jsonl");
    let nr_y = dir.path().join("rollout-noreset-y.jsonl");
    std::fs::write(
        &nr_x,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write nr x");
    std::fs::write(
        &nr_y,
        concat!(
            r#"{"timestamp":"2026-11-16T04:00:06.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1795300000},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
            "\n",
            r#"{"timestamp":"2026-11-16T04:00:07.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":14.0,"window_minutes":10080}},"info":null}}"#,
            "\n"
        ),
    )
    .expect("write nr y");
    tail_file_incremental(&storage_no_reset, &parser, &nr_x, "dev-local").expect("tail nr x");
    tail_file_incremental(&storage_no_reset, &parser, &nr_y, "dev-local").expect("tail nr y");
    {
        let mut f = OpenOptions::new().append(true).open(&nr_x).expect("append nr x");
        writeln!(
            f,
            r#"{{"timestamp":"2026-11-16T04:00:08.000Z","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"credits":{{"has_credits":true,"unlimited":false,"balance":"760.00"}}}},"info":null}}}}"#
        )
        .expect("write nr x 760");
    }
    tail_file_incremental(&storage_no_reset, &parser, &nr_x, "dev-local")
        .expect("tail nr x appended");
    assert_eq!(
        storage_no_reset
            .get_provider_balance("codex")
            .expect("noreset bal")
            .and_then(|b| b.total_balance_micro),
        Some(120_000_000),
        "incomplete Y window missing resets_at must not allow X's 760 Credits to overwrite Y's 120"
    );
    let nr_env = storage_no_reset
        .build_sync_envelope_v1(0, 1_794_801_620_000)
        .expect("noreset export");
    assert_eq!(nr_env.payg_snapshots.len(), 1);
    assert_eq!(nr_env.payg_snapshots[0].total_balance_micro, Some(120_000_000));

    // 11. Untouched `0%` weekly windows (`resets_at = now + 7d` moving by +60s without Credits)
    //     must NOT falsely trigger a switch or drop valid 120.00 Credits / auto_codex row!
    for same_batch in [true, false] {
        let storage_zero = Storage::open_in_memory().expect("open zero");
        let zero_path = dir.path().join(format!("rollout-zero-{same_batch}.jsonl"));
        let l1 = r#"{"timestamp":"2026-11-16T04:00:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":0.0,"window_minutes":10080,"resets_at":1795406400},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#;
        let l2 = r#"{"timestamp":"2026-11-16T04:01:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":0.0,"window_minutes":10080,"resets_at":1795406460}},"info":null}}"#;
        let l3 = r#"{"timestamp":"2026-11-16T04:02:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":2.0,"window_minutes":10080,"resets_at":1795406520}},"info":null}}"#;
        if same_batch {
            std::fs::write(&zero_path, format!("{l1}\n{l2}\n{l3}\n")).expect("write zero batch");
            tail_file_incremental(&storage_zero, &parser, &zero_path, "dev-local")
                .expect("tail zero batch");
        } else {
            std::fs::write(&zero_path, format!("{l1}\n")).expect("write zero l1");
            tail_file_incremental(&storage_zero, &parser, &zero_path, "dev-local")
                .expect("tail zero l1");
            let mut f = OpenOptions::new().append(true).open(&zero_path).expect("append zero");
            writeln!(f, "{l2}").expect("write zero l2");
            drop(f);
            tail_file_incremental(&storage_zero, &parser, &zero_path, "dev-local")
                .expect("tail zero l2");
            let mut f = OpenOptions::new().append(true).open(&zero_path).expect("append zero l3");
            writeln!(f, "{l3}").expect("write zero l3");
            drop(f);
            tail_file_incremental(&storage_zero, &parser, &zero_path, "dev-local")
                .expect("tail zero l3");
        }
        assert_eq!(
            storage_zero
                .get_provider_balance("codex")
                .expect("zero bal")
                .and_then(|b| b.total_balance_micro),
            Some(120_000_000),
            "same_batch={same_batch}: moving 0% weekly placeholder must not delete valid 120.00 Credits"
        );
        let zero_payg = storage_zero
            .query_payg_accounts(1_794_801_800_000, 480)
            .expect("zero payg");
        assert_eq!(zero_payg.len(), 1, "same_batch={same_batch}: auto_codex row preserved");
        assert_eq!(
            zero_payg[0]
                .official_balance
                .as_ref()
                .and_then(|b| b.total_balance_micro),
            Some(120_000_000),
            "same_batch={same_batch}: official_balance must surface 120.00 Credits after 0%->2% adoption"
        );
        let zero_env = storage_zero
            .build_sync_envelope_v1(0, 1_794_801_800_000)
            .expect("zero export");
        assert_eq!(zero_env.payg_snapshots.len(), 1);
        assert_eq!(
            zero_env.payg_snapshots[0].total_balance_micro,
            Some(120_000_000),
            "same_batch={same_batch}: exported total must retain 120.00 Credits"
        );
        assert_eq!(
            zero_env.payg_snapshots[0].cycle_reset_ms,
            Some(1_795_406_520_000),
            "same_batch={same_batch}: exported PAYG row must carry adopted 2% cycle reset"
        );
    }

    // 12. Switching within a single rollout file from an active `> 0%` account X to an untouched
    //     `0%` account Y (`now + 7d` reset + 120.00 Credits) must clear X's inherited file reset
    //     and store Y's 120.00 Credits!
    for same_batch in [true, false] {
        let storage_x_to_zero_y = Storage::open_in_memory().expect("open x->0% y");
        let x_to_zero_path = dir
            .path()
            .join(format!("rollout-x-to-zero-y-{same_batch}.jsonl"));
        let x_line = r#"{"timestamp":"2026-11-16T04:00:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#;
        let y_zero_line = r#"{"timestamp":"2026-11-16T04:00:05.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":0.0,"window_minutes":10080,"resets_at":1795406405},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#;
        if same_batch {
            std::fs::write(&x_to_zero_path, format!("{x_line}\n{y_zero_line}\n"))
                .expect("write x->0% y batch");
            tail_file_incremental(&storage_x_to_zero_y, &parser, &x_to_zero_path, "dev-local")
                .expect("tail x->0% y batch");
        } else {
            let mut cache = tokvane_collectors::watcher::TailCache::default();
            std::fs::write(&x_to_zero_path, format!("{x_line}\n")).expect("write x line");
            tokvane_collectors::watcher::tail_file_incremental_cached(
                &storage_x_to_zero_y,
                &parser,
                &x_to_zero_path,
                "dev-local",
                tokvane_collectors::watcher::CursorLookup::QueryStorage,
                Some(&mut cache),
            )
            .expect("tail x line");
            let mut f = OpenOptions::new()
                .append(true)
                .open(&x_to_zero_path)
                .expect("append y zero line");
            writeln!(f, "{y_zero_line}").expect("write y zero line");
            drop(f);
            tokvane_collectors::watcher::tail_file_incremental_cached(
                &storage_x_to_zero_y,
                &parser,
                &x_to_zero_path,
                "dev-local",
                tokvane_collectors::watcher::CursorLookup::QueryStorage,
                Some(&mut cache),
            )
            .expect("tail y zero line");
        }
        assert_eq!(
            storage_x_to_zero_y
                .get_provider_balance("codex")
                .expect("x->0% y bal")
                .and_then(|b| b.total_balance_micro),
            Some(120_000_000),
            "same_batch={same_batch}: switching from active X to untouched 0% Y in one file must store Y's 120.00 Credits"
        );
    }

    // 13. Switching within a single rollout file from active `40%` X (`resets_at = 1795000000`) to
    //     `5%` Y missing `resets_at` (120.00 Credits) must invalidate the inherited X cycle tag across
    //     same-batch, cached incremental, and cold-resume replays while allowing a later new cycle Z!
    for same_batch in [true, false] {
        let storage_drop = Storage::open_in_memory().expect("open x->5% null y");
        let drop_path = dir
            .path()
            .join(format!("rollout-x-to-drop-null-{same_batch}.jsonl"));
        let x_line = r#"{"timestamp":"2026-11-16T04:00:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#;
        let y_drop_line = r#"{"timestamp":"2026-11-16T04:01:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":5.0,"window_minutes":10080},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#;
        let y_next_null = r#"{"timestamp":"2026-11-16T04:02:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"secondary":{"used_percent":6.0,"window_minutes":10080},"credits":{"has_credits":true,"unlimited":false,"balance":"119.00"}},"info":null}}"#;
        if same_batch {
            std::fs::write(&drop_path, format!("{x_line}\n{y_drop_line}\n{y_next_null}\n"))
                .expect("write drop batch");
            tail_file_incremental(&storage_drop, &parser, &drop_path, "dev-local")
                .expect("tail drop batch");
        } else {
            let mut cache = tokvane_collectors::watcher::TailCache::default();
            std::fs::write(&drop_path, format!("{x_line}\n")).expect("write x");
            tokvane_collectors::watcher::tail_file_incremental_cached(
                &storage_drop,
                &parser,
                &drop_path,
                "dev-local",
                tokvane_collectors::watcher::CursorLookup::QueryStorage,
                Some(&mut cache),
            )
            .expect("tail x");
            let mut f = OpenOptions::new()
                .append(true)
                .open(&drop_path)
                .expect("append y drop");
            writeln!(f, "{y_drop_line}").expect("write y drop");
            drop(f);
            tokvane_collectors::watcher::tail_file_incremental_cached(
                &storage_drop,
                &parser,
                &drop_path,
                "dev-local",
                tokvane_collectors::watcher::CursorLookup::QueryStorage,
                Some(&mut cache),
            )
            .expect("tail y drop");
            // Cold-resume (no cache) on follow-up `6%` NULL-reset line must STILL keep X invalidated!
            let mut f2 = OpenOptions::new()
                .append(true)
                .open(&drop_path)
                .expect("append y next");
            writeln!(f2, "{y_next_null}").expect("write y next");
            drop(f2);
            tail_file_incremental(&storage_drop, &parser, &drop_path, "dev-local")
                .expect("cold tail y next");
        }
        let env_after_drop = storage_drop
            .build_sync_envelope_v1(0, 1_794_801_800_000)
            .expect("export after drop");
        assert_eq!(env_after_drop.payg_snapshots.len(), 1);
        assert_eq!(
            env_after_drop.payg_snapshots[0].total_balance_micro,
            Some(119_000_000)
        );
        assert_eq!(
            env_after_drop.payg_snapshots[0].cycle_reset_ms,
            None,
            "same_batch={same_batch}: mid-cycle 40%->5% NULL-reset drop must invalidate inherited X cycle tag"
        );
    }

    // 14. Switching from active `40%` X (with a surviving `5h` primary) to `0%` Y with
    //     `resets_at: 0` or `resets_in_seconds: 0` must clear inherited X in parser and storage
    //     across both batch boundaries, preserve Y's 120 Credits, and split Mac from PC on a viewer!
    for (label, y_zero_expired_line) in [
        (
            "resets_at_zero",
            r#"{"timestamp":"2026-11-16T04:01:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":2.0,"window_minutes":300,"resets_at":1794819600},"secondary":{"used_percent":0.0,"window_minutes":10080,"resets_at":0},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
        ),
        (
            "resets_in_seconds_zero",
            r#"{"timestamp":"2026-11-16T04:01:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":2.0,"window_minutes":300,"resets_at":1794819600},"secondary":{"used_percent":0.0,"window_minutes":10080,"resets_in_seconds":0},"credits":{"has_credits":true,"unlimited":false,"balance":"120.00"}},"info":null}}"#,
        ),
    ] {
        for same_batch in [true, false] {
            let storage_zero_exp = Storage::open_in_memory().expect("open zero expired");
            let storage_pc = Storage::open_in_memory().expect("open pc");
            let storage_viewer = Storage::open_in_memory().expect("open viewer");
            let path = dir
                .path()
                .join(format!("rollout-x-to-{label}-{same_batch}.jsonl"));
            let pc_path = dir
                .path()
                .join(format!("rollout-pc-{label}-{same_batch}.jsonl"));
            let x_line = r#"{"timestamp":"2026-11-16T04:00:00.000Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":15.0,"window_minutes":300,"resets_at":1794816000},"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1795000000},"credits":{"has_credits":true,"unlimited":false,"balance":"766.76"}},"info":null}}"#;
            std::fs::write(&pc_path, format!("{x_line}\n")).expect("write pc x");
            tail_file_incremental(&storage_pc, &parser, &pc_path, "dev-pc").expect("tail pc x");
            let mut pc_env = storage_pc
                .build_sync_envelope_v1(0, 1_794_801_610_000)
                .expect("export pc");
            pc_env.device_id = "pc".to_string();
            pc_env.device_display_name = "PC".to_string();
            storage_viewer
                .apply_remote_sync_envelope_v1(&pc_env, 1_794_801_610_000)
                .expect("viewer ingests pc");

            if same_batch {
                // Pre-link Mac on X before Mac's combined X->Y batch arrives on the viewer.
                let mut mac_initial = pc_env.clone();
                mac_initial.device_id = "mac".to_string();
                mac_initial.device_display_name = "MAC".to_string();
                storage_viewer
                    .apply_remote_sync_envelope_v1(&mac_initial, 1_794_801_610_000)
                    .expect("viewer pre-links mac");
                assert_eq!(
                    storage_viewer
                        .list_merged_remote_payg_snapshots(1_794_801_610_000, 480)
                        .expect("pre-linked")
                        .len(),
                    1
                );

                std::fs::write(&path, format!("{x_line}\n{y_zero_expired_line}\n"))
                    .expect("write zero expired batch");
                tail_file_incremental(&storage_zero_exp, &parser, &path, "dev-local")
                    .expect("tail zero expired batch");
            } else {
                let mut cache = tokvane_collectors::watcher::TailCache::default();
                std::fs::write(&path, format!("{x_line}\n")).expect("write x");
                tokvane_collectors::watcher::tail_file_incremental_cached(
                    &storage_zero_exp,
                    &parser,
                    &path,
                    "dev-local",
                    tokvane_collectors::watcher::CursorLookup::QueryStorage,
                    Some(&mut cache),
                )
                .expect("tail x");
                let mut mac_x_env = storage_zero_exp
                    .build_sync_envelope_v1(0, 1_794_801_610_000)
                    .expect("export mac x");
                mac_x_env.device_id = "mac".to_string();
                mac_x_env.device_display_name = "MAC".to_string();
                storage_viewer
                    .apply_remote_sync_envelope_v1(&mac_x_env, 1_794_801_610_000)
                    .expect("viewer links mac x");
                assert_eq!(
                    storage_viewer
                        .list_merged_remote_payg_snapshots(1_794_801_610_000, 480)
                        .expect("linked on x")
                        .len(),
                    1
                );

                let mut f = OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .expect("append y zero expired");
                writeln!(f, "{y_zero_expired_line}").expect("write y zero expired");
                drop(f);
                tokvane_collectors::watcher::tail_file_incremental_cached(
                    &storage_zero_exp,
                    &parser,
                    &path,
                    "dev-local",
                    tokvane_collectors::watcher::CursorLookup::QueryStorage,
                    Some(&mut cache),
                )
                .expect("tail y zero expired");
            }
            assert_eq!(
                storage_zero_exp
                    .get_provider_balance("codex")
                    .expect("zero expired bal")
                    .and_then(|b| b.total_balance_micro),
                Some(120_000_000),
                "{label} same_batch={same_batch}: Y's 120.00 Credits must be retained"
            );
            let mut env = storage_zero_exp
                .build_sync_envelope_v1(0, 1_794_801_800_000)
                .expect("export zero expired");
            assert_eq!(env.payg_snapshots.len(), 1);
            assert_eq!(env.payg_snapshots[0].total_balance_micro, Some(120_000_000));
            assert_eq!(env.payg_snapshots[0].cycle_reset_ms, None);

            env.device_id = "mac".to_string();
            env.device_display_name = "MAC".to_string();
            storage_viewer
                .apply_remote_sync_envelope_v1(&env, 1_794_801_800_000)
                .expect("viewer ingests mac y");
            let viewer_rows = storage_viewer
                .list_merged_remote_payg_snapshots(1_794_801_800_000, 480)
                .expect("viewer rows after y switch");
            assert_eq!(
                viewer_rows.len(),
                2,
                "{label} same_batch={same_batch}: surviving 5h primary must not keep Mac Y merged with PC X"
            );
            let widget = storage_viewer
                .build_mobile_widget_snapshot(1_794_801_800_000, 480)
                .expect("viewer widget after y switch");
            assert_eq!(widget.payg_accounts.len(), 2);
        }
    }
}
