use std::collections::HashMap;
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::{Decimal, RoundingStrategy};

pub mod balance_parsers;
pub mod remote_sync;
pub use balance_parsers::{
    kimi_profile_tier_hint, parse_deepseek_balance, parse_kimi_coding_usages,
    parse_kimi_user_level, parse_minimax_remains, parse_moonshot_balance,
    parse_official_balance_payload, parse_qcode_usage, OfficialBalanceApplyResult,
    KIMI_PROFILE_HINT_SOURCE,
};
pub use remote_sync::{
    compute_catalog_hash, format_exchange_rate, parse_litellm_catalog, parse_models_dev_catalog,
    parse_remote_exchange_rate_json,
};

use crate::domain::{provider_ids, CurrencyCode, ModelPricingEntry, NormalizedUsageEvent};
use crate::error::{CoreError, CoreResult};

const ONE_MILLION: i64 = 1_000_000;

/// Helper to build a built-in pricing entry using USD per 1M tokens.
#[allow(clippy::too_many_arguments)]
fn entry(
    model_pattern: &str,
    provider_id: &str,
    input_usd_per_m: f64,
    output_usd_per_m: f64,
    cache_read_usd_per_m: f64,
    cache_write_usd_per_m: f64,
    reasoning_usd_per_m: f64,
) -> ModelPricingEntry {
    let to_micro = |usd: f64| -> i64 { (usd * 1_000_000.0).round() as i64 };
    ModelPricingEntry {
        model_pattern: model_pattern.to_string(),
        provider_id: provider_id.to_string(),
        input_per_m_micro_usd: to_micro(input_usd_per_m),
        output_per_m_micro_usd: to_micro(output_usd_per_m),
        cache_read_per_m_micro_usd: to_micro(cache_read_usd_per_m),
        cache_write_per_m_micro_usd: to_micro(cache_write_usd_per_m),
        reasoning_per_m_micro_usd: to_micro(reasoning_usd_per_m),
        is_user_override: false,
        effective_from: "2026-01-01".to_string(),
    }
}

/// Built-in official public model pricing catalog (micro-USD per 1M tokens).
pub fn default_pricing_catalog() -> Vec<ModelPricingEntry> {
    vec![
        // Anthropic Claude models (Claude Code)
        entry("claude-opus-4-6", provider_ids::CLAUDE_CODE, 15.0, 75.0, 1.50, 18.75, 75.0),
        entry("claude-opus-4-5", provider_ids::CLAUDE_CODE, 15.0, 75.0, 1.50, 18.75, 75.0),
        entry("claude-opus-4", provider_ids::CLAUDE_CODE, 15.0, 75.0, 1.50, 18.75, 75.0),
        entry("claude-sonnet-4-6", provider_ids::CLAUDE_CODE, 3.0, 15.0, 0.30, 3.75, 15.0),
        entry("claude-sonnet-4-5", provider_ids::CLAUDE_CODE, 3.0, 15.0, 0.30, 3.75, 15.0),
        entry("claude-sonnet-4", provider_ids::CLAUDE_CODE, 3.0, 15.0, 0.30, 3.75, 15.0),
        entry("claude-3-7-sonnet", provider_ids::CLAUDE_CODE, 3.0, 15.0, 0.30, 3.75, 15.0),
        entry("claude-3-5-sonnet", provider_ids::CLAUDE_CODE, 3.0, 15.0, 0.30, 3.75, 15.0),
        entry("claude-haiku-4-5", provider_ids::CLAUDE_CODE, 1.0, 5.0, 0.10, 1.25, 5.0),
        entry("claude-3-5-haiku", provider_ids::CLAUDE_CODE, 0.80, 4.0, 0.08, 1.00, 4.0),
        entry("_default_claude_code", provider_ids::CLAUDE_CODE, 3.0, 15.0, 0.30, 3.75, 15.0),
        // OpenAI / Codex models
        entry("gpt-5.3-codex", provider_ids::CODEX, 2.0, 16.0, 0.50, 0.0, 16.0),
        entry("gpt-5.2-codex", provider_ids::CODEX, 1.75, 14.0, 0.175, 0.0, 14.0),
        entry("gpt-5.1-codex", provider_ids::CODEX, 1.25, 10.0, 0.125, 0.0, 10.0),
        entry("gpt-5-codex", provider_ids::CODEX, 1.25, 10.0, 0.125, 0.0, 10.0),
        entry("gpt-5", provider_ids::CODEX, 1.25, 10.0, 0.125, 0.0, 10.0),
        entry("gpt-5-mini", provider_ids::CODEX, 0.25, 2.0, 0.025, 0.0, 2.0),
        entry("codex-mini-latest", provider_ids::CODEX, 1.50, 6.0, 0.375, 0.0, 6.0),
        entry("o3", provider_ids::CODEX, 2.0, 8.0, 0.50, 0.0, 8.0),
        entry("o4-mini", provider_ids::CODEX, 1.10, 4.40, 0.275, 0.0, 4.40),
        entry("gpt-4.1", provider_ids::CODEX, 2.0, 8.0, 0.50, 0.0, 8.0),
        entry("gpt-4o", provider_ids::CODEX, 2.50, 10.0, 1.25, 0.0, 10.0),
        entry("_default_codex", provider_ids::CODEX, 1.25, 10.0, 0.125, 0.0, 10.0),
        // Google Gemini / Antigravity models
        entry("orchestrator", provider_ids::ANTIGRAVITY, 3.0, 15.0, 0.15, 0.0, 15.0),
        entry("gemini-4-neon", provider_ids::ANTIGRAVITY, 3.0, 15.0, 0.15, 0.0, 15.0),
        entry("gemini 4 argon", provider_ids::ANTIGRAVITY, 4.0, 20.0, 0.20, 0.0, 20.0),
        entry("gemini-4-argon", provider_ids::ANTIGRAVITY, 4.0, 20.0, 0.20, 0.0, 20.0),
        entry("gemini 4 carbon", provider_ids::ANTIGRAVITY, 4.0, 20.0, 0.20, 0.0, 20.0),
        entry("gemini-4-carbon", provider_ids::ANTIGRAVITY, 4.0, 20.0, 0.20, 0.0, 20.0),
        entry("gemini 4 hydrogen", provider_ids::ANTIGRAVITY, 1.50, 7.50, 0.075, 0.0, 7.50),
        entry("gemini-4-hydrogen", provider_ids::ANTIGRAVITY, 1.50, 7.50, 0.075, 0.0, 7.50),
        entry("gemini-flash-worker", provider_ids::ANTIGRAVITY, 1.50, 7.50, 0.075, 0.0, 7.50),
        entry("gpt-oss", provider_ids::ANTIGRAVITY, 1.0, 4.0, 0.10, 0.0, 4.0),
        entry("claude sonnet", provider_ids::ANTIGRAVITY, 3.0, 15.0, 0.30, 3.75, 15.0),
        entry("claude opus", provider_ids::ANTIGRAVITY, 15.0, 75.0, 1.50, 18.75, 75.0),
        entry("gemini-3-pro", provider_ids::ANTIGRAVITY, 2.0, 12.0, 0.20, 0.0, 12.0),
        entry("gemini-3-flash", provider_ids::ANTIGRAVITY, 0.50, 3.0, 0.05, 0.0, 3.0),
        entry("gemini-2.5-pro", provider_ids::ANTIGRAVITY, 1.25, 10.0, 0.125, 0.0, 10.0),
        entry("gemini-2.5-flash", provider_ids::ANTIGRAVITY, 0.30, 2.50, 0.03, 0.0, 2.50),
        entry("antigravity-planner", provider_ids::ANTIGRAVITY, 1.25, 10.0, 0.125, 0.0, 10.0),
        entry("antigravity-default", provider_ids::ANTIGRAVITY, 1.25, 10.0, 0.125, 0.0, 10.0),
        entry("_default_antigravity", provider_ids::ANTIGRAVITY, 1.25, 10.0, 0.125, 0.0, 10.0),
        // Kimi Code / Moonshot AI models
        entry("kimi-k2.5", provider_ids::KIMI_CODE, 0.60, 2.50, 0.15, 0.0, 2.50),
        entry("kimi-for-coding", provider_ids::KIMI_CODE, 0.60, 2.50, 0.15, 0.0, 2.50),
        entry("kimi-k2-thinking", provider_ids::KIMI_CODE, 0.60, 2.50, 0.15, 0.0, 2.50),
        entry("kimi-k2-turbo-preview", provider_ids::KIMI_CODE, 1.15, 8.00, 0.15, 0.0, 8.00),
        entry("kimi-k2-0905-preview", provider_ids::KIMI_CODE, 0.60, 2.50, 0.15, 0.0, 2.50),
        entry("kimi-k2", provider_ids::KIMI_CODE, 0.60, 2.50, 0.15, 0.0, 2.50),
        entry("kimi-latest", provider_ids::KIMI_CODE, 0.28, 1.40, 0.07, 0.0, 1.40),
        entry("moonshot-v1-128k", provider_ids::KIMI_CODE, 1.40, 2.80, 0.35, 0.0, 2.80),
        entry("moonshot-v1-32k", provider_ids::KIMI_CODE, 0.68, 1.40, 0.17, 0.0, 1.40),
        entry("moonshot-v1-8k", provider_ids::KIMI_CODE, 0.34, 0.68, 0.085, 0.0, 0.68),
        entry("_default_kimi_code", provider_ids::KIMI_CODE, 0.60, 2.50, 0.15, 0.0, 2.50),
        // DeepSeek Harness / Official DeepSeek V3 & R1 Prefix Cache pricing
        entry("deepseek-chat", provider_ids::DEEPSEEK_HARNESS, 0.28, 0.42, 0.028, 0.0, 0.42),
        entry("deepseek-reasoner", provider_ids::DEEPSEEK_HARNESS, 0.55, 2.19, 0.14, 0.0, 2.19),
        entry("deepseek-v3", provider_ids::DEEPSEEK_HARNESS, 0.28, 0.42, 0.028, 0.0, 0.42),
        entry("deepseek-r1", provider_ids::DEEPSEEK_HARNESS, 0.55, 2.19, 0.14, 0.0, 2.19),
        entry("_default_deepseek_harness", provider_ids::DEEPSEEK_HARNESS, 0.28, 0.42, 0.028, 0.0, 0.42),
        // MiniMax Code models
        entry("minimax-m2.5", provider_ids::MINIMAX_CODE, 0.30, 1.20, 0.03, 0.0, 1.20),
        entry("minimax-m2.1", provider_ids::MINIMAX_CODE, 0.30, 1.20, 0.03, 0.0, 1.20),
        entry("minimax-m2", provider_ids::MINIMAX_CODE, 0.30, 1.20, 0.03, 0.0, 1.20),
        entry("minimax-text-01", provider_ids::MINIMAX_CODE, 0.20, 1.10, 0.02, 0.0, 1.10),
        entry("_default_minimax_code", provider_ids::MINIMAX_CODE, 0.30, 1.20, 0.03, 0.0, 1.20),
        // QCode / Qwen models (gateway router also resolves routed models cross-provider)
        entry("qwen3-coder-plus", provider_ids::QCODE, 0.40, 1.60, 0.08, 0.0, 1.60),
        entry("qwen-max", provider_ids::QCODE, 1.60, 6.40, 0.32, 0.0, 6.40),
        entry("qwen-plus", provider_ids::QCODE, 0.40, 1.20, 0.08, 0.0, 1.20),
        entry("_default_qcode", provider_ids::QCODE, 1.50, 6.00, 0.15, 0.0, 6.00),
        // Workbuddy router fallback (real routed models resolve via cross-provider match)
        entry("_default_workbuddy", provider_ids::WORKBUDDY, 1.00, 4.00, 0.10, 0.0, 4.00),
    ]
}

/// Resolve the most specific pricing rule for `(provider_id, model_id)`.
/// Priority:
/// 1. User overrides (`is_user_override = true`) on matching provider > cross-provider override.
/// 2. Same-provider built-in pattern (exact > prefix > substring, longest first).
/// 3. Cross-provider built-in pattern (supports multi-backend routers like Workbuddy / QCode / custom rules).
/// 4. Provider-level `_default_<provider>` fallback.
type PricingRank = (u8, u8, u8, usize);

/// Pre-indexed pricing catalog for fast repeated lookups during ingestion and cost recomputation.
#[derive(Debug, Clone)]
pub struct PricingIndex {
    entries: Vec<ModelPricingEntry>,
    /// Lowercased `(model_pattern, provider_id, is_user_override, idx)` for non-default rules.
    patterns: Vec<(String, String, bool, usize)>,
    has_any_override: bool,
    /// Fast exact-match lookup keyed by `provider_lower -> model_lower -> best catalog index`.
    exact_by_provider: HashMap<String, HashMap<String, usize>>,
    /// Fast exact-match lookup for cross-provider / wildcard fallback keyed by `model_lower` -> best index.
    exact_cross_provider: HashMap<String, usize>,
    /// `_default_<provider>` fallback index keyed by `provider_lower`.
    default_by_provider: HashMap<String, usize>,
    /// First entry per `provider_lower` as last-resort fallback.
    first_by_provider: HashMap<String, usize>,
}

impl PricingIndex {
    pub fn new(entries: Vec<ModelPricingEntry>) -> Self {
        let mut patterns = Vec::with_capacity(entries.len());
        let mut has_any_override = false;
        let mut exact_by_provider: HashMap<String, HashMap<String, (PricingRank, usize)>> =
            HashMap::new();
        let mut exact_cross_provider: HashMap<String, (PricingRank, usize)> = HashMap::new();
        let mut default_by_provider: HashMap<String, usize> = HashMap::new();
        let mut first_by_provider: HashMap<String, usize> = HashMap::new();

        for (idx, item) in entries.iter().enumerate() {
            let pat_lower = item.model_pattern.trim().to_ascii_lowercase();
            let prov_lower = item.provider_id.trim().to_ascii_lowercase();
            if !prov_lower.is_empty() {
                first_by_provider.entry(prov_lower.clone()).or_insert(idx);
            }
            if pat_lower.is_empty() {
                continue;
            }
            if let Some(def_prov) = pat_lower.strip_prefix("_default_") {
                default_by_provider.entry(def_prov.to_string()).or_insert(idx);
                continue;
            }
            if item.is_user_override {
                has_any_override = true;
            }
            let override_rank = u8::from(item.is_user_override);
            let is_wildcard = prov_lower.is_empty() || prov_lower == "*";
            if !is_wildcard {
                let same_score: PricingRank = (override_rank, 1, 3, pat_lower.len());
                let prov_map = exact_by_provider.entry(prov_lower.clone()).or_default();
                match prov_map.get(&pat_lower) {
                    Some((best, _)) if *best >= same_score => {}
                    _ => {
                        prov_map.insert(pat_lower.clone(), (same_score, idx));
                    }
                }
            }
            let cross_provider_rank = u8::from(is_wildcard);
            let cross_score: PricingRank = (override_rank, cross_provider_rank, 3, pat_lower.len());
            match exact_cross_provider.get(&pat_lower) {
                Some((best, _)) if *best >= cross_score => {}
                _ => {
                    exact_cross_provider.insert(pat_lower.clone(), (cross_score, idx));
                }
            }
            patterns.push((pat_lower, prov_lower, item.is_user_override, idx));
        }

        Self {
            entries,
            patterns,
            has_any_override,
            exact_by_provider: exact_by_provider
                .into_iter()
                .map(|(p, m)| (p, m.into_iter().map(|(k, (_, i))| (k, i)).collect()))
                .collect(),
            exact_cross_provider: exact_cross_provider
                .into_iter()
                .map(|(k, (_, i))| (k, i))
                .collect(),
            default_by_provider,
            first_by_provider,
        }
    }

    pub fn entries(&self) -> &[ModelPricingEntry] {
        &self.entries
    }

    pub fn resolve(&self, provider_id: &str, model_id: &str) -> Option<&ModelPricingEntry> {
        let model_trimmed = model_id.trim();
        let prov_trimmed = provider_id.trim();
        let model_lower = if model_trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(model_trimmed.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(model_trimmed)
        };
        let provider_lower = if prov_trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(prov_trimmed.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(prov_trimmed)
        };

        // Fast path: O(1) exact same-provider hit with zero heap allocations.
        if let Some(&idx) = self
            .exact_by_provider
            .get(provider_lower.as_ref())
            .and_then(|m| m.get(model_lower.as_ref()))
        {
            let entry = &self.entries[idx];
            if entry.is_user_override || !self.has_any_override {
                return Some(entry);
            }
        }

        let mut best: Option<(PricingRank, usize)> = None;
        for (pat_lower, item_prov, is_override, idx) in &self.patterns {
            let match_kind = if model_lower.as_ref() == pat_lower.as_str() {
                Some(3u8)
            } else if model_lower.starts_with(pat_lower.as_str()) {
                Some(2u8)
            } else if model_lower.contains(pat_lower.as_str()) {
                Some(1u8)
            } else {
                None
            };
            if let Some(kind) = match_kind {
                let provider_match = item_prov.as_str() == provider_lower.as_ref()
                    || item_prov.is_empty()
                    || item_prov == "*";
                let score = (u8::from(*is_override), u8::from(provider_match), kind, pat_lower.len());
                if best.is_none_or(|(best_score, _)| score > best_score) {
                    best = Some((score, *idx));
                }
            }
        }

        if let Some((_, idx)) = best {
            return Some(&self.entries[idx]);
        }

        if let Some(&idx) = self.exact_cross_provider.get(model_lower.as_ref()) {
            return Some(&self.entries[idx]);
        }
        if let Some(&idx) = self.default_by_provider.get(provider_lower.as_ref()) {
            return Some(&self.entries[idx]);
        }
        self.first_by_provider
            .get(provider_lower.as_ref())
            .map(|&idx| &self.entries[idx])
    }
}

pub fn resolve_pricing<'a>(
    catalog: &'a [ModelPricingEntry],
    provider_id: &str,
    model_id: &str,
) -> Option<&'a ModelPricingEntry> {
    let model_lower = model_id.trim().to_ascii_lowercase();
    let provider_lower = provider_id.trim().to_ascii_lowercase();

    let mut best: Option<(PricingRank, &'a ModelPricingEntry)> = None;

    for item in catalog {
        let pat_raw = item.model_pattern.trim();
        if pat_raw.is_empty() {
            continue;
        }
        let pat_lower = if pat_raw.bytes().any(|b| b.is_ascii_uppercase()) {
            std::borrow::Cow::Owned(pat_raw.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(pat_raw)
        };
        if pat_lower.starts_with("_default_") {
            continue;
        }
        let provider_match = item.provider_id.eq_ignore_ascii_case(&provider_lower)
            || item.provider_id.is_empty()
            || item.provider_id == "*";

        let match_kind = if model_lower == pat_lower.as_ref() {
            Some(3u8)
        } else if model_lower.starts_with(pat_lower.as_ref()) {
            Some(2u8)
        } else if model_lower.contains(pat_lower.as_ref()) {
            Some(1u8)
        } else {
            None
        };

        if let Some(kind) = match_kind {
            let override_rank = u8::from(item.is_user_override);
            let provider_rank = u8::from(provider_match);
            let score = (override_rank, provider_rank, kind, pat_lower.len());
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, item));
            }
        }
    }

    if let Some((_, found)) = best {
        return Some(found);
    }

    let default_pattern = format!("_default_{provider_lower}");
    catalog
        .iter()
        .find(|item| item.model_pattern.eq_ignore_ascii_case(&default_pattern))
        .or_else(|| {
            catalog
                .iter()
                .find(|item| item.provider_id.eq_ignore_ascii_case(&provider_lower))
        })
}

/// Fixed-point cost evaluation result (micro-USD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputedCost {
    pub estimated_cost_micro_usd: i64,
    pub cache_saved_micro_usd: i64,
}

/// Compute cost and prompt-cache savings using exact fixed-point integer arithmetic
/// (equivalent to `Decimal` division by 1,000,000 with `MidpointAwayFromZero` rounding).
pub fn compute_event_cost(
    pricing: &ModelPricingEntry,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    reasoning_tokens: i64,
) -> CoreResult<ComputedCost> {
    const MILLION_128: i128 = ONE_MILLION as i128;
    const HALF_MILLION_128: i128 = MILLION_128 / 2;

    let term = |tokens: i64, rate_per_m: i64| -> i128 {
        i128::from(tokens.max(0)) * i128::from(rate_per_m.max(0))
    };

    let total_raw = term(input_tokens, pricing.input_per_m_micro_usd)
        .checked_add(term(output_tokens, pricing.output_per_m_micro_usd))
        .and_then(|v| v.checked_add(term(cache_read_tokens, pricing.cache_read_per_m_micro_usd)))
        .and_then(|v| v.checked_add(term(cache_write_tokens, pricing.cache_write_per_m_micro_usd)))
        .and_then(|v| v.checked_add(term(reasoning_tokens, pricing.reasoning_per_m_micro_usd)))
        .and_then(|v| v.checked_add(HALF_MILLION_128))
        .ok_or_else(|| CoreError::Validation("Cost overflowed i64 micro-USD".to_string()))?;

    let rounded_cost = i64::try_from(total_raw / MILLION_128)
        .map_err(|_| CoreError::Validation("Cost overflowed i64 micro-USD".to_string()))?;

    let saved_rate_diff =
        (i128::from(pricing.input_per_m_micro_usd.max(0))
            - i128::from(pricing.cache_read_per_m_micro_usd.max(0)))
        .max(0);
    let saved_raw = (i128::from(cache_read_tokens.max(0)) * saved_rate_diff)
        .checked_add(HALF_MILLION_128)
        .ok_or_else(|| {
            CoreError::Validation("Cache savings overflowed i64 micro-USD".to_string())
        })?;
    let rounded_saved = i64::try_from(saved_raw / MILLION_128).map_err(|_| {
        CoreError::Validation("Cache savings overflowed i64 micro-USD".to_string())
    })?;

    Ok(ComputedCost {
        estimated_cost_micro_usd: rounded_cost,
        cache_saved_micro_usd: rounded_saved,
    })
}

/// Enrich a `NormalizedUsageEvent` with calculated cost and cache savings using a pre-indexed catalog.
pub fn apply_pricing_to_event_indexed(
    event: &mut NormalizedUsageEvent,
    catalog: &PricingIndex,
) -> CoreResult<()> {
    if event.observable_only && event.total_tokens() == 0 {
        event.estimated_cost_micro_usd = 0;
        event.cache_saved_micro_usd = 0;
        return Ok(());
    }

    let Some(rule) = catalog.resolve(&event.provider_id, &event.model_id) else {
        event.estimated_cost_micro_usd = 0;
        event.cache_saved_micro_usd = 0;
        return Ok(());
    };

    let computed = compute_event_cost(
        rule,
        event.input_tokens,
        event.output_tokens,
        event.cache_read_tokens,
        event.cache_write_tokens,
        event.reasoning_tokens,
    )?;

    event.estimated_cost_micro_usd = computed.estimated_cost_micro_usd;
    event.cache_saved_micro_usd = computed.cache_saved_micro_usd;
    Ok(())
}

/// Enrich a `NormalizedUsageEvent` with calculated cost and cache savings.
pub fn apply_pricing_to_event(
    event: &mut NormalizedUsageEvent,
    catalog: &[ModelPricingEntry],
) -> CoreResult<()> {
    if event.observable_only && event.total_tokens() == 0 {
        event.estimated_cost_micro_usd = 0;
        event.cache_saved_micro_usd = 0;
        return Ok(());
    }

    let Some(rule) = resolve_pricing(catalog, &event.provider_id, &event.model_id) else {
        event.estimated_cost_micro_usd = 0;
        event.cache_saved_micro_usd = 0;
        return Ok(());
    };

    let computed = compute_event_cost(
        rule,
        event.input_tokens,
        event.output_tokens,
        event.cache_read_tokens,
        event.cache_write_tokens,
        event.reasoning_tokens,
    )?;

    event.estimated_cost_micro_usd = computed.estimated_cost_micro_usd;
    event.cache_saved_micro_usd = computed.cache_saved_micro_usd;
    Ok(())
}

/// Parse a string decimal exchange rate safely.
pub fn parse_exchange_rate(rate_str: &str) -> CoreResult<Decimal> {
    let rate = rate_str
        .trim()
        .parse::<Decimal>()
        .map_err(CoreError::Decimal)?;
    if rate <= Decimal::ZERO {
        return Err(CoreError::Validation(
            "USD to CNY exchange rate must be positive".to_string(),
        ));
    }
    Ok(rate)
}

/// Convert integer micro-USD into display currency (`USD` or `CNY`) with fixed-point rounding.
pub fn convert_micro_usd_to_currency(
    micro_usd: i64,
    currency: CurrencyCode,
    usd_to_cny_rate: Decimal,
) -> CoreResult<Decimal> {
    let usd = Decimal::from(micro_usd)
        / Decimal::from_i64(ONE_MILLION)
            .ok_or_else(|| CoreError::Validation("Decimal conversion failed".to_string()))?;

    let converted = match currency {
        CurrencyCode::Usd => usd,
        CurrencyCode::Cny => usd * usd_to_cny_rate,
    };

    Ok(converted
        .round_dp_with_strategy(6, RoundingStrategy::MidpointAwayFromZero)
        .normalize())
}

#[cfg(test)]
mod tests {
    #[test]
    fn kimi_user_level_reads_plan_name_and_free_threshold_only() {
        use super::parse_kimi_user_level;
        use serde_json::json;

        let paid = json!({
            "user_id": "u-1",
            "nickname": "someone",
            "user_level": 40,
            "user_level_name": " Allegretto "
        });
        assert_eq!(parse_kimi_user_level(&paid).as_deref(), Some("Allegretto"));

        let wrapped = json!({ "data": { "user_level_name": "Vivace" } });
        assert_eq!(parse_kimi_user_level(&wrapped).as_deref(), Some("Vivace"));

        let free_by_number = json!({ "user_level": 10, "user_level_name": "" });
        assert_eq!(parse_kimi_user_level(&free_by_number).as_deref(), Some("Free"));

        let unknown_paid_number = json!({ "user_level": "45" });
        assert_eq!(parse_kimi_user_level(&unknown_paid_number), None);
        assert_eq!(parse_kimi_user_level(&json!({})), None);
    }

    use super::*;
    use std::str::FromStr;

    #[test]
    fn exact_fixed_point_cost_avoids_float_drift() {
        let catalog = default_pricing_catalog();
        let sonnet = resolve_pricing(&catalog, "claude_code", "claude-sonnet-4-5-20250929")
            .expect("sonnet pricing exists");

        // 1,000,000 input ($3.00) + 500,000 output ($7.50) + 2,000,000 cache_read ($0.60) + 100,000 cache_write ($0.375)
        // Total = $11.475 = 11,475,000 micro-USD
        // Cache saved = 2,000,000 * ($3.00 - $0.30) / 1M = $5.40 = 5,400,000 micro-USD
        let res = compute_event_cost(sonnet, 1_000_000, 500_000, 2_000_000, 100_000, 0)
            .expect("compute succeeds");
        assert_eq!(res.estimated_cost_micro_usd, 11_475_000);
        assert_eq!(res.cache_saved_micro_usd, 5_400_000);
    }

    #[test]
    fn user_override_beats_builtin_model_rule() {
        let mut catalog = default_pricing_catalog();
        catalog.push(ModelPricingEntry {
            model_pattern: "claude-sonnet-4-5".to_string(),
            provider_id: "claude_code".to_string(),
            input_per_m_micro_usd: 1_500_000,
            output_per_m_micro_usd: 7_500_000,
            cache_read_per_m_micro_usd: 150_000,
            cache_write_per_m_micro_usd: 1_875_000,
            reasoning_per_m_micro_usd: 7_500_000,
            is_user_override: true,
            effective_from: "2026-11-01".to_string(),
        });

        let resolved =
            resolve_pricing(&catalog, "claude_code", "claude-sonnet-4-5-20250929").expect("found");
        assert!(resolved.is_user_override);
        assert_eq!(resolved.input_per_m_micro_usd, 1_500_000);
    }

    #[test]
    fn currency_conversion_is_exact() {
        let rate = Decimal::from_str("7.25").expect("valid decimal");
        let usd = convert_micro_usd_to_currency(1_500_000, CurrencyCode::Usd, rate)
            .expect("usd conversion");
        assert_eq!(usd.to_string(), "1.5");

        let cny = convert_micro_usd_to_currency(1_500_000, CurrencyCode::Cny, rate)
            .expect("cny conversion");
        assert_eq!(cny.to_string(), "10.875");
    }

    #[test]
    fn cross_provider_gateway_routing_uses_underlying_model_pricing() {
        let catalog = default_pricing_catalog();
        // Workbuddy routing to Claude Sonnet should resolve Claude's pricing rule instead of generic fallback
        let wb_sonnet =
            resolve_pricing(&catalog, "workbuddy", "claude-sonnet-4-5").expect("wb sonnet");
        assert_eq!(wb_sonnet.provider_id, "claude_code");
        assert_eq!(wb_sonnet.input_per_m_micro_usd, 3_000_000);

        // QCode routing to deepseek-reasoner should resolve DeepSeek pricing before qcode fallback
        let q_ds = resolve_pricing(&catalog, "qcode", "deepseek-reasoner").expect("qcode ds");
        assert_eq!(q_ds.provider_id, "deepseek_harness");

        // Unknown model under qcode falls back to _default_qcode rather than another provider's default
        let q_unknown = resolve_pricing(&catalog, "qcode", "qcode-mystery-v9").expect("q default");
        assert_eq!(q_unknown.model_pattern, "_default_qcode");
    }

    #[test]
    fn antigravity_canonical_models_resolve_to_dedicated_rules() {
        let catalog = default_pricing_catalog();
        let hydrogen =
            resolve_pricing(&catalog, provider_ids::ANTIGRAVITY, "gemini-4-hydrogen")
                .expect("hydrogen");
        assert_eq!(hydrogen.model_pattern, "gemini-4-hydrogen");
        assert_eq!(hydrogen.input_per_m_micro_usd, 1_500_000);
        assert_eq!(hydrogen.output_per_m_micro_usd, 7_500_000);
        assert_eq!(hydrogen.cache_read_per_m_micro_usd, 75_000);

        let neon =
            resolve_pricing(&catalog, provider_ids::ANTIGRAVITY, "gemini-4-neon").expect("neon");
        assert_eq!(neon.model_pattern, "gemini-4-neon");
        assert_eq!(neon.input_per_m_micro_usd, 3_000_000);
        assert_eq!(neon.output_per_m_micro_usd, 15_000_000);
        assert_eq!(neon.cache_read_per_m_micro_usd, 150_000);

        for model in ["gemini-4-carbon", "gemini-4-argon"] {
            let rule = resolve_pricing(&catalog, provider_ids::ANTIGRAVITY, model).expect(model);
            assert_eq!(rule.model_pattern, model);
            assert_eq!(rule.input_per_m_micro_usd, 4_000_000);
            assert_eq!(rule.output_per_m_micro_usd, 20_000_000);
            assert_eq!(rule.cache_read_per_m_micro_usd, 200_000);
        }

        assert_eq!(
            resolve_pricing(&catalog, provider_ids::ANTIGRAVITY, "orchestrator-future")
                .map(|r| r.model_pattern.as_str()),
            Some("orchestrator")
        );
    }
}
