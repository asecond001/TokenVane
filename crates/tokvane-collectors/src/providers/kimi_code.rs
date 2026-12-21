use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tokvane_core::domain::{
    compute_event_id, provider_ids, sanitize_project_label, NormalizedUsageEvent,
};

use crate::providers::compatible_common::{
    appdata_dir, extract_usage_tokens, init_generic_context, local_appdata_dir,
    parse_compatible_jsonl_line, CompatibleParserProfile,
};
use crate::providers::{
    collapse_duplicate_events_keep_last, compute_tps, now_ms, parse_timestamp_ms, user_home_dir,
    FileParseContext, ParsedLineResult, ProviderLogParser,
};

const KIMI_PROFILE: CompatibleParserProfile = CompatibleParserProfile {
    provider_id: provider_ids::KIMI_CODE,
    default_model: "kimi-k2-0905-preview",
    prefer_routed_model: false,
};

/// Read-only parser for local Kimi Code / Kimi CLI JSONL logs
/// (`~/.kimi/{sessions,logs}`, `~/.kimi-code/{sessions,logs}`, `%LOCALAPPDATA%/kimi-code`, env overrides).
#[derive(Debug, Default, Clone)]
pub struct KimiCodeParser;

impl KimiCodeParser {
    pub fn new() -> Self {
        Self
    }
}

fn push_kimi_base_dir(roots: &mut BTreeSet<PathBuf>, base: PathBuf) {
    roots.insert(base.join("sessions"));
    roots.insert(base.join("logs"));
}

fn read_small_json(path: &Path, max_bytes: u64) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn first_non_empty(val: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        val.get(*k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    })
}

/// Name Kimi shows for a session. The CLI and Kimi Code keep it in `state.json`.
fn read_session_name(session_dir: &Path) -> Option<String> {
    read_small_json(&session_dir.join("state.json"), 1_048_576)
        .and_then(|state| first_non_empty(&state, &["custom_title", "title"]))
        .or_else(|| {
            let meta = read_small_json(&session_dir.join("metadata.json"), 65_536)?;
            first_non_empty(&meta, &["title", "name", "summary", "session_title", "topic"])
        })
}

/// Session folder of a `wire.jsonl` / `context.jsonl`: `<session>/` or `<session>/agents/<agent>/`.
fn session_dir_of(log_path: &Path) -> Option<&Path> {
    let name = log_path.file_name()?.to_str()?.to_ascii_lowercase();
    if !matches!(name.as_str(), "wire.jsonl" | "context.jsonl") {
        return None;
    }
    let parent = log_path.parent()?;
    match parent.parent() {
        Some(agents) if is_named_dir(agents, "agents") => agents.parent(),
        _ => Some(parent),
    }
}

fn read_session_metadata(meta_path: &Path) -> (Option<String>, Option<String>, Option<String>) {
    let Some(val) = read_small_json(meta_path, 65_536) else {
        return (None, None, None);
    };
    let non_empty = |keys: &[&str]| first_non_empty(&val, keys);

    let session_id = non_empty(&["session_id", "id"]);
    let work_dir = non_empty(&[
        "work_dir",
        "cwd",
        "workspace",
        "workspace_dir",
        "project_dir",
        "project_root",
    ]);
    let model = non_empty(&["model", "model_id", "model_name", "modelName"]);
    (session_id, work_dir, model)
}

fn read_kimi_sibling_prompt(session_dir: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader};
    for filename in ["context.jsonl", "wire.jsonl"] {
        let p = session_dir.join(filename);
        let Ok(file) = crate::watcher::open_shared_readonly(&p) else {
            continue;
        };
        let reader = BufReader::new(file);
        for line_res in reader.lines().take(32) {
            let Ok(line) = line_res else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let role = val
                .get("role")
                .or_else(|| val.pointer("/message/type"))
                .or_else(|| val.pointer("/params/type"))
                .or_else(|| val.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if role.eq_ignore_ascii_case("user")
                || role.eq_ignore_ascii_case("turnbegin")
                || role.eq_ignore_ascii_case("turn_begin")
            {
                let candidate = val
                    .pointer("/message/payload/user_input")
                    .or_else(|| val.pointer("/params/payload/user_input"))
                    .or_else(|| val.pointer("/payload/user_input"))
                    .or_else(|| val.get("user_input"))
                    .or_else(|| val.get("content"))
                    .or_else(|| val.pointer("/message/content"));
                if let Some(text) = crate::providers::extract_text_from_content(candidate) {
                    return Some(text);
                }
            }
        }
    }
    None
}

/// Kimi Code `wire.jsonl` writes `{"type":"context.append_loop_event","event":{"type":"step.end",
/// "usage":{..},"llmServerFirstTokenMs":..,"llmServerDecodeMs":..,"llmFirstTokenLatencyMs":..,
/// "llmStreamDurationMs":..}}` right after each `usage.record`. When the usage matches the pending
/// `usage.record` event, re-emit that event (same `event_id`, so storage upgrades it in place) with
/// TTFT, request duration and a decode-window `output_tps`.
fn apply_kimi_step_end_timing(
    val: &Value,
    ctx: &mut FileParseContext,
) -> Option<NormalizedUsageEvent> {
    if val.get("type").and_then(|v| v.as_str()) != Some("context.append_loop_event") {
        return None;
    }
    let step = val.get("event")?;
    if step.get("type").and_then(|v| v.as_str()) != Some("step.end") {
        return None;
    }
    let mut pending = ctx.pending_kimi_step_event.take()?;
    let usage = step.get("usage")?;
    let (input, output, cache_read, cache_write, reasoning) = extract_usage_tokens(usage);
    let matches = pending.input_tokens == input
        && pending.output_tokens == output
        && pending.cache_read_tokens == cache_read
        && pending.cache_write_tokens == cache_write
        && pending.reasoning_tokens == reasoning;
    if !matches {
        return None;
    }

    let positive_ms = |keys: &[&str]| -> Option<i64> {
        keys.iter().find_map(|k| {
            step.get(*k)
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
                .filter(|&d| d > 0 && d <= 600_000)
        })
    };
    // Prefer server-side measurements; client latency adds local request build / consume time.
    let ttft_ms = positive_ms(&["llmServerFirstTokenMs", "llmFirstTokenLatencyMs"]);
    let decode_ms = positive_ms(&["llmServerDecodeMs", "llmStreamDurationMs"]);
    decode_ms?;
    let client_ttft = positive_ms(&["llmFirstTokenLatencyMs", "llmServerFirstTokenMs"]);
    let client_stream = positive_ms(&["llmStreamDurationMs", "llmServerDecodeMs"]);
    let duration_ms = match (client_ttft, client_stream) {
        (Some(t), Some(d)) => Some(t + d),
        (None, Some(d)) => Some(d),
        _ => decode_ms,
    };

    pending.duration_ms = duration_ms;
    pending.ttft_ms = ttft_ms;
    pending.output_tps = compute_tps(pending.output_tokens + pending.reasoning_tokens, decode_ms);
    Some(pending)
}

fn is_named_dir(p: &Path, name: &str) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(name))
}

impl ProviderLogParser for KimiCodeParser {
    fn provider_id(&self) -> &str {
        provider_ids::KIMI_CODE
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        let mut roots = BTreeSet::new();
        for env_key in ["KIMI_CODE_HOME", "KIMI_DATA_DIR", "KIMI_SHARE_DIR"] {
            if let Some(val) = std::env::var_os(env_key) {
                let p = PathBuf::from(val);
                if !p.as_os_str().is_empty() {
                    push_kimi_base_dir(&mut roots, p.clone());
                    roots.insert(p);
                }
            }
        }
        if let Some(home) = user_home_dir() {
            for sub in [".kimi", ".kimi-code"] {
                push_kimi_base_dir(&mut roots, home.join(sub));
            }
        }
        if let Some(app) = appdata_dir() {
            for sub in ["kimi", "kimi-code", "Kimi", "KimiCode"] {
                push_kimi_base_dir(&mut roots, app.join(sub));
            }
        }
        if let Some(local_app) = local_appdata_dir() {
            for sub in ["kimi", "kimi-code", "Kimi", "KimiCode"] {
                push_kimi_base_dir(&mut roots, local_app.join(sub));
            }
        }
        roots.into_iter().collect()
    }

    fn matches_file(&self, path: &Path) -> bool {
        let is_jsonl = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));
        if !is_jsonl {
            return false;
        }
        // Avoid double-counting when Kimi CLI writes both `wire.jsonl` and `context.jsonl` in one session folder.
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("context.jsonl"))
            && path.with_file_name("wire.jsonl").exists()
        {
            return false;
        }
        true
    }

    fn init_context(&self, path: &Path, device_id: &str) -> FileParseContext {
        let mut ctx =
            init_generic_context(path, device_id, "kimi-session", KIMI_PROFILE.default_model);

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(file_name.as_str(), "wire.jsonl" | "context.jsonl") {
            if let Some(parent) = path.parent() {
                if let Some(grandparent) = parent.parent() {
                    if is_named_dir(grandparent, "agents") {
                        // Layout: .../<ws>/<session-id>/agents/<agent-id>/wire.jsonl
                        let agent_id = parent
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("subagent");
                        if let Some(session_dir) = grandparent.parent() {
                            if let Some(ws_dir) = session_dir.parent() {
                                if !is_named_dir(ws_dir, "sessions")
                                    && !is_named_dir(ws_dir, "logs")
                                {
                                    ctx.project_label =
                                        sanitize_project_label(ws_dir.file_name().and_then(|n| n.to_str()));
                                }
                            }
                            let (meta_sid, meta_work_dir, meta_model) =
                                read_session_metadata(&session_dir.join("metadata.json"));
                            let base_sid = meta_sid.or_else(|| {
                                session_dir
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .filter(|n| {
                                        !n.eq_ignore_ascii_case("sessions")
                                            && !n.eq_ignore_ascii_case("logs")
                                    })
                                    .map(ToString::to_string)
                            });
                            if let Some(sid) = base_sid {
                                ctx.session_id = format!("{sid}/{agent_id}");
                            }
                            if let Some(wd) = meta_work_dir {
                                ctx.project_label = sanitize_project_label(Some(&wd));
                            }
                            if let Some(m) = meta_model {
                                ctx.current_model = Some(m);
                            }
                            if let Some(t) = read_session_name(session_dir) {
                                ctx.record_session_title(&t, "explicit", now_ms());
                            } else if let Some(prompt) = read_kimi_sibling_prompt(session_dir) {
                                ctx.record_session_title(&prompt, "user_prompt", 1);
                            }
                        }
                    } else {
                        // Layout: .../<ws>/<session-id>/wire.jsonl
                        if let Some(sid) = parent.file_name().and_then(|n| n.to_str()) {
                            if !sid.eq_ignore_ascii_case("sessions")
                                && !sid.eq_ignore_ascii_case("logs")
                            {
                                ctx.session_id = sid.to_string();
                            }
                        }
                        if !is_named_dir(grandparent, "sessions")
                            && !is_named_dir(grandparent, "logs")
                        {
                            ctx.project_label = sanitize_project_label(
                                grandparent.file_name().and_then(|n| n.to_str()),
                            );
                        }
                    }
                }
                let (meta_sid, meta_work_dir, meta_model) =
                    read_session_metadata(&parent.join("metadata.json"));
                if let Some(sid) = meta_sid {
                    ctx.session_id = sid;
                }
                if let Some(wd) = meta_work_dir {
                    ctx.project_label = sanitize_project_label(Some(&wd));
                }
                if let Some(m) = meta_model {
                    ctx.current_model = Some(m);
                }
                if let Some(t) = read_session_name(parent) {
                    ctx.record_session_title(&t, "explicit", now_ms());
                } else if ctx.session_title.is_none() {
                    if let Some(prompt) = read_kimi_sibling_prompt(parent) {
                        ctx.record_session_title(&prompt, "user_prompt", 1);
                    }
                }
            }
        }

        ctx
    }

    fn parse_line(&self, line: &str, ctx: &mut FileParseContext) -> Option<ParsedLineResult> {
        if let Some(parsed) = parse_compatible_jsonl_line(line, ctx, KIMI_PROFILE) {
            // `usage.record` carries tokens but no timing; keep it until the matching `step.end`.
            ctx.pending_kimi_step_event = parsed.event.clone();
            return Some(parsed);
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let val: Value = serde_json::from_str(trimmed).ok()?;

        if let Some(timed) = apply_kimi_step_end_timing(&val, ctx) {
            return Some(ParsedLineResult {
                event: Some(timed),
                rate_limits: Vec::new(),
                balance: None,
            });
        }

        // Fallback for legacy Kimi CLI `context.jsonl` entries: `{"role":"_usage","token_count":1500}`
        let is_usage_role = val
            .get("role")
            .and_then(|v| v.as_str())
            .is_some_and(|r| r.eq_ignore_ascii_case("_usage"));
        if !is_usage_role {
            return None;
        }
        let count = val
            .get("token_count")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0);
        if count <= 0 {
            return None;
        }
        let delta = match ctx.last_context_tokens {
            Some(prev) if count >= prev => count - prev,
            _ => count,
        };
        ctx.last_context_tokens = Some(count);
        if delta <= 0 {
            return None;
        }

        let ts_ms = parse_timestamp_ms(
            val.get("timestamp")
                .or_else(|| val.get("created_at"))
                .or_else(|| val.get("time")),
        )
        .unwrap_or_else(now_ms);
        let model_id = val
            .get("model")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| ctx.current_model.clone())
            .unwrap_or_else(|| KIMI_PROFILE.default_model.to_string());
        let event_id = compute_event_id(
            provider_ids::KIMI_CODE,
            &ctx.session_id,
            &format!("ctx-line-{}", ctx.line_number),
            ts_ms,
        );

        Some(ParsedLineResult {
            event: Some(NormalizedUsageEvent {
                event_id,
                device_id: ctx.device_id.clone(),
                provider_id: provider_ids::KIMI_CODE.to_string(),
                session_id: ctx.session_id.clone(),
                project_label: ctx.project_label.clone(),
                model_id,
                timestamp_ms: ts_ms,
                input_tokens: delta,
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
            }),
            rate_limits: Vec::new(),
            balance: None,
        })
    }

    fn refresh_session_name(&self, path: &Path, ctx: &mut FileParseContext) {
        if let Some(name) = session_dir_of(path).and_then(read_session_name) {
            ctx.record_session_title(&name, "explicit", now_ms());
        }
    }

    fn finalize_batch(&self, events: Vec<NormalizedUsageEvent>) -> Vec<NormalizedUsageEvent> {
        collapse_duplicate_events_keep_last(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USAGE_RECORD: &str = r#"{"type":"usage.record","agentId":"main","model":"kimi-code/k3.1-pro-highspeed","usage":{"inputOther":5689,"output":275,"inputCacheRead":13568,"inputCacheCreation":0},"usageScope":"turn","time":1794489559212}"#;
    const STEP_END: &str = r#"{"type":"context.append_loop_event","agentId":"main","event":{"type":"step.end","uuid":"u1","turnId":"0","step":1,"finishReason":"tool_use","usage":{"inputOther":5689,"output":275,"inputCacheRead":13568,"inputCacheCreation":0},"llmFirstTokenLatencyMs":1556,"llmStreamDurationMs":2500,"llmRequestBuildMs":0,"llmServerFirstTokenMs":1555,"llmServerDecodeMs":2500,"messageId":"chatcmpl-x"},"time":1794489559216}"#;

    fn kimi_ctx() -> FileParseContext {
        KimiCodeParser::new().init_context(
            Path::new("C:/tmp/nonexistent/.kimi-code/sessions/wd_x/session_1/agents/main/wire.jsonl"),
            "dev-1",
        )
    }

    #[test]
    fn kimi_step_end_reemits_usage_record_with_decode_window_tps() {
        let parser = KimiCodeParser::new();
        let mut ctx = kimi_ctx();
        let first = parser
            .parse_line(USAGE_RECORD, &mut ctx)
            .and_then(|r| r.event)
            .expect("usage.record event");
        assert_eq!(first.output_tokens, 275);
        assert_eq!(first.output_tps, None);
        assert_eq!(first.ttft_ms, None);

        let timed = parser
            .parse_line(STEP_END, &mut ctx)
            .and_then(|r| r.event)
            .expect("step.end timing");
        assert_eq!(timed.event_id, first.event_id);
        assert_eq!(timed.ttft_ms, Some(1_555));
        assert_eq!(timed.duration_ms, Some(1_556 + 2_500));
        assert!((timed.output_tps.expect("tps") - 110.0).abs() < 1e-6);
        assert!(ctx.pending_kimi_step_event.is_none());

        let collapsed = parser.finalize_batch(vec![first, timed]);
        assert_eq!(collapsed.len(), 1);
        assert!(collapsed[0].output_tps.is_some());
    }

    #[test]
    fn kimi_step_end_with_mismatched_usage_or_no_pending_event_is_ignored() {
        let parser = KimiCodeParser::new();
        let mut ctx = kimi_ctx();
        // No pending usage.record yet.
        assert!(parser.parse_line(STEP_END, &mut ctx).is_none());

        assert!(parser.parse_line(USAGE_RECORD, &mut ctx).and_then(|r| r.event).is_some());
        let other_step = STEP_END.replace(r#""output":275"#, r#""output":999"#);
        assert!(parser.parse_line(&other_step, &mut ctx).is_none());
        // The mismatch consumed the pending event, so a late matching step.end cannot attach.
        assert!(parser.parse_line(STEP_END, &mut ctx).is_none());
    }

    #[test]
    fn picks_up_the_session_name_kimi_writes_after_the_first_turn() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session = dir.path().join("sessions").join("ws").join("sess-1");
        let agent = session.join("agents").join("main");
        std::fs::create_dir_all(&agent).expect("mkdir");
        let parser = KimiCodeParser::new();
        for (log, state) in [
            (agent.join("wire.jsonl"), r#"{"title":"Auth module"}"#),
            (session.join("context.jsonl"), r#"{"custom_title":"Auth module","title_generated":true}"#),
        ] {
            let _ = std::fs::remove_file(session.join("state.json"));
            std::fs::write(&log, "{\"role\":\"user\",\"content\":\"please refactor\"}\n").expect("write");
            let mut ctx = parser.init_context(&log, "dev");
            assert_eq!(ctx.session_title.as_ref().map(|t| t.0.as_str()), Some("please refactor"));

            std::fs::write(session.join("state.json"), state).expect("write");
            parser.refresh_session_name(&log, &mut ctx);
            assert_eq!(ctx.session_title.as_ref().map(|t| t.0.as_str()), Some("Auth module"));
            std::fs::remove_file(&log).expect("remove");
        }
    }
}
