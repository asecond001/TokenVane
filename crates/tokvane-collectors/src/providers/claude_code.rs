use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokvane_core::domain::{
    compute_event_id, provider_ids, sanitize_project_label, NormalizedUsageEvent,
};

use crate::error::CollectorResult;
use crate::providers::{
    cindy, collapse_duplicate_events_keep_last, compute_tps, extract_text_from_content, get_i64,
    now_ms, parse_timestamp_str_ms, user_home_dir, FileParseContext, ParsedLineResult,
    ProviderLogParser,
};

#[derive(Deserialize)]
#[serde(untagged)]
enum FastTimestamp<'a> {
    Int(i64),
    Float(f64),
    Str(Cow<'a, str>),
}

impl FastTimestamp<'_> {
    fn to_ms(&self) -> Option<i64> {
        match self {
            Self::Int(num) => Some(if num.abs() < 10_000_000_000 {
                num * 1000
            } else {
                *num
            }),
            Self::Float(num_f) if num_f.is_finite() => {
                Some(if num_f.abs() < 10_000_000_000.0 {
                    (num_f * 1000.0).round() as i64
                } else {
                    num_f.round() as i64
                })
            }
            Self::Str(s) => parse_timestamp_str_ms(s),
            _ => None,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FastClaudeUsage {
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cache_creation_input_tokens: Option<i64>,
    cache_read_input_tokens: Option<i64>,
    thinking_tokens: Option<i64>,
    reasoning_tokens: Option<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FastClaudeMessage<'a> {
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
    usage: Option<FastClaudeUsage>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FastClaudePayload<'a> {
    #[serde(borrow, rename = "customTitle")]
    custom_title: Option<Cow<'a, str>>,
}

/// Zero-DOM typed projection of a Claude Code JSONL line. Skips bulky `message.content`
/// arrays/blocks completely unless a line actually needs to extract the session's initial title.
#[derive(Default, Deserialize)]
#[serde(default)]
struct FastClaudeLine<'a> {
    #[serde(borrow, rename = "type")]
    entry_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    subtype: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "sessionId")]
    session_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<FastTimestamp<'a>>,
    #[serde(borrow)]
    uuid: Option<Cow<'a, str>>,
    #[serde(rename = "isMeta")]
    is_meta: bool,
    #[serde(rename = "isCompactSummary")]
    is_compact: bool,
    #[serde(rename = "isApiErrorMessage")]
    is_api_error: bool,
    #[serde(rename = "isSidechain")]
    is_sidechain: bool,
    #[serde(borrow, rename = "customTitle")]
    custom_title: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "aiTitle")]
    ai_title: Option<Cow<'a, str>>,
    #[serde(borrow)]
    title: Option<Cow<'a, str>>,
    #[serde(borrow)]
    summary: Option<Cow<'a, str>>,
    #[serde(borrow, rename = "systemPayload")]
    system_payload: Option<FastClaudePayload<'a>>,
    #[serde(borrow)]
    message: Option<FastClaudeMessage<'a>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct UserMessageContentOnly {
    message: Option<UserContentHolder>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct UserContentHolder {
    content: Option<Value>,
}

#[derive(Debug, Default, Clone)]
pub struct ClaudeCodeParser;

impl ClaudeCodeParser {
    pub fn new() -> Self {
        Self
    }
}

impl ProviderLogParser for ClaudeCodeParser {
    fn provider_id(&self) -> &str {
        provider_ids::CLAUDE_CODE
    }

    fn default_roots(&self) -> Vec<PathBuf> {
        let Some(home) = user_home_dir() else {
            return Vec::new();
        };
        std::iter::once(home.join(".claude"))
            .chain(cindy::account_homes(&home, "claude"))
            .map(|config_dir| config_dir.join("projects"))
            .collect()
    }

    fn matches_file(&self, path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
    }

    fn init_context(&self, path: &Path, device_id: &str) -> FileParseContext {
        let session_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("claude-session")
            .to_string();
        let parent_label = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(sanitize_claude_project_dir)
            .unwrap_or_else(|| "workspace".to_string());

        FileParseContext {
            file_path: path.to_string_lossy().to_string(),
            device_id: device_id.to_string(),
            session_id,
            project_label: parent_label,
            ..Default::default()
        }
    }

    fn logged_session_id(&self, line: &[u8]) -> Option<String> {
        crate::providers::LoggedSessionIds::read(line).claude()
    }

    fn parse_line(&self, line: &str, ctx: &mut FileParseContext) -> Option<ParsedLineResult> {
        ctx.line_number += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let Ok(parsed) = serde_json::from_str::<FastClaudeLine<'_>>(trimmed) else {
            return None;
        };

        if let Some(sid) = parsed.session_id.as_deref() {
            let sid_trimmed = sid.trim();
            if !sid_trimmed.is_empty() {
                ctx.enter_session(sid_trimmed);
            }
        }
        if let Some(cwd) = parsed.cwd.as_deref() {
            if ctx.last_raw_cwd.as_deref() != Some(cwd) {
                ctx.project_label = sanitize_project_label(Some(cwd));
                ctx.last_raw_cwd = Some(cwd.to_string());
            }
        }

        let ts_ms = parsed
            .timestamp
            .as_ref()
            .and_then(FastTimestamp::to_ms)
            .unwrap_or_else(now_ms);
        let entry_type = parsed.entry_type.as_deref().unwrap_or("");
        let is_meta = parsed.is_meta;
        let is_compact = parsed.is_compact;
        let is_api_error = parsed.is_api_error;
        let is_sidechain = parsed.is_sidechain;
        if is_sidechain
            && (ctx.file_path.contains("/subagents/") || ctx.file_path.contains("\\subagents\\"))
            && ctx.session_id.to_ascii_lowercase().starts_with("agent-")
        {
            ctx.mark_background_session("Claude Subagent", ts_ms);
        }

        let explicit_name: Option<(&str, &'static str)> = match entry_type {
            "custom-title" => parsed
                .custom_title
                .as_deref()
                .or(parsed.title.as_deref())
                .map(|t| (t, "explicit")),
            "ai-title" => parsed
                .ai_title
                .as_deref()
                .or(parsed.title.as_deref())
                .map(|t| (t, "generated")),
            _ if parsed.subtype.as_deref() == Some("custom_title") => parsed
                .system_payload
                .as_ref()
                .and_then(|p| p.custom_title.as_deref())
                .map(|t| (t, "explicit")),
            _ => None,
        };

        if let Some((name, source)) = explicit_name {
            ctx.record_session_title(name, source, ts_ms);
        } else if let Some(name) = parsed.custom_title.as_deref() {
            ctx.record_session_title(name, "explicit", ts_ms);
        } else if entry_type == "summary" {
            // Older versions name a session by its summary.
            if let Some(name) = parsed.summary.as_deref() {
                ctx.record_session_title(name, "generated", ts_ms);
            }
        }

        if entry_type == "user" || entry_type == "tool_result" {
            if entry_type == "user"
                && !is_meta
                && !is_compact
                && !is_sidechain
                && ctx.would_accept_derived_title(ts_ms)
            {
                if let Ok(holder) = serde_json::from_str::<UserMessageContentOnly>(trimmed) {
                    if let Some(text) =
                        extract_text_from_content(holder.message.as_ref().and_then(|m| m.content.as_ref()))
                    {
                        ctx.record_session_title(&text, "derived", ts_ms);
                    }
                }
            }
            if !is_meta && !is_compact {
                ctx.last_prompt_ts_ms = Some(ts_ms);
            }
            return None;
        }

        if entry_type != "assistant" || is_api_error {
            return None;
        }

        let message = parsed.message.as_ref()?;
        let usage = message.usage.as_ref()?;
        let model_id = message
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("claude-sonnet-4-5")
            .to_string();

        let input_tokens = usage.input_tokens.unwrap_or(0).max(0);
        let output_tokens = usage.output_tokens.unwrap_or(0).max(0);
        let cache_write_tokens = usage.cache_creation_input_tokens.unwrap_or(0).max(0);
        let cache_read_tokens = usage.cache_read_input_tokens.unwrap_or(0).max(0);
        let reasoning_tokens = usage
            .thinking_tokens
            .or(usage.reasoning_tokens)
            .unwrap_or(0)
            .max(0);

        let total = input_tokens
            + output_tokens
            + cache_write_tokens
            + cache_read_tokens
            + reasoning_tokens;
        if total == 0 || model_id == "<synthetic>" {
            return None;
        }

        let effective_output = output_tokens + reasoning_tokens;
        let message_id = message
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (duration_ms, ttft_ms, tps_output_tokens, tps_duration_ms) = if let Some(msg_id) = message_id {
            let turn = ctx.resolve_message_turn(msg_id, ts_ms, effective_output);
            let anchor = turn.turn_prompt_ts_ms.unwrap_or(turn.first_chunk_ts_ms);
            let delta = ts_ms - anchor;
            let dur = if delta > 0 && delta <= 600_000 {
                Some(delta)
            } else {
                None
            };
            let ttft = turn.turn_prompt_ts_ms.and_then(|p| {
                let d = turn.first_chunk_ts_ms - p;
                if d > 0 && d <= 600_000 {
                    Some(d)
                } else {
                    None
                }
            });
            let tps_tok = if turn.turn_prompt_ts_ms.is_some() {
                if ttft.unwrap_or(0) > 2_000 && ts_ms > turn.first_chunk_ts_ms {
                    effective_output.saturating_sub(turn.first_chunk_output_tokens)
                } else {
                    effective_output
                }
            } else {
                effective_output.saturating_sub(turn.first_chunk_output_tokens)
            };
            let decode_dur = if turn.turn_prompt_ts_ms.is_some()
                && ttft.unwrap_or(0) > 2_000
                && ts_ms - turn.first_chunk_ts_ms >= 500
            {
                Some(ts_ms - turn.first_chunk_ts_ms)
            } else {
                dur
            };
            (dur, ttft, tps_tok, decode_dur)
        } else {
            let dur = ctx
                .last_prompt_ts_ms
                .take()
                .and_then(|prev| {
                    let delta = ts_ms - prev;
                    if delta > 0 && delta <= 600_000 {
                        Some(delta)
                    } else {
                        None
                    }
                });
            (dur, None, effective_output, dur)
        };
        let output_tps = if is_compact {
            None
        } else {
            compute_tps(tps_output_tokens, tps_duration_ms)
        };

        // Prefer Anthropic's globally unique `message.id` so multi-block assistant records
        // referencing the same API response collapse idempotently rather than double-counting.
        let event_id = if let Some(id) = message_id {
            compute_event_id(provider_ids::CLAUDE_CODE, &ctx.session_id, id, 0)
        } else if let Some(uuid) = parsed.uuid.as_deref() {
            compute_event_id(provider_ids::CLAUDE_CODE, &ctx.session_id, uuid, ts_ms)
        } else {
            let step = format!("line-{}", ctx.line_number);
            compute_event_id(provider_ids::CLAUDE_CODE, &ctx.session_id, &step, ts_ms)
        };

        Some(ParsedLineResult {
            event: Some(NormalizedUsageEvent {
                event_id,
                device_id: ctx.device_id.clone(),
                provider_id: provider_ids::CLAUDE_CODE.to_string(),
                session_id: ctx.session_id.clone(),
                project_label: ctx.project_label.clone(),
                model_id,
                timestamp_ms: ts_ms,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                reasoning_tokens,
                observable_only: false,
                duration_ms,
                ttft_ms,
                output_tps,
                estimated_cost_micro_usd: 0,
                cache_saved_micro_usd: 0,
            }),
            rate_limits: Vec::new(),
            balance: None,
        })
    }

    fn finalize_batch(&self, events: Vec<NormalizedUsageEvent>) -> Vec<NormalizedUsageEvent> {
        collapse_duplicate_events_keep_last(events)
    }
}

fn sanitize_claude_project_dir(encoded: &str) -> String {
    let trimmed = encoded.trim();
    if trimmed.is_empty() {
        return "workspace".to_string();
    }
    trimmed
        .rsplit(['-', '_', '/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(trimmed)
        .chars()
        .take(48)
        .collect()
}

/// Read-only summary parsed from `~/.claude/stats-cache.json` for historical cold-start reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ClaudeStatsCacheSummary {
    pub version: Option<i64>,
    pub total_sessions: i64,
    pub total_messages: i64,
    pub daily_activity_days: usize,
    pub model_totals: HashMap<String, i64>,
}

/// Read `~/.claude/stats-cache.json` strictly read-only with shared read access.
pub fn read_claude_stats_cache(path: &Path) -> CollectorResult<Option<ClaudeStatsCacheSummary>> {
    if !path.exists() {
        return Ok(None);
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    let mut file = opts.open(path)?;
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(None);
    };

    let version = val.get("version").and_then(|v| v.as_i64());
    let total_sessions = get_i64(&val, &["totalSessions", "total_sessions"]);
    let total_messages = get_i64(&val, &["totalMessages", "total_messages"]);
    let daily_activity_days = val
        .get("dailyActivity")
        .and_then(|v| v.as_array())
        .map(Vec::len)
        .unwrap_or(0);

    let mut model_totals = HashMap::new();
    if let Some(model_usage) = val.get("modelUsage").and_then(|v| v.as_object()) {
        for (model, stats) in model_usage {
            let sum = get_i64(stats, &["inputTokens", "input_tokens"])
                + get_i64(stats, &["outputTokens", "output_tokens"])
                + get_i64(stats, &["cacheReadInputTokens", "cache_read_input_tokens"])
                + get_i64(stats, &["cacheCreationInputTokens", "cache_creation_input_tokens"]);
            model_totals.insert(model.clone(), sum);
        }
    }

    Ok(Some(ClaudeStatsCacheSummary {
        version,
        total_sessions,
        total_messages,
        daily_activity_days,
        model_totals,
    }))
}

pub fn default_claude_stats_cache_path() -> Option<PathBuf> {
    user_home_dir().map(|h| h.join(".claude").join("stats-cache.json"))
}

// Keep unused `File` import warning away on non-windows or ensure clean imports
#[allow(dead_code)]
fn _touch_file_type(_: Option<File>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn compute_tps_rejects_short_bursts_small_outputs_and_spikes() {
        assert_eq!(compute_tps(500, Some(400)), None);
        assert_eq!(compute_tps(11, Some(1_000)), None);
        assert_eq!(compute_tps(5_000, Some(1_000)), None);
        let ok = compute_tps(120, Some(2_000)).expect("valid tps");
        assert!((ok - 60.0).abs() < 1e-6);
    }

    #[test]
    fn multi_chunk_streaming_preserves_turn_duration_and_ttft() {
        let parser = ClaudeCodeParser;
        let path = Path::new("C:/tmp/.claude/projects/alpha/sess-stream.jsonl");
        let mut ctx = parser.init_context(path, "dev-1");

        let prompt = r#"{"type":"user","timestamp":"2026-11-10T10:00:00.000Z","message":{"role":"user","content":"hi"}}"#;
        let chunk1 = r#"{"type":"assistant","timestamp":"2026-11-10T10:00:00.250Z","message":{"id":"msg_stream_1","model":"claude-sonnet-4-5","usage":{"input_tokens":1000,"output_tokens":10,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#;
        let chunk2 = r#"{"type":"assistant","timestamp":"2026-11-10T10:00:02.000Z","message":{"id":"msg_stream_1","model":"claude-sonnet-4-5","usage":{"input_tokens":1000,"output_tokens":160,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#;

        assert!(parser.parse_line(prompt, &mut ctx).is_none());
        let e1 = parser
            .parse_line(chunk1, &mut ctx)
            .and_then(|r| r.event)
            .expect("chunk1");
        assert_eq!(e1.duration_ms, Some(250));
        assert_eq!(e1.ttft_ms, Some(250));
        // chunk1 duration < 300ms => output_tps rejected
        assert_eq!(e1.output_tps, None);

        let e2 = parser
            .parse_line(chunk2, &mut ctx)
            .and_then(|r| r.event)
            .expect("chunk2");
        assert_eq!(e2.duration_ms, Some(2_000));
        assert_eq!(e2.ttft_ms, Some(250));
        let tps = e2.output_tps.expect("chunk2 tps");
        assert!((tps - 80.0).abs() < 1e-6);

        let collapsed = parser.finalize_batch(vec![e1, e2]);
        assert_eq!(collapsed.len(), 1);
        assert_eq!(collapsed[0].output_tokens, 160);
        assert_eq!(collapsed[0].duration_ms, Some(2_000));
        assert_eq!(collapsed[0].ttft_ms, Some(250));
        assert!((collapsed[0].output_tps.expect("final tps") - 80.0).abs() < 1e-6);
    }

    #[test]
    fn multi_chunk_without_prompt_uses_incremental_tokens_and_rejects_buffered_flushes() {
        let parser = ClaudeCodeParser;
        let path = Path::new("C:/tmp/.claude/projects/alpha/sess-noprompt.jsonl");
        let mut ctx = parser.init_context(path, "dev-1");

        let chunk1 = r#"{"type":"assistant","timestamp":"2026-11-10T10:00:01.000Z","message":{"id":"msg_np","model":"claude-sonnet-4-5","usage":{"input_tokens":500,"output_tokens":5}}}"#;
        let fast_chunk = r#"{"type":"assistant","timestamp":"2026-11-10T10:00:01.100Z","message":{"id":"msg_np","model":"claude-sonnet-4-5","usage":{"input_tokens":500,"output_tokens":80}}}"#;
        let final_chunk = r#"{"type":"assistant","timestamp":"2026-11-10T10:00:03.000Z","message":{"id":"msg_np","model":"claude-sonnet-4-5","usage":{"input_tokens":500,"output_tokens":120}}}"#;

        let e1 = parser.parse_line(chunk1, &mut ctx).and_then(|r| r.event).expect("c1");
        assert_eq!(e1.duration_ms, None);
        assert_eq!(e1.output_tps, None);

        let e2 = parser.parse_line(fast_chunk, &mut ctx).and_then(|r| r.event).expect("c2");
        assert_eq!(e2.duration_ms, Some(100));
        assert_eq!(e2.output_tps, None);

        let e3 = parser.parse_line(final_chunk, &mut ctx).and_then(|r| r.event).expect("c3");
        assert_eq!(e3.duration_ms, Some(2_000));
        assert_eq!(e3.ttft_ms, None);
        // Subtracts baseline chunk1 output (5 tokens) so only incremental tokens in 2.0s count
        let tps = e3.output_tps.expect("final tps");
        assert!((tps - 57.5).abs() < 1e-6);

        // Simulated buffered flush without prior prompt: 600 tokens in chunk A, 605 in chunk B 600ms later
        let flush1 = r#"{"type":"assistant","timestamp":"2026-11-10T10:01:00.000Z","message":{"id":"msg_flush","model":"claude-sonnet-4-5","usage":{"input_tokens":500,"output_tokens":600}}}"#;
        let flush2 = r#"{"type":"assistant","timestamp":"2026-11-10T10:01:00.600Z","message":{"id":"msg_flush","model":"claude-sonnet-4-5","usage":{"input_tokens":500,"output_tokens":605}}}"#;
        let f1 = parser.parse_line(flush1, &mut ctx).and_then(|r| r.event).expect("f1");
        let f2 = parser.parse_line(flush2, &mut ctx).and_then(|r| r.event).expect("f2");
        assert_eq!(f1.output_tps, None);
        assert_eq!(f2.output_tps, None);

        // Extracts prompt title and customTitle while ignoring isMeta synthetic prompts
        let meta_user = r#"{"type":"user","isMeta":true,"timestamp":"2026-11-10T10:02:00.000Z","message":{"role":"user","content":"<local-command-caveat>ignore</local-command-caveat>"}}"#;
        let real_user = r#"{"type":"user","timestamp":"2026-11-10T10:02:05.000Z","message":{"role":"user","content":"Fix TPS spikes in overview"}}"#;
        let explicit = r#"{"type":"custom-title","timestamp":"2026-11-10T10:02:10.000Z","title":"Speed Spike Investigation"}"#;
        assert!(parser.parse_line(meta_user, &mut ctx).is_none());
        assert_eq!(ctx.last_prompt_ts_ms, None);
        assert!(parser.parse_line(real_user, &mut ctx).is_none());
        assert_eq!(
            ctx.session_title.as_ref().map(|t| (t.0.as_str(), t.1.as_str())),
            Some(("Fix TPS spikes in overview", "derived"))
        );
        assert!(parser.parse_line(explicit, &mut ctx).is_none());
        assert_eq!(
            ctx.session_title.as_ref().map(|t| (t.0.as_str(), t.1.as_str())),
            Some(("Speed Spike Investigation", "explicit"))
        );
    }

    #[test]
    fn generated_session_name_beats_the_prompt_but_not_a_rename() {
        let parser = ClaudeCodeParser;
        let mut ctx = parser.init_context(Path::new("/tmp/.claude/projects/alpha/s1.jsonl"), "dev-1");
        let title = |ctx: &FileParseContext| ctx.session_title.clone().map(|t| (t.0, t.1));
        let named = |name: &str, source: &str| Some((name.to_string(), source.to_string()));

        parser.parse_line(r#"{"type":"user","timestamp":"2026-12-20T10:00:00Z","message":{"role":"user","content":"please fix this"}}"#, &mut ctx);
        // After a restart the first prompt is locked, but names are still accepted.
        ctx.lock_non_explicit_title = true;
        parser.parse_line(r#"{"type":"ai-title","aiTitle":"Heatmap","sessionId":"s1"}"#, &mut ctx);
        assert_eq!(title(&ctx), named("Heatmap", "generated"));
        parser.parse_line(r#"{"type":"ai-title","aiTitle":"Heatmap aspect","sessionId":"s1"}"#, &mut ctx);
        assert_eq!(title(&ctx), named("Heatmap aspect", "generated"));
        assert!(ctx.take_session_title_record("claude_code").is_some());
        // Claude Code repeats the name every turn.
        parser.parse_line(r#"{"type":"ai-title","aiTitle":"Heatmap aspect","sessionId":"s1"}"#, &mut ctx);
        assert!(ctx.take_session_title_record("claude_code").is_none());
        parser.parse_line(r#"{"type":"custom-title","customTitle":"My heatmap","sessionId":"s1"}"#, &mut ctx);
        parser.parse_line(r#"{"type":"ai-title","aiTitle":"Heatmap aspect","sessionId":"s1"}"#, &mut ctx);
        assert_eq!(title(&ctx), named("My heatmap", "explicit"));
    }
}
