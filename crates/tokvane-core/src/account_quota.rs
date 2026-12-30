//! Merges the quota readings of one provider account that is signed in on several devices.
//!
//! A quota belongs to the account, not to the device, so two devices using the same account report
//! two readings of the same number. Readings are never added up: the freshest one wins.
//!
//! Accounts are matched by `account_key`, a one-way fingerprint taken with each reading. The Antigravity
//! CLI exposes no account identity, and Codex readings may lack one (older versions, logins kept in the
//! system keychain), so those two can also be matched by evidence: their weekly cycle starts at the
//! account's first use, and two devices that report the same cycle end to the second are looking at the
//! same account. Anything unproven stays separate.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::domain::{
    provider_ids, ObservedRateLimitWindow, ProviderBalanceSnapshot, QuotaUnit,
    RemotePaygSnapshot, RemoteSubscriptionSnapshot, SubscriptionWindowStatus,
};
use crate::error::CoreResult;
use crate::storage::repository::{
    default_payg_account_name, load_observed_rate_limit_change_times, load_observed_rate_limits,
    load_preferences, load_remote_payg_snapshots, load_remote_subscription_snapshots,
    load_subscription_plans, query_local_device, query_own_payg_accounts_conn, OwnPaygAccountRow,
    DAY_MS, HOUR_MS,
};
use crate::subscription::{evaluate_subscription_plan, quota_alert_level, SubscriptionPlanStatus};

/// Reported cycle ends jitter by a few seconds between readings.
const RESET_TOLERANCE_MS: i64 = 5_000;

/// One-way fingerprint of a provider account. Every part must be present: a partial identity (say, an
/// e-mail without its organization) could match two accounts with separate quotas.
pub fn compute_account_key(provider_id: &str, identity_parts: &[&str]) -> Option<String> {
    if identity_parts.is_empty() || identity_parts.iter().any(|p| p.trim().is_empty()) {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(b"tokenvane/account-key/v1");
    for part in std::iter::once(&provider_id).chain(identity_parts) {
        let part = part.trim();
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    Some(format!("v1:{}", hex::encode(&hasher.finalize()[..16])))
}

/// Device that contributed to a merged quota row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaDevice {
    pub device_id: String,
    pub device_display_name: String,
}

/// One quota window of one account, holding the freshest reading of all its devices.
///
/// `snapshot.device_id` / `plan_id` name a fixed member of the group, so the row keeps its identity no
/// matter which device reported last; `reported_by_device_id` is the device the numbers come from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergedSubscriptionSnapshot {
    #[serde(flatten)]
    pub snapshot: RemoteSubscriptionSnapshot,
    pub reported_by_device_id: String,
    pub devices: Vec<QuotaDevice>,
    /// `device::plan::window` ids of every row folded into this one.
    pub member_ids: Vec<String>,
}

/// One API balance or credits account, holding the freshest reading of all its devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPaygSnapshot {
    #[serde(flatten)]
    pub snapshot: RemotePaygSnapshot,
    pub reported_by_device_id: String,
    pub devices: Vec<QuotaDevice>,
    /// `device::account` ids of every row folded into this one.
    pub member_ids: Vec<String>,
}

/// One plan as seen by one device.
#[derive(Debug, Clone)]
struct QuotaNode {
    device_id: String,
    device_display_name: String,
    provider_id: String,
    plan_id: String,
    plan_name: String,
    monthly_fee_micro_usd: i64,
    account_key: Option<String>,
    /// Reliable unqualified long-cycle `(reset_ms, observed_or_fetched_ms)` retained from
    /// `provider_cycle_state` or PAYG cycle tags when a newer window reading omits `resets_at_ms`.
    fallback_long_cycle: Option<(i64, Option<i64>)>,
    /// Per-window reliable reset timestamps (`window_id_lower -> (reset_ms, observed_at_ms)`)
    /// retained across incomplete `NULL`-reset remote updates even when PAYG omits `cycle_reset_ms`.
    window_reliable_resets: HashMap<String, (i64, Option<i64>)>,
    rows: Vec<RemoteSubscriptionSnapshot>,
}

/// Plans on one or more devices that share an account.
#[derive(Debug, Clone)]
pub(crate) struct AccountQuotaGroup {
    pub provider_id: String,
    /// Known as soon as one member names it; the others were matched to that one by evidence.
    pub account_key: Option<String>,
    /// `(device_id, plan_id)` of every member.
    pub members: Vec<(String, String)>,
    pub devices: Vec<QuotaDevice>,
    pub rows: Vec<MergedSubscriptionSnapshot>,
}

impl AccountQuotaGroup {
    pub fn includes_device(&self, device_id: &str) -> bool {
        self.members.iter().any(|(dev, _)| dev == device_id)
    }
}

/// `(device_id, plan_id)` of a plan as one device reports it.
type PlanRef = (String, String);

/// `(provider, smaller plan ref, larger plan ref)`. Links name the plan, not just the device: what one
/// plan's cycle proves says nothing about a second plan on the same device.
type LinkKey = (String, PlanRef, PlanRef);

fn link_key(a: &QuotaNode, b: &QuotaNode) -> LinkKey {
    let plan_ref = |n: &QuotaNode| (n.device_id.clone(), n.plan_id.clone());
    let (x, y) = (plan_ref(a), plan_ref(b));
    let provider = a.provider_id.to_ascii_lowercase();
    if x <= y {
        (provider, x, y)
    } else {
        (provider, y, x)
    }
}

pub(crate) fn is_long_window(window_id: &str) -> bool {
    let id = window_id.to_ascii_lowercase();
    ["week", "7d", "month", "30d"].iter().any(|s| id.contains(s))
}

/// Whether an observed rate-limit window represents a weekly/monthly long cycle, checking explicit
/// `window_minutes` first (`>= 9_600` minutes) and falling back to window name only when duration
/// is absent.
pub fn is_long_cycle_observed_window(window_name: &str, window_minutes: Option<i64>) -> bool {
    match window_minutes {
        Some(m) if m >= 9_600 => true,
        Some(m) if m > 0 => false,
        _ => {
            let lower = window_name.to_ascii_lowercase();
            ["week", "7d", "month", "30d", "secondary"]
                .iter()
                .any(|s| lower.contains(s))
        }
    }
}

/// Logical pool key for an observed long-cycle quota window (`>= 9_600` minutes or named weekly/monthly).
/// Returns `None` for short windows (`5h`, `24h`). Unqualified long-cycle aliases (`secondary` 10080m,
/// `primary` 10080m, `7d`, `weekly`, `30d`) share `"long"`, while pool-qualified long-cycle windows
/// (`"3p-weekly"`, `"gemini-weekly"`) keep their distinct pool keys.
pub fn long_cycle_pool_key(window_name: &str, window_minutes: Option<i64>) -> Option<String> {
    if !is_long_cycle_observed_window(window_name, window_minutes) {
        return None;
    }
    if crate::subscription::is_pool_qualified_window_name(window_name) {
        Some(window_name.trim().to_ascii_lowercase())
    } else {
        Some("long".to_string())
    }
}

/// Extract an informative active long-cycle reset timestamp from an observed window.
/// Untouched `0%` windows report moving `now + 7d` placeholders and do not identify an account's cycle.
pub fn informative_long_cycle_reset_ms(obs: &ObservedRateLimitWindow) -> Option<i64> {
    if !is_long_cycle_observed_window(&obs.window_name, obs.window_minutes)
        || !obs.used_percent.is_finite()
        || obs.used_percent <= 0.0
    {
        return None;
    }
    obs.resets_at_ms.filter(|&ts| ts > obs.observed_at_ms)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CycleEvidence {
    Same,
    Different,
    None,
}

/// Compare the long cycles of two plans whose readings name no account.
fn compare_cycles(a: &QuotaNode, b: &QuotaNode, now_ms: i64) -> CycleEvidence {
    // An unused window reports "now + 7 days", which says nothing about the account.
    let long_readings = |node: &QuotaNode| -> Vec<(String, i64, Option<i64>, i64)> {
        node.rows
            .iter()
            .filter(|r| is_long_window(&r.window_id) && r.used_percent > 0.0)
            .filter_map(|r| {
                let dur_ms = window_hours(&r.window_id) * HOUR_MS;
                let win_lower = r.window_id.to_ascii_lowercase();
                let (reset, obs_ms) = match r.resets_at_ms {
                    Some(reset) => (reset, r.observed_at_ms),
                    None => {
                        let hint = if !crate::subscription::is_pool_qualified_window_name(&r.window_id)
                        {
                            node.fallback_long_cycle
                                .or_else(|| node.window_reliable_resets.get(&win_lower).copied())
                        } else {
                            node.window_reliable_resets.get(&win_lower).copied()
                        };
                        let (fb_reset, fb_obs) = hint?;
                        (fb_reset, fb_obs)
                    }
                };
                Some((win_lower, reset, obs_ms, dur_ms))
            })
            .collect()
    };
    let (left, right) = (long_readings(a), long_readings(b));
    let mut evidence = CycleEvidence::None;
    for (window_id, reset_a, obs_a, dur_a) in &left {
        for (_, reset_b, obs_b, dur_b) in right.iter().filter(|(id, ..)| id == window_id) {
            if (reset_a - reset_b).abs() <= RESET_TOLERANCE_MS {
                if *reset_a > now_ms && *reset_b > now_ms {
                    // A cycle ending on the hour may follow the calendar, which every account shares.
                    let past_hour = reset_a.rem_euclid(HOUR_MS);
                    if past_hour > RESET_TOLERANCE_MS && past_hour < HOUR_MS - RESET_TOLERANCE_MS {
                        evidence = CycleEvidence::Same;
                    }
                }
                continue;
            }
            // One window that disagrees while both cycles are/were running outweighs any match,
            // including when a delayed pull arrives after the older overlapping cycle expired.
            let both_running_now = *reset_a > now_ms && *reset_b > now_ms;
            let both_running_at_obs = if let (Some(oa), Some(ob)) = (obs_a, obs_b) {
                let latest_obs = (*oa).max(*ob);
                *reset_a > latest_obs.saturating_add(RESET_TOLERANCE_MS)
                    && *reset_b > latest_obs.saturating_add(RESET_TOLERANCE_MS)
            } else {
                false
            };
            let start_a = reset_a.saturating_sub(*dur_a);
            let start_b = reset_b.saturating_sub(*dur_b);
            let tol_a = if *dur_a <= 8 * DAY_MS { 60_000 } else { 2 * DAY_MS };
            let tol_b = if *dur_b <= 8 * DAY_MS { 60_000 } else { 2 * DAY_MS };
            let spans_overlap = (*reset_b > start_a.saturating_add(tol_a)
                && *reset_b < reset_a.saturating_sub(RESET_TOLERANCE_MS))
                || (*reset_a > start_b.saturating_add(tol_b)
                    && *reset_a < reset_b.saturating_sub(RESET_TOLERANCE_MS));
            if both_running_now || both_running_at_obs || spans_overlap {
                return CycleEvidence::Different;
            }
        }
    }
    evidence
}

/// Providers whose readings may name no account, so devices can be matched by their cycles.
pub(crate) fn is_matched_by_cycle(provider_id: &str) -> bool {
    [provider_ids::CODEX, provider_ids::ANTIGRAVITY]
        .iter()
        .any(|p| provider_id.eq_ignore_ascii_case(p))
}

/// Whether two plans may only be matched by evidence, because not both readings name their account.
fn needs_evidence(a: &QuotaNode, b: &QuotaNode) -> bool {
    a.device_id != b.device_id
        && (a.account_key.is_none() || b.account_key.is_none())
        && a.provider_id.eq_ignore_ascii_case(&b.provider_id)
        && is_matched_by_cycle(&a.provider_id)
}

/// Whether two plans may end up in one group. Being matched with the same third plan is not enough: that
/// device may have gone quiet before the two parted ways.
fn may_share_account(a: &QuotaNode, b: &QuotaNode, links: &HashSet<LinkKey>, now_ms: i64) -> bool {
    let same_key = a.account_key == b.account_key;
    if (a.account_key.is_some() && b.account_key.is_some()) || (!same_key && !needs_evidence(a, b)) {
        return same_key;
    }
    match compare_cycles(a, b, now_ms) {
        CycleEvidence::Same => true,
        CycleEvidence::Different => false,
        CycleEvidence::None => links.contains(&link_key(a, b)),
    }
}

/// When a reading stops describing the current cycle.
fn expires_at(row: &RemoteSubscriptionSnapshot) -> Option<i64> {
    row.resets_at_ms.or_else(|| {
        let observed = row.observed_at_ms?;
        Some(observed.saturating_add(window_hours(&row.window_id) * HOUR_MS))
    })
}

pub(crate) fn is_expired(row: &RemoteSubscriptionSnapshot, now_ms: i64) -> bool {
    expires_at(row).is_some_and(|ts| ts <= now_ms)
}

type Reading<'a> = (&'a QuotaNode, &'a RemoteSubscriptionSnapshot);

/// The freshest of several readings of one window.
fn freshest<'a>(readings: &[Reading<'a>], now_ms: i64) -> Option<Reading<'a>> {
    // However recent, a reading of a finished cycle must not hide the running one.
    let running: Vec<Reading> = readings
        .iter()
        .copied()
        .filter(|(_, r)| !is_expired(r, now_ms))
        .collect();
    let pool = if running.is_empty() { readings } else { &running };
    let (timed, untimed): (Vec<Reading>, Vec<Reading>) =
        pool.iter().copied().partition(|(_, r)| r.observed_at_ms.is_some());
    let newest = timed.into_iter().max_by(|(_, a), (_, b)| {
        a.observed_at_ms
            .cmp(&b.observed_at_ms)
            .then_with(|| a.used_percent.total_cmp(&b.used_percent))
    });
    match (newest, furthest_along(&untimed)) {
        (Some(a), Some(b)) => furthest_along(&[a, b]),
        (a, b) => a.or(b),
    }
}

/// Without observation times, use what a quota can do: cycles move forward, and usage only grows within
/// a cycle. The sync time would not help; it moves even when the reading is old.
fn furthest_along<'a>(readings: &[Reading<'a>]) -> Option<Reading<'a>> {
    let last_end = readings.iter().filter_map(|(_, r)| r.resets_at_ms).max();
    readings
        .iter()
        .copied()
        .filter(|(_, r)| {
            last_end.is_none_or(|end| {
                r.resets_at_ms.is_some_and(|ts| ts >= end.saturating_sub(RESET_TOLERANCE_MS))
            })
        })
        .max_by(|(_, a), (_, b)| {
            a.used_percent
                .total_cmp(&b.used_percent)
                .then(a.updated_at_ms.cmp(&b.updated_at_ms))
        })
}

fn row_id(device_id: &str, plan_id: &str, window_id: &str) -> String {
    format!("{device_id}::{plan_id}::{window_id}")
}

fn group_nodes(
    mut nodes: Vec<QuotaNode>,
    links: &HashSet<LinkKey>,
    now_ms: i64,
) -> Vec<AccountQuotaGroup> {
    nodes.sort_by(|a, b| (&a.device_id, &a.plan_id).cmp(&(&b.device_id, &b.plan_id)));

    // Proven matches first, remembered ones second, so an old link never blocks current evidence.
    let mut proven = Vec::new();
    let mut remembered = Vec::new();
    for i in 0..nodes.len() {
        for j in i + 1..nodes.len() {
            let (a, b) = (&nodes[i], &nodes[j]);
            if !a.provider_id.eq_ignore_ascii_case(&b.provider_id) {
                continue;
            }
            if a.account_key.is_some() && a.account_key == b.account_key {
                proven.push((i, j));
            } else if needs_evidence(a, b) {
                if compare_cycles(a, b, now_ms) == CycleEvidence::Same {
                    proven.push((i, j));
                } else if links.contains(&link_key(a, b)) {
                    remembered.push((i, j));
                }
            }
        }
    }
    let mut group_of: Vec<usize> = (0..nodes.len()).collect();
    for (i, j) in proven.into_iter().chain(remembered) {
        let (gi, gj) = (group_of[i], group_of[j]);
        if gi == gj {
            continue;
        }
        let compatible = (0..nodes.len()).filter(|&x| group_of[x] == gi).all(|x| {
            (0..nodes.len())
                .filter(|&y| group_of[y] == gj)
                .all(|y| may_share_account(&nodes[x], &nodes[y], links, now_ms))
        });
        if compatible {
            let (keep, drop) = (gi.min(gj), gi.max(gj));
            group_of.iter_mut().filter(|g| **g == drop).for_each(|g| *g = keep);
        }
    }

    let mut grouped: BTreeMap<usize, Vec<QuotaNode>> = BTreeMap::new();
    for (node, group) in nodes.into_iter().zip(group_of) {
        grouped.entry(group).or_default().push(node);
    }
    grouped.into_values().map(|g| merge_group(g, now_ms)).collect()
}

fn merge_group(nodes: Vec<QuotaNode>, now_ms: i64) -> AccountQuotaGroup {
    let mut devices: Vec<QuotaDevice> = Vec::new();
    for node in &nodes {
        if !devices.iter().any(|d| d.device_id == node.device_id) {
            devices.push(QuotaDevice {
                device_id: node.device_id.clone(),
                device_display_name: node.device_display_name.clone(),
            });
        }
    }
    devices.sort_by(|a, b| {
        (&a.device_display_name, &a.device_id).cmp(&(&b.device_display_name, &b.device_id))
    });
    let device_names = devices
        .iter()
        .map(|d| d.device_display_name.as_str())
        .collect::<Vec<_>>()
        .join(" + ");

    let anchor = &nodes[0];
    // Several plans on one device are separate purchases; other devices report the same ones again. A
    // device that could not tell the tier reports no fee.
    let mut fee_by_device: BTreeMap<&str, i64> = BTreeMap::new();
    for node in &nodes {
        *fee_by_device.entry(&node.device_id).or_default() += node.monthly_fee_micro_usd;
    }
    let monthly_fee_micro_usd = fee_by_device.into_values().max().unwrap_or(0);
    let priced = nodes
        .iter()
        .rev()
        .max_by_key(|n| n.monthly_fee_micro_usd)
        .unwrap_or(anchor);

    let mut by_window: BTreeMap<String, Vec<Reading>> = BTreeMap::new();
    for node in &nodes {
        for row in &node.rows {
            by_window
                .entry(row.window_id.to_ascii_lowercase())
                .or_default()
                .push((node, row));
        }
    }

    let rows = by_window
        .into_values()
        .filter_map(|readings| {
            let (reporter, best) = freshest(&readings, now_ms)?;
            // Only a device that has been away still reports this window; the others no longer do.
            let long_gone = expires_at(best).is_some_and(|ts| ts + DAY_MS < now_ms);
            if nodes.len() > 1 && long_gone {
                return None;
            }
            let window_id = readings[0].1.window_id.clone();
            // Every member counts, even one that does not report this window right now.
            let mut member_ids: BTreeSet<String> = nodes
                .iter()
                .map(|n| row_id(&n.device_id, &n.plan_id, &window_id))
                .collect();
            member_ids.extend(
                readings
                    .iter()
                    .map(|(n, r)| row_id(&n.device_id, &n.plan_id, &r.window_id)),
            );
            let mut snapshot = best.clone();
            snapshot.device_id = anchor.device_id.clone();
            snapshot.device_display_name = device_names.clone();
            snapshot.plan_id = anchor.plan_id.clone();
            snapshot.window_id = window_id;
            snapshot.plan_name = priced.plan_name.clone();
            snapshot.monthly_fee_micro_usd = monthly_fee_micro_usd;
            // Must not move backwards when another device becomes the reporter.
            snapshot.updated_at_ms = readings
                .iter()
                .map(|(_, r)| r.updated_at_ms)
                .max()
                .unwrap_or(best.updated_at_ms);
            let best_expired = is_expired(best, now_ms);
            snapshot.changed_at_ms = best.changed_at_ms.or_else(|| {
                readings
                    .iter()
                    .filter(|(_, r)| {
                        is_expired(r, now_ms) == best_expired
                            && (r.used_percent - best.used_percent).abs() < 0.05
                            && match (r.resets_at_ms, best.resets_at_ms) {
                                (Some(a), Some(b)) => (a - b).abs() <= 60_000,
                                (None, None) => true,
                                _ => false,
                            }
                    })
                    .filter_map(|(_, r)| r.changed_at_ms)
                    .max()
            });
            Some(MergedSubscriptionSnapshot {
                snapshot,
                reported_by_device_id: reporter.device_id.clone(),
                devices: devices.clone(),
                member_ids: member_ids.into_iter().collect(),
            })
        })
        .collect();

    let provider_id = anchor.provider_id.to_ascii_lowercase();
    let account_key = nodes.iter().find_map(|n| n.account_key.clone());
    AccountQuotaGroup {
        provider_id,
        account_key,
        members: nodes
            .iter()
            .map(|n| (n.device_id.clone(), n.plan_id.clone()))
            .collect(),
        devices,
        rows,
    }
}

type RemoteCycleHintMap = HashMap<(String, String), (i64, Option<i64>)>;

fn remote_payg_cycle_hints(conn: &Connection) -> CoreResult<RemoteCycleHintMap> {
    let payg_rows = load_remote_payg_snapshots(conn)?;
    let mut counts: HashMap<(String, String), usize> = HashMap::new();
    for r in &payg_rows {
        if r.enabled && has_official_payg_balance(r.currency.as_deref(), r.total_balance_micro) {
            *counts
                .entry((r.device_id.clone(), r.provider_id.to_ascii_lowercase()))
                .or_default() += 1;
        }
    }
    let mut hints = HashMap::new();
    for r in payg_rows {
        let key = (r.device_id, r.provider_id.to_ascii_lowercase());
        if r.enabled
            && r.account_key.is_none()
            && is_matched_by_cycle(&r.provider_id)
            && has_official_payg_balance(r.currency.as_deref(), r.total_balance_micro)
            && counts.get(&key).copied() == Some(1)
        {
            if let Some(reset_ms) = r.cycle_reset_ms {
                hints.insert(key, (reset_ms, r.fetched_at_ms));
            }
        }
    }
    Ok(hints)
}

fn local_cycle_state_hints(
    conn: &Connection,
) -> CoreResult<HashMap<String, (i64, Option<i64>)>> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT provider_id, active_reset_ms, active_observed_at_ms
        FROM provider_cycle_state
        WHERE pool_key = 'long' AND active_reset_ms IS NOT NULL
        "#,
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?.to_ascii_lowercase(),
            r.get::<_, i64>(1)?,
            r.get::<_, Option<i64>>(2)?,
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (pid, reset_ms, obs_ms) = row?;
        out.insert(pid, (reset_ms, obs_ms));
    }
    Ok(out)
}

type RemoteWindowReliableMap = HashMap<(String, String), HashMap<String, (i64, Option<i64>)>>;

fn load_remote_window_reliable_resets(conn: &Connection) -> CoreResult<RemoteWindowReliableMap> {
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT device_id, plan_id, window_id, last_reliable_reset_ms, observed_at_ms
        FROM remote_subscription_snapshots
        WHERE last_reliable_reset_ms IS NOT NULL AND used_percent > 0.0
        "#,
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?.to_ascii_lowercase(),
            r.get::<_, i64>(3)?,
            r.get::<_, Option<i64>>(4)?,
        ))
    })?;
    let mut map: RemoteWindowReliableMap = HashMap::new();
    for row in rows {
        let (dev, plan, win, reset_ms, obs_ms) = row?;
        map.entry((dev, plan))
            .or_default()
            .insert(win, (reset_ms, obs_ms));
    }
    Ok(map)
}

fn remote_nodes(conn: &Connection) -> CoreResult<Vec<QuotaNode>> {
    let payg_hints = remote_payg_cycle_hints(conn)?;
    let mut win_reliable = load_remote_window_reliable_resets(conn)?;
    let mut nodes: BTreeMap<(String, String), QuotaNode> = BTreeMap::new();
    for row in load_remote_subscription_snapshots(conn)? {
        let node = nodes
            .entry((row.device_id.clone(), row.plan_id.clone()))
            .or_insert_with(|| QuotaNode {
                device_id: row.device_id.clone(),
                device_display_name: row.device_display_name.clone(),
                provider_id: row.provider_id.clone(),
                plan_id: row.plan_id.clone(),
                plan_name: row.plan_name.clone(),
                monthly_fee_micro_usd: row.monthly_fee_micro_usd,
                account_key: None,
                fallback_long_cycle: None,
                window_reliable_resets: HashMap::new(),
                rows: Vec::new(),
            });
        node.rows.push(row);
    }
    let mut plans_per_dev_prov: HashMap<(String, String), usize> = HashMap::new();
    for node in nodes.values() {
        *plans_per_dev_prov
            .entry((node.device_id.clone(), node.provider_id.to_ascii_lowercase()))
            .or_default() += 1;
    }
    Ok(nodes
        .into_values()
        .map(|mut node| {
            node.account_key = common_account_key(node.rows.iter().map(|r| r.account_key.as_ref()));
            node.window_reliable_resets = win_reliable
                .remove(&(node.device_id.clone(), node.plan_id.clone()))
                .unwrap_or_default();
            let key = (node.device_id.clone(), node.provider_id.to_ascii_lowercase());
            if node.account_key.is_none() && plans_per_dev_prov.get(&key).copied() == Some(1) {
                node.fallback_long_cycle = payg_hints.get(&key).copied();
            }
            node
        })
        .collect())
}

/// The account all readings agree on. Readings of two accounts under one plan prove neither.
fn common_account_key<'a>(mut keys: impl Iterator<Item = Option<&'a String>>) -> Option<String> {
    let first = keys.next()??;
    keys.all(|k| k == Some(first)).then(|| first.clone())
}

/// Account of the provider's latest reading on this device.
fn latest_account_key(
    observed: &[ObservedRateLimitWindow],
    provider_id: &str,
) -> Option<String> {
    observed
        .iter()
        .filter(|o| {
            o.provider_id.eq_ignore_ascii_case(provider_id)
                && o.window_name != "tier_hint"
                && o.source.as_deref() != Some("local_log_hint")
        })
        .max_by_key(|o| o.observed_at_ms)
        .and_then(|o| o.account_key.clone())
}

/// Plans of this device. `statuses` must hold its own readings, not merged ones.
fn local_nodes(conn: &Connection, statuses: &[SubscriptionPlanStatus]) -> CoreResult<Vec<QuotaNode>> {
    let device = query_local_device(conn)?;
    let device_display_name = load_preferences(conn)?.device_display_name;
    let observed = load_observed_rate_limits(conn)?;
    let change_times = load_observed_rate_limit_change_times(conn)?;
    let local_hints = local_cycle_state_hints(conn)?;
    let mut configured_per_prov: HashMap<String, usize> = HashMap::new();
    for s in statuses.iter().filter(|s| s.plan.is_user_configured) {
        *configured_per_prov
            .entry(s.plan.provider_id.to_ascii_lowercase())
            .or_default() += 1;
    }
    Ok(statuses
        .iter()
        .filter(|s| s.plan.is_user_configured)
        .map(|status| {
            let plan = &status.plan;
            let account_key = if status.windows.is_empty() {
                // The account is still known once all of its windows have run out.
                latest_account_key(&observed, &plan.provider_id)
            } else {
                common_account_key(status.windows.iter().map(|w| w.account_key.as_ref()))
            };
            let prov_lower = plan.provider_id.to_ascii_lowercase();
            let fallback_long_cycle = if account_key.is_none()
                && configured_per_prov.get(&prov_lower).copied() == Some(1)
            {
                local_hints.get(&prov_lower).copied()
            } else {
                None
            };
            let rows = status
                .windows
                .iter()
                .map(|w| {
                    let changed_at_ms = w
                        .observed_window_name
                        .as_deref()
                        .and_then(|window_name| {
                            change_times
                                .get(&(
                                    plan.provider_id.to_ascii_lowercase(),
                                    window_name.to_ascii_lowercase(),
                                ))
                                .copied()
                        });
                    RemoteSubscriptionSnapshot {
                        device_id: device.device_id.clone(),
                        device_display_name: device_display_name.clone(),
                        plan_id: plan.plan_id.clone(),
                        window_id: w.window_id.clone(),
                        provider_id: plan.provider_id.clone(),
                        plan_name: plan.plan_name.clone(),
                        window_label: w.label.clone(),
                        used_percent: w.used_percent,
                        resets_at_ms: w.resets_at_ms,
                        source: w.source.clone(),
                        monthly_fee_micro_usd: plan.monthly_fee_micro_usd,
                        updated_at_ms: w.observed_at_ms.unwrap_or(0),
                        account_key: w.account_key.clone(),
                        observed_at_ms: w.observed_at_ms,
                        changed_at_ms,
                    }
                })
                .collect();
            QuotaNode {
                device_id: device.device_id.clone(),
                device_display_name: device_display_name.clone(),
                provider_id: plan.provider_id.clone(),
                plan_id: plan.plan_id.clone(),
                plan_name: plan.plan_name.clone(),
                monthly_fee_micro_usd: plan.monthly_fee_micro_usd,
                account_key,
                fallback_long_cycle,
                window_reliable_resets: HashMap::new(),
                rows,
            }
        })
        .collect())
}

fn own_plan_statuses(conn: &Connection, now_ms: i64) -> CoreResult<Vec<SubscriptionPlanStatus>> {
    let observed = load_observed_rate_limits(conn)?;
    Ok(load_subscription_plans(conn)?
        .iter()
        .map(|p| evaluate_subscription_plan(p, &[], &observed, now_ms))
        .collect())
}

/// `(provider, window name)` of windows marked by [`mark_vanished_codex_windows`].
pub(crate) fn load_vanished_windows(conn: &Connection) -> CoreResult<HashSet<(String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT provider_id, window_name FROM observed_rate_limits WHERE vanished_at_ms IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Clocks of two devices may differ by this much when a reading is compared with the end of a cycle.
const CLOCK_TOLERANCE_MS: i64 = 5 * 60_000;

/// Mark a short Codex window (5h) that ran out here as gone when another device proves the account has none
/// any more; otherwise it would keep being shown as reset (see `append_reset_codex_windows`). The reading
/// itself stays: it may be all that names this device's account, and a log read again must not revive it.
///
/// Using the account after the end must have started a new short window. If that would still be running
/// and yet no device reports it, there is none. A reading from before the end proves nothing: devices stop
/// sending a window once it ran out. Must run when readings of other devices arrive: the proof only holds
/// until the new window would have ended as well.
pub(crate) fn mark_vanished_codex_windows(conn: &Connection, now_ms: i64) -> CoreResult<()> {
    let mut statuses = own_plan_statuses(conn, now_ms)?;
    statuses.retain(|s| s.plan.enabled && s.plan.provider_id.eq_ignore_ascii_case(provider_ids::CODEX));
    if statuses.is_empty() {
        return Ok(());
    }
    apply_shared_account_readings(conn, &mut statuses, now_ms)?;
    for obs in load_observed_rate_limits(conn)? {
        let (Some(minutes), Some(ended_at_ms), Some(_)) =
            (obs.window_minutes, obs.resets_at_ms.filter(|&ts| ts > 0), &obs.account_key)
        else {
            continue;
        };
        if !obs.provider_id.eq_ignore_ascii_case(provider_ids::CODEX)
            || !(1..=24 * 60).contains(&minutes)
            || !(ended_at_ms..ended_at_ms.saturating_add(minutes * 60_000)).contains(&now_ms)
        {
            continue;
        }
        let gone_at_ms = statuses
            .iter()
            .filter(|s| !s.windows.iter().any(|w| w.duration_hours * 60 == minutes))
            .flat_map(|s| &s.windows)
            .filter(|w| w.duration_hours > 24 && w.account_key == obs.account_key)
            .filter_map(|w| w.observed_at_ms)
            .filter(|&at| at > ended_at_ms + CLOCK_TOLERANCE_MS)
            .max();
        if let Some(gone_at_ms) = gone_at_ms {
            conn.execute(
                "UPDATE observed_rate_limits SET vanished_at_ms = MAX(COALESCE(vanished_at_ms, 0), ?3) WHERE provider_id = ?1 AND window_name = ?2",
                params![obs.provider_id, obs.window_name, gone_at_ms],
            )?;
        }
    }
    Ok(())
}

fn load_links(conn: &Connection) -> CoreResult<HashSet<LinkKey>> {
    let mut stmt = conn.prepare_cached(
        "SELECT provider_id, device_a, plan_a, device_b, plan_b FROM inferred_account_links",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get(0)?, (r.get(1)?, r.get(2)?), (r.get(3)?, r.get(4)?)))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Remember which plans were seen in the same cycle. Right after a reset only one device has reported
/// the new cycle; without the memory the account would fall apart until the other follows.
///
/// Must run whenever readings change, here or on another device: a contradiction may only be visible
/// until the older of the two cycles ends.
pub(crate) fn refresh_inferred_account_links(conn: &Connection, now_ms: i64) -> CoreResult<()> {
    let mut nodes = remote_nodes(conn)?;
    // Paused plans count too: their account can change while they are paused.
    nodes.extend(local_nodes(conn, &own_plan_statuses(conn, now_ms)?)?);
    let known = load_links(conn)?;
    let mut links = HashSet::new();
    for (i, a) in nodes.iter().enumerate() {
        for b in nodes[i + 1..].iter().filter(|b| needs_evidence(a, b)) {
            let key = link_key(a, b);
            match compare_cycles(a, b, now_ms) {
                CycleEvidence::Same => links.insert(key),
                CycleEvidence::None if known.contains(&key) => links.insert(key),
                _ => false,
            };
        }
    }
    // Also drops links of plans that are gone; they would have to prove themselves again.
    for (provider, a, b) in known.difference(&links) {
        conn.execute(
            "DELETE FROM inferred_account_links WHERE provider_id = ?1 AND device_a = ?2 AND plan_a = ?3 AND device_b = ?4 AND plan_b = ?5",
            params![provider, a.0, a.1, b.0, b.1],
        )?;
    }
    for (provider, a, b) in links.difference(&known) {
        conn.execute(
            "INSERT INTO inferred_account_links (provider_id, device_a, plan_a, device_b, plan_b, linked_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![provider, a.0, a.1, b.0, b.1, now_ms],
        )?;
    }
    Ok(())
}

/// Accounts used by other devices, including what this device knows about them.
pub(crate) fn load_synced_account_groups(
    conn: &Connection,
    now_ms: i64,
) -> CoreResult<Vec<AccountQuotaGroup>> {
    let local_id = query_local_device(conn)?.device_id;
    let mut groups = load_all_account_groups(conn, now_ms)?;
    groups.retain(|g| g.members.iter().any(|(dev, _)| *dev != local_id));
    Ok(groups)
}

/// Quotas of this device and all others, one group per account.
pub(crate) fn load_all_account_groups(
    conn: &Connection,
    now_ms: i64,
) -> CoreResult<Vec<AccountQuotaGroup>> {
    let mut nodes = remote_nodes(conn)?;
    if !nodes.is_empty() {
        let mut own = own_plan_statuses(conn, now_ms)?;
        own.retain(|s| s.plan.enabled);
        nodes.extend(local_nodes(conn, &own)?);
    }
    Ok(group_nodes(nodes, &load_links(conn)?, now_ms))
}

/// Merged rows, busiest window first.
pub(crate) fn merged_rows(groups: Vec<AccountQuotaGroup>) -> Vec<MergedSubscriptionSnapshot> {
    let mut rows: Vec<_> = groups.into_iter().flat_map(|g| g.rows).collect();
    rows.sort_by(|a, b| {
        let (a, b) = (&a.snapshot, &b.snapshot);
        b.used_percent
            .partial_cmp(&a.used_percent)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.provider_id.cmp(&b.provider_id))
            .then_with(|| a.window_id.cmp(&b.window_id))
    });
    rows
}

/// Group index per `(device_id, plan_id)`; used to charge an account's fee once.
pub(crate) fn account_group_index(
    conn: &Connection,
    now_ms: i64,
) -> CoreResult<HashMap<(String, String), usize>> {
    Ok(load_all_account_groups(conn, now_ms)?
        .into_iter()
        .enumerate()
        .flat_map(|(idx, g)| g.members.into_iter().map(move |m| (m, idx)))
        .collect())
}

/// Length of a window, read off its id ("5h", "gemini-weekly", "30d").
pub(crate) fn window_hours(window_id: &str) -> i64 {
    let id = window_id.to_ascii_lowercase();
    let spelled_out = id.split(|c: char| !c.is_ascii_alphanumeric()).find_map(|token| {
        let (number, unit) = if let Some(n) = token.strip_suffix('h') {
            (n, 1)
        } else {
            (token.strip_suffix('d')?, 24)
        };
        number.parse::<i64>().ok().filter(|n| (1..=10_000).contains(n)).map(|n| n * unit)
    });
    spelled_out.unwrap_or(if id.contains("month") {
        720
    } else if id.contains("week") {
        168
    } else if id.contains("daily") {
        24
    } else {
        5
    })
}

/// Let this device's plans show a fresher reading another device took of the same account.
/// `statuses` must come straight from `evaluate_subscription_plan`.
pub(crate) fn apply_shared_account_readings(
    conn: &Connection,
    statuses: &mut [SubscriptionPlanStatus],
    now_ms: i64,
) -> CoreResult<()> {
    let mut nodes = remote_nodes(conn)?;
    if nodes.is_empty() || statuses.is_empty() {
        return Ok(());
    }
    let local_id = query_local_device(conn)?.device_id;
    nodes.extend(local_nodes(conn, statuses)?.into_iter().filter(|n| {
        statuses.iter().any(|s| s.plan.enabled && s.plan.plan_id == n.plan_id)
    }));
    for group in group_nodes(nodes, &load_links(conn)?, now_ms) {
        let (others, other_ids): (Vec<String>, Vec<String>) = group
            .devices
            .iter()
            .filter(|d| d.device_id != local_id)
            .map(|d| (d.device_display_name.clone(), d.device_id.clone()))
            .unzip();
        if others.is_empty() {
            continue;
        }
        for status in statuses.iter_mut().filter(|s| {
            group
                .members
                .iter()
                .any(|(dev, plan)| *dev == local_id && *plan == s.plan.plan_id)
        }) {
            status.shared_devices = others.clone();
            status.shared_device_ids = other_ids.clone();
            let local_count = status.windows.len();
            for row in group.rows.iter().filter(|r| r.reported_by_device_id != local_id) {
                apply_reading(&mut status.windows, &row.snapshot, now_ms);
            }
            // Windows only the other device still has a reading for were appended at the end.
            if status.windows.len() > local_count {
                crate::subscription::sort_windows_for_display(&mut status.windows);
            }
        }
    }
    Ok(())
}

fn apply_reading(
    windows: &mut Vec<SubscriptionWindowStatus>,
    reading: &RemoteSubscriptionSnapshot,
    now_ms: i64,
) {
    if !reading.used_percent.is_finite() || is_expired(reading, now_ms) {
        return;
    }
    let idx = match windows
        .iter()
        .position(|w| w.window_id.eq_ignore_ascii_case(&reading.window_id))
    {
        Some(idx) => idx,
        None => {
            let duration_hours = window_hours(&reading.window_id);
            windows.push(SubscriptionWindowStatus {
                window_id: reading.window_id.clone(),
                label: reading.window_label.clone(),
                duration_hours,
                rolling: duration_hours <= 168,
                unit: QuotaUnit::Tokens,
                used_value: 0,
                limit_value: 100,
                used_percent: 0.0,
                warning_percent: 80,
                critical_percent: 95,
                burn_rate_per_hour: 0.0,
                projected_exhaustion_hours: None,
                resets_at_ms: None,
                resets_in_seconds: 0,
                source: String::new(),
                alert_level: String::new(),
                observed_at_ms: None,
                account_key: None,
                observed_window_name: None,
            });
            windows.len() - 1
        }
    };
    let window = &mut windows[idx];
    let limit = window.limit_value.max(1) as f64;
    window.used_percent = reading.used_percent.max(0.0);
    window.used_value = (window.used_percent / 100.0 * limit).round() as i64;
    window.resets_at_ms = reading.resets_at_ms;
    window.resets_in_seconds = reading
        .resets_at_ms
        .map_or(0, |ts| ((ts - now_ms) / 1000).max(0));
    window.projected_exhaustion_hours = if window.used_percent >= 100.0 {
        Some(0.0)
    } else if window.burn_rate_per_hour > 0.0 {
        Some((limit - window.used_percent / 100.0 * limit) / window.burn_rate_per_hour)
    } else {
        None
    };
    window.alert_level =
        quota_alert_level(window.used_percent, window.warning_percent, window.critical_percent)
            .to_string();
    window.source = reading.source.clone();
    window.observed_at_ms = reading.observed_at_ms;
    window.account_key = reading.account_key.clone();
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PaygAccountIdentity {
    /// Matched by explicit one-way account fingerprint `(provider_id_lower, account_key)`.
    Key(String, String),
    /// Matched through the provider's proven subscription account group (e.g. Codex weekly cycle).
    QuotaGroup(usize),
    /// Unproven or manual budget tracker; stays on its own device `(device_id, account_id)`.
    Unproven(String, String),
}

fn has_official_payg_balance(currency: Option<&str>, total_balance_micro: Option<i64>) -> bool {
    currency.is_some_and(|c| {
        let trimmed = c.trim();
        !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("QUOTA")
            && (trimmed.eq_ignore_ascii_case("CREDITS_UNLIMITED") || total_balance_micro.is_some())
    })
}

fn payg_row_id(device_id: &str, account_id: &str) -> String {
    format!("{device_id}::{account_id}")
}

#[derive(Default)]
struct SubDeviceTiming {
    max_obs: Option<i64>,
    cycle_start: Option<i64>,
    active_resets: Vec<i64>,
    /// Whether this device's own readings name their account.
    is_keyed: bool,
}

type SubDeviceTimingMap = HashMap<(String, String), SubDeviceTiming>;

fn subscription_groups_for_payg(
    conn: &Connection,
    now_ms: i64,
) -> CoreResult<(Vec<AccountQuotaGroup>, SubDeviceTimingMap)> {
    let mut nodes = remote_nodes(conn)?;
    if !nodes.is_empty() {
        // Paused local subscription bars still carry this device's account identity/cycle.
        nodes.extend(local_nodes(conn, &own_plan_statuses(conn, now_ms)?)?);
    }
    let mut timing: SubDeviceTimingMap = HashMap::new();
    for node in &nodes {
        let key = (node.device_id.clone(), node.provider_id.to_ascii_lowercase());
        let node_max_obs = node.rows.iter().filter_map(|r| r.observed_at_ms).max();
        let mut node_cycle_start: Option<i64> = None;
        let entry = timing.entry(key).or_default();
        for r in &node.rows {
            if !r.used_percent.is_finite() || r.used_percent <= 0.0 {
                continue;
            }
            let win_lower = r.window_id.to_ascii_lowercase();
            let effective_reset = r
                .resets_at_ms
                .or_else(|| {
                    if !crate::subscription::is_pool_qualified_window_name(&r.window_id) {
                        node.fallback_long_cycle
                            .map(|(fb, _)| fb)
                            .or_else(|| {
                                node.window_reliable_resets.get(&win_lower).map(|(fb, _)| *fb)
                            })
                    } else {
                        node.window_reliable_resets.get(&win_lower).map(|(fb, _)| *fb)
                    }
                })
                .filter(|&ts| ts > now_ms && is_long_window(&r.window_id));
            if let Some(reset) = effective_reset {
                if !entry
                    .active_resets
                    .iter()
                    .any(|&existing| (existing - reset).abs() <= RESET_TOLERANCE_MS)
                {
                    entry.active_resets.push(reset);
                }
                let start = reset.saturating_sub(window_hours(&r.window_id) * HOUR_MS);
                node_cycle_start = node_cycle_start.max(Some(start));
            }
        }
        entry.is_keyed |= node.account_key.is_some();
        entry.max_obs = entry.max_obs.max(node_max_obs);
        entry.cycle_start = entry.cycle_start.max(node_cycle_start);
    }
    Ok((group_nodes(nodes, &load_links(conn)?, now_ms), timing))
}

fn local_payg_snapshots(
    conn: &Connection,
    own: &[OwnPaygAccountRow],
) -> CoreResult<Vec<RemotePaygSnapshot>> {
    let device = query_local_device(conn)?;
    let device_display_name = load_preferences(conn)?.device_display_name;
    Ok(own
        .iter()
        .filter(|(status, _, _)| status.account.enabled)
        .map(|(status, account_key, cycle_reset_ms)| RemotePaygSnapshot {
            device_id: device.device_id.clone(),
            device_display_name: device_display_name.clone(),
            account_id: status.account.account_id.clone(),
            provider_id: status.account.provider_id.clone(),
            account_name: status.account.account_name.clone(),
            enabled: status.account.enabled,
            currency: status.official_balance.as_ref().map(|b| b.currency.clone()),
            total_balance_micro: status
                .official_balance
                .as_ref()
                .and_then(|b| b.total_balance_micro),
            granted_balance_micro: status
                .official_balance
                .as_ref()
                .and_then(|b| b.granted_balance_micro),
            topped_up_balance_micro: status
                .official_balance
                .as_ref()
                .and_then(|b| b.topped_up_balance_micro),
            remaining_manual_balance_micro_usd: status.remaining_manual_balance_micro_usd,
            monthly_budget_micro_usd: status.account.monthly_budget_micro_usd,
            today_cost_micro_usd: status.today_cost_micro_usd,
            month_cost_micro_usd: status.month_cost_micro_usd,
            fetched_at_ms: status.official_balance.as_ref().map(|b| b.fetched_at_ms),
            updated_at_ms: status.account.updated_at_ms,
            account_key: account_key.clone(),
            device_scoped_spend: true,
            cycle_reset_ms: *cycle_reset_ms,
            invalidated_cycle_reset_ms: None,
        })
        .collect())
}

fn freshest_payg_reporter(nodes: &[RemotePaygSnapshot]) -> Option<&RemotePaygSnapshot> {
    let official: Vec<&RemotePaygSnapshot> = nodes
        .iter()
        .filter(|n| has_official_payg_balance(n.currency.as_deref(), n.total_balance_micro))
        .collect();
    if !official.is_empty() {
        return official.into_iter().max_by(|a, b| {
            a.fetched_at_ms
                .cmp(&b.fetched_at_ms)
                // Within the same instant (or without timestamps), credits and balances shrink as they are spent.
                .then_with(|| match (a.total_balance_micro, b.total_balance_micro) {
                    (Some(x), Some(y)) if a.currency == b.currency => y.cmp(&x),
                    _ => Ordering::Equal,
                })
                .then_with(|| a.updated_at_ms.cmp(&b.updated_at_ms))
        });
    }
    nodes.iter().max_by_key(|n| n.updated_at_ms)
}

fn rollup_today_and_month_cost_for_device(
    conn: &Connection,
    device_id: &str,
    provider_id: &str,
    today_bucket_start: i64,
    month_bucket_start: i64,
    end_ms: i64,
) -> CoreResult<(i64, i64)> {
    let min_bucket = today_bucket_start.min(month_bucket_start);
    let mut stmt = conn.prepare_cached(
        r#"
        SELECT
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?4 THEN estimated_cost_micro_usd ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN bucket_start_ms >= ?5 THEN estimated_cost_micro_usd ELSE 0 END), 0)
        FROM usage_hourly_rollups
        WHERE device_id = ?1 AND LOWER(provider_id) = LOWER(?2)
          AND bucket_start_ms >= ?3 AND bucket_start_ms <= ?6
        "#,
    )?;
    Ok(stmt.query_row(
        params![
            device_id,
            provider_id,
            min_bucket,
            today_bucket_start,
            month_bucket_start,
            end_ms
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

fn device_has_any_rollups(conn: &Connection, device_id: &str) -> CoreResult<bool> {
    let mut stmt = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM usage_hourly_rollups WHERE device_id = ?1 LIMIT 1)",
    )?;
    Ok(stmt.query_row(params![device_id], |r| r.get(0))?)
}

fn foreign_device_has_provider_rollups(
    conn: &Connection,
    provider_id: &str,
    member_devices: &[QuotaDevice],
) -> CoreResult<bool> {
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT device_id FROM usage_hourly_rollups WHERE LOWER(provider_id) = LOWER(?1)",
    )?;
    let rows = stmt.query_map(params![provider_id], |r| r.get::<_, String>(0))?;
    for row in rows {
        let dev_id = row?;
        if !member_devices.iter().any(|d| d.device_id == dev_id) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn group_payg_snapshots(
    conn: &Connection,
    mut rows: Vec<RemotePaygSnapshot>,
    now_ms: i64,
    tz_offset_minutes: i32,
    compute_spend: bool,
) -> CoreResult<Vec<MergedPaygSnapshot>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    rows.sort_by(|a, b| (&a.device_id, &a.account_id).cmp(&(&b.device_id, &b.account_id)));

    let local_id = query_local_device(conn)?.device_id;
    let (sub_groups, sub_timing) = subscription_groups_for_payg(conn, now_ms)?;
    // Map `(device_id, provider_id_lower)` to its unique subscription account group, if unambiguous.
    let mut sub_group_by_device_provider: HashMap<(String, String), Option<usize>> = HashMap::new();
    for (idx, group) in sub_groups.iter().enumerate() {
        for dev in &group.devices {
            let key = (dev.device_id.clone(), group.provider_id.clone());
            sub_group_by_device_provider
                .entry(key)
                .and_modify(|slot| {
                    if *slot != Some(idx) {
                        *slot = None;
                    }
                })
                .or_insert(Some(idx));
        }
    }

    // Never merge when one device holds more than one official-balance row for the same provider.
    let mut official_rows_per_device_provider: HashMap<(String, String), usize> = HashMap::new();
    for row in &rows {
        if row.enabled && has_official_payg_balance(row.currency.as_deref(), row.total_balance_micro)
        {
            *official_rows_per_device_provider
                .entry((row.device_id.clone(), row.provider_id.to_ascii_lowercase()))
                .or_default() += 1;
        }
    }

    let mut grouped: BTreeMap<PaygAccountIdentity, Vec<RemotePaygSnapshot>> = BTreeMap::new();
    for row in rows {
        let provider_lower = row.provider_id.to_ascii_lowercase();
        let has_official =
            has_official_payg_balance(row.currency.as_deref(), row.total_balance_micro);
        let official_count = official_rows_per_device_provider
            .get(&(row.device_id.clone(), provider_lower.clone()))
            .copied()
            .unwrap_or(0);
        let trimmed_key = row
            .account_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        // Disabled rows stay separate so paused remote accounts never win active readings/metadata or widgets.
        let identity = if !row.enabled || official_count > 1 {
            PaygAccountIdentity::Unproven(row.device_id.clone(), row.account_id.clone())
        } else if let Some(key) = trimmed_key {
            PaygAccountIdentity::Key(provider_lower, key)
        } else if has_official {
            let dev_prov = (row.device_id.clone(), provider_lower.clone());
            match sub_group_by_device_provider
                .get(&dev_prov)
                .copied()
                .flatten()
            {
                Some(idx) => {
                    let dev_timing = sub_timing.get(&dev_prov);
                    let group_key = sub_groups[idx].account_key.as_ref();
                    if let Some(key) = group_key.filter(|_| dev_timing.is_some_and(|t| t.is_keyed)) {
                        PaygAccountIdentity::Key(provider_lower, key.clone())
                    } else {
                        let max_obs = dev_timing.and_then(|t| t.max_obs);
                        let cycle_start = dev_timing.and_then(|t| t.cycle_start);
                        let active_resets = dev_timing
                            .map(|t| t.active_resets.as_slice())
                            .unwrap_or(&[]);
                        let mut group_active_resets: Vec<i64> = Vec::new();
                        let mut group_cycle_start: Option<i64> = None;
                        let mut group_max_obs: Option<i64> = None;
                        for gdev in &sub_groups[idx].devices {
                            if let Some(gt) =
                                sub_timing.get(&(gdev.device_id.clone(), provider_lower.clone()))
                            {
                                group_max_obs = group_max_obs.max(gt.max_obs);
                                group_cycle_start = group_cycle_start.max(gt.cycle_start);
                                for &sr in &gt.active_resets {
                                    if !group_active_resets
                                        .iter()
                                        .any(|&e| (e - sr).abs() <= RESET_TOLERANCE_MS)
                                    {
                                        group_active_resets.push(sr);
                                    }
                                }
                            }
                        }
                        let coherent_with_obs = max_obs.is_none_or(|obs_ms| {
                            row.fetched_at_ms
                                .is_some_and(|f| f.saturating_add(RESET_TOLERANCE_MS) >= obs_ms)
                        });
                        let coherent_with_cycle = cycle_start.is_none_or(|start_ms| {
                            row.fetched_at_ms.is_none_or(|f| {
                                f.saturating_add(2 * HOUR_MS + RESET_TOLERANCE_MS) >= start_ms
                            })
                        });
                        let proven_coherent = if let Some(bal_reset) = row.cycle_reset_ms {
                            let group_ref_ms = group_max_obs
                                .into_iter()
                                .chain(row.fetched_at_ms)
                                .max()
                                .unwrap_or(now_ms);
                            let conflicts_group_member = group_active_resets.iter().any(|&sr| {
                                (sr - bal_reset).abs() > RESET_TOLERANCE_MS
                                    && (bal_reset > group_ref_ms.saturating_add(RESET_TOLERANCE_MS)
                                        || group_cycle_start.is_some_and(|start_ms| {
                                            bal_reset
                                                > start_ms.saturating_add(
                                                    2 * HOUR_MS + RESET_TOLERANCE_MS,
                                                )
                                        }))
                            });
                            if conflicts_group_member {
                                false
                            } else if active_resets
                                .iter()
                                .any(|&sr| (sr - bal_reset).abs() <= RESET_TOLERANCE_MS)
                            {
                                // Positive cycle match: valid across window-only updates >5s later.
                                true
                            } else {
                                let ref_ms = max_obs
                                    .into_iter()
                                    .chain(row.fetched_at_ms)
                                    .max()
                                    .unwrap_or(now_ms);
                                let conflicts_running = active_resets.iter().any(|&sr| {
                                    bal_reset > ref_ms.saturating_add(RESET_TOLERANCE_MS)
                                        && (sr - bal_reset).abs() > RESET_TOLERANCE_MS
                                });
                                let conflicts_cycle_span = cycle_start.is_some_and(|start_ms| {
                                    bal_reset
                                        > start_ms.saturating_add(2 * HOUR_MS + RESET_TOLERANCE_MS)
                                });
                                // Require positive proof before bypassing legacy coherence checks.
                                !conflicts_running
                                    && !conflicts_cycle_span
                                    && coherent_with_obs
                                    && coherent_with_cycle
                            }
                        } else {
                            coherent_with_obs && coherent_with_cycle
                        };
                        if proven_coherent {
                            group_key.map_or(PaygAccountIdentity::QuotaGroup(idx), |key| {
                                PaygAccountIdentity::Key(provider_lower, key.clone())
                            })
                        } else {
                            PaygAccountIdentity::Unproven(
                                row.device_id.clone(),
                                row.account_id.clone(),
                            )
                        }
                    }
                }
                None => {
                    PaygAccountIdentity::Unproven(row.device_id.clone(), row.account_id.clone())
                }
            }
        } else {
            PaygAccountIdentity::Unproven(row.device_id.clone(), row.account_id.clone())
        };

        grouped.entry(identity).or_default().push(row);
    }

    let (today_start_ms, month_start_ms) =
        crate::analytics::local_day_bounds_ms(now_ms, tz_offset_minutes);
    let today_bucket_start = today_start_ms.div_euclid(HOUR_MS) * HOUR_MS;
    let month_bucket_start = month_start_ms.div_euclid(HOUR_MS) * HOUR_MS;

    let mut out = Vec::with_capacity(grouped.len());
    for (identity, nodes) in grouped {
        let Some(reporter) = freshest_payg_reporter(&nodes) else {
            continue;
        };
        let anchor = &nodes[0];

        let mut devices: Vec<QuotaDevice> = Vec::new();
        for node in &nodes {
            if !devices.iter().any(|d| d.device_id == node.device_id) {
                devices.push(QuotaDevice {
                    device_id: node.device_id.clone(),
                    device_display_name: node.device_display_name.clone(),
                });
            }
        }
        devices.sort_by(|a, b| {
            (&a.device_display_name, &a.device_id).cmp(&(&b.device_display_name, &b.device_id))
        });
        let device_names = devices
            .iter()
            .map(|d| d.device_display_name.as_str())
            .collect::<Vec<_>>()
            .join(" + ");

        let member_ids: Vec<String> = nodes
            .iter()
            .map(|n| payg_row_id(&n.device_id, &n.account_id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let custom_name = nodes
            .iter()
            .filter(|n| {
                let trimmed = n.account_name.trim();
                !trimmed.is_empty()
                    && trimmed
                        != default_payg_account_name(
                            &n.provider_id,
                            n.currency.as_deref().unwrap_or(""),
                        )
            })
            .max_by_key(|n| n.updated_at_ms)
            .map(|n| n.account_name.clone());
        let account_name = custom_name.unwrap_or_else(|| reporter.account_name.clone());

        let updated_at_ms = nodes
            .iter()
            .map(|n| n.updated_at_ms)
            .max()
            .unwrap_or(reporter.updated_at_ms);

        let (today_cost_micro_usd, month_cost_micro_usd) = if !compute_spend {
            (reporter.today_cost_micro_usd, reporter.month_cost_micro_usd)
        } else {
            let mut member_rollup_flags = Vec::with_capacity(devices.len());
            for dev in &devices {
                let has_rollups =
                    dev.device_id == local_id || device_has_any_rollups(conn, &dev.device_id)?;
                member_rollup_flags.push((dev, has_rollups));
            }
            let any_member_has_rollups = member_rollup_flags.iter().any(|(_, hr)| *hr);
            let any_member_has_scoped_spend = nodes.iter().any(|n| n.device_scoped_spend);

            if any_member_has_rollups || any_member_has_scoped_spend {
                // Never sum unscoped legacy provider-wide snapshots (`!device_scoped_spend`) with
                // member rollups or scoped snapshots, or synced totals would be double-counted.
                let mut sum_today = 0i64;
                let mut sum_month = 0i64;
                for (dev, has_rollups) in member_rollup_flags {
                    if has_rollups {
                        let (dev_today, dev_month) = rollup_today_and_month_cost_for_device(
                            conn,
                            &dev.device_id,
                            &anchor.provider_id,
                            today_bucket_start,
                            month_bucket_start,
                            now_ms,
                        )?;
                        sum_today = sum_today.saturating_add(dev_today);
                        sum_month = sum_month.saturating_add(dev_month);
                    } else if let Some(dev_node) = nodes
                        .iter()
                        .filter(|n| n.device_id == dev.device_id && n.device_scoped_spend)
                        .max_by_key(|n| n.updated_at_ms)
                    {
                        if nodes.len() == 1 || dev_node.updated_at_ms >= today_start_ms {
                            sum_today = sum_today.saturating_add(dev_node.today_cost_micro_usd);
                        }
                        if nodes.len() == 1 || dev_node.updated_at_ms >= month_start_ms {
                            sum_month = sum_month.saturating_add(dev_node.month_cost_micro_usd);
                        }
                    }
                }
                (sum_today, sum_month)
            } else if !foreign_device_has_provider_rollups(conn, &anchor.provider_id, &devices)? {
                // Pure legacy group with zero rollups anywhere: count one freshest snapshot once.
                if let Some(latest) = nodes.iter().max_by_key(|n| n.updated_at_ms) {
                    let t_cost = if nodes.len() == 1 || latest.updated_at_ms >= today_start_ms {
                        latest.today_cost_micro_usd
                    } else {
                        0
                    };
                    let m_cost = if nodes.len() == 1 || latest.updated_at_ms >= month_start_ms {
                        latest.month_cost_micro_usd
                    } else {
                        0
                    };
                    (t_cost, m_cost)
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            }
        };

        let remaining_manual_balance_micro_usd = nodes
            .iter()
            .filter(|n| n.remaining_manual_balance_micro_usd.is_some())
            .max_by_key(|n| n.updated_at_ms)
            .and_then(|n| n.remaining_manual_balance_micro_usd);
        let monthly_budget_micro_usd = nodes
            .iter()
            .filter(|n| n.monthly_budget_micro_usd.is_some())
            .max_by_key(|n| n.updated_at_ms)
            .and_then(|n| n.monthly_budget_micro_usd);
        let account_key = nodes.iter().find_map(|n| n.account_key.clone());
        let inferred_quota_cycle = match identity {
            PaygAccountIdentity::QuotaGroup(idx) if account_key.is_none() => {
                let prov_lower = anchor.provider_id.to_ascii_lowercase();
                let mut group_resets: Vec<i64> = Vec::new();
                for gdev in &sub_groups[idx].devices {
                    if let Some(gt) = sub_timing.get(&(gdev.device_id.clone(), prov_lower.clone()))
                    {
                        for &sr in &gt.active_resets {
                            if !group_resets
                                .iter()
                                .any(|&e| (e - sr).abs() <= RESET_TOLERANCE_MS)
                            {
                                group_resets.push(sr);
                            }
                        }
                    }
                }
                (group_resets.len() == 1).then(|| group_resets[0])
            }
            _ => None,
        };

        let merged_cycle_reset_ms = reporter
            .cycle_reset_ms
            .or_else(|| nodes.iter().find_map(|n| n.cycle_reset_ms))
            .or(inferred_quota_cycle);
        let merged_invalidated_cycle_reset_ms = nodes
            .first()
            .and_then(|first| first.invalidated_cycle_reset_ms)
            .filter(|&inv| {
                nodes.iter().all(|n| {
                    n.invalidated_cycle_reset_ms
                        .is_some_and(|other| (other - inv).abs() <= RESET_TOLERANCE_MS)
                })
            });

        out.push(MergedPaygSnapshot {
            reported_by_device_id: reporter.device_id.clone(),
            snapshot: RemotePaygSnapshot {
                device_id: anchor.device_id.clone(),
                device_display_name: device_names,
                account_id: anchor.account_id.clone(),
                provider_id: anchor.provider_id.clone(),
                account_name,
                enabled: nodes.iter().any(|n| n.enabled),
                currency: reporter.currency.clone(),
                total_balance_micro: reporter.total_balance_micro,
                granted_balance_micro: reporter.granted_balance_micro,
                topped_up_balance_micro: reporter.topped_up_balance_micro,
                remaining_manual_balance_micro_usd,
                monthly_budget_micro_usd,
                today_cost_micro_usd,
                month_cost_micro_usd,
                fetched_at_ms: reporter.fetched_at_ms,
                updated_at_ms,
                account_key,
                device_scoped_spend: true,
                cycle_reset_ms: merged_cycle_reset_ms,
                invalidated_cycle_reset_ms: merged_invalidated_cycle_reset_ms,
            },
            devices,
            member_ids,
        });
    }

    out.sort_by(|a, b| {
        let (a, b) = (&a.snapshot, &b.snapshot);
        (&a.device_display_name, &a.provider_id, &a.account_name, &a.account_id).cmp(&(
            &b.device_display_name,
            &b.provider_id,
            &b.account_name,
            &b.account_id,
        ))
    });
    Ok(out)
}

/// Synced API balances and credits accounts used by other devices, one row per account.
/// If this device uses such an account as well, its own reading takes part.
pub(crate) fn load_merged_synced_payg(
    conn: &Connection,
    now_ms: i64,
    tz_offset_minutes: i32,
) -> CoreResult<Vec<MergedPaygSnapshot>> {
    let mut rows = load_remote_payg_snapshots(conn)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let local_id = query_local_device(conn)?.device_id;
    let own = query_own_payg_accounts_conn(conn, now_ms, tz_offset_minutes, false, false)?;
    rows.extend(local_payg_snapshots(conn, &own)?);

    let mut groups = group_payg_snapshots(conn, rows, now_ms, tz_offset_minutes, true)?;
    groups.retain(|g| g.devices.iter().any(|d| d.device_id != local_id));
    Ok(groups)
}

/// Let this device's PAYG / credits accounts show a fresher reading another device took of the
/// same account, along with member-scoped shared spending in `tz_offset_minutes`.
/// `own` must come straight from `query_own_payg_accounts_conn`.
pub(crate) fn apply_shared_account_balances(
    conn: &Connection,
    own: &mut [OwnPaygAccountRow],
    now_ms: i64,
    tz_offset_minutes: i32,
) -> CoreResult<()> {
    let mut rows = load_remote_payg_snapshots(conn)?;
    if rows.is_empty() || own.is_empty() {
        return Ok(());
    }
    let local_id = query_local_device(conn)?.device_id;
    rows.extend(local_payg_snapshots(conn, own)?);

    for group in group_payg_snapshots(conn, rows, now_ms, tz_offset_minutes, true)? {
        let (others, other_ids): (Vec<String>, Vec<String>) = group
            .devices
            .iter()
            .filter(|d| d.device_id != local_id)
            .map(|d| (d.device_display_name.clone(), d.device_id.clone()))
            .unzip();
        if others.is_empty() {
            continue;
        }
        for (status, _, _) in own.iter_mut().filter(|(s, _, _)| {
            s.account.enabled
                && group
                    .member_ids
                    .iter()
                    .any(|m| m == &payg_row_id(&local_id, &s.account.account_id))
        }) {
            status.shared_devices = others.clone();
            status.shared_device_ids = other_ids.clone();
            status.today_cost_micro_usd = group.snapshot.today_cost_micro_usd;
            status.month_cost_micro_usd = group.snapshot.month_cost_micro_usd;
            status.budget_used_percent = status
                .account
                .monthly_budget_micro_usd
                .filter(|&budget| budget > 0)
                .map(|budget| (status.month_cost_micro_usd as f64 / budget as f64) * 100.0);
            if group.reported_by_device_id != local_id
                && has_official_payg_balance(
                    group.snapshot.currency.as_deref(),
                    group.snapshot.total_balance_micro,
                )
            {
                if let Some(ref currency) = group.snapshot.currency {
                    let (daily_used, daily_limit) = status
                        .official_balance
                        .as_ref()
                        .map_or((None, None), |b| (b.daily_quota_used_micro, b.daily_quota_limit_micro));
                    status.official_balance = Some(ProviderBalanceSnapshot {
                        provider_id: status.account.provider_id.clone(),
                        currency: currency.clone(),
                        total_balance_micro: group.snapshot.total_balance_micro,
                        granted_balance_micro: group.snapshot.granted_balance_micro,
                        topped_up_balance_micro: group.snapshot.topped_up_balance_micro,
                        daily_quota_used_micro: daily_used,
                        daily_quota_limit_micro: daily_limit,
                        fetched_at_ms: group
                            .snapshot
                            .fetched_at_ms
                            .unwrap_or(group.snapshot.updated_at_ms),
                    });
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analytics::MonthlyQuery;
    use crate::domain::{SyncEnvelopeV1, SyncSubscriptionSnapshot};
    use crate::Storage;

    const MIN: i64 = 60_000;

    fn now() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    /// UTC offset in minutes that puts `at_ms` at local noon. For tests that compare today's spend
    /// across hours and must not cross midnight, whatever time they run.
    fn noon_offset(at_ms: i64) -> i32 {
        (12 * 60 - at_ms.rem_euclid(DAY_MS) / MIN) as i32
    }

    /// A cycle end that is clearly not on the hour.
    fn cycle_end(now_ms: i64, days: i64) -> i64 {
        (now_ms + days * DAY_MS).div_euclid(HOUR_MS) * HOUR_MS + 17 * MIN + 31_000
    }

    fn snap(provider: &str, window: &str, used: f64, reset: Option<i64>) -> SyncSubscriptionSnapshot {
        SyncSubscriptionSnapshot {
            plan_id: format!("auto_{provider}"),
            provider_id: provider.to_string(),
            plan_name: format!("{provider} plan"),
            window_id: window.to_string(),
            window_label: window.to_string(),
            used_percent: used,
            resets_at_ms: reset,
            source: "official_cli".to_string(),
            monthly_fee_micro_usd: 100_000_000,
            account_key: None,
            observed_at_ms: None,
            changed_at_ms: None,
        }
    }

    fn keyed(mut s: SyncSubscriptionSnapshot, key: &str, observed: i64) -> SyncSubscriptionSnapshot {
        s.account_key = Some(key.to_string());
        s.observed_at_ms = Some(observed);
        s
    }

    fn push(storage: &Storage, device: &str, snaps: Vec<SyncSubscriptionSnapshot>, at: i64) {
        let envelope = SyncEnvelopeV1 {
            schema_version: 1,
            device_id: device.to_string(),
            device_display_name: device.to_uppercase(),
            generated_at_ms: at,
            since_watermark_ms: 0,
            hourly_deltas: Vec::new(),
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: snaps,
            payg_snapshots: Vec::new(),
        };
        storage.apply_remote_sync_envelope_v1(&envelope, at).expect("apply");
    }

    fn observe(storage: &Storage, provider: &str, used: f64, reset: i64, at: i64, key: Option<&str>) {
        storage
            .replace_provider_source_rate_limits(
                provider,
                "official_cli",
                &[ObservedRateLimitWindow {
                    provider_id: provider.to_string(),
                    window_name: "7d".to_string(),
                    used_percent: used,
                    window_minutes: Some(10_080),
                    resets_at_ms: Some(reset),
                    observed_at_ms: at,
                    source: Some("official_cli".to_string()),
                    plan_hint: Some("max".to_string()),
                    account_key: key.map(str::to_string),
                }],
            )
            .expect("observe");
    }

    fn merged(storage: &Storage, at: i64) -> Vec<MergedSubscriptionSnapshot> {
        storage.list_merged_remote_subscriptions(at).expect("merged")
    }

    #[test]
    fn the_overview_shows_the_gemini_pool_when_only_another_device_still_reads_it() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let shown = |device: Option<&str>| {
            let filter = crate::analytics::AnalyticsFilter {
                start_ms: t - HOUR_MS,
                end_ms: t,
                provider_id: None,
                device_id: device.map(str::to_string),
                tz_offset_minutes: 0,
                all_time: false,
            };
            let row = db.query_mobile_overview(&filter, t).expect("overview").providers.into_iter()
                .find(|p| p.provider_id == "antigravity").expect("row");
            let windows: Vec<_> = row.quota_windows.into_iter().map(|w| (w.label, w.used_percent)).collect();
            assert_eq!(windows, [("gemini-5h".to_string(), 5.0), ("gemini-weekly".to_string(), 74.0)]);
            (row.active_window_label.expect("label"), row.active_window_used_percent.expect("used"))
        };
        push(&db, "mac", vec![
            keyed(snap("antigravity", "3p-weekly", 100.0, Some(cycle_end(t, 1))), "v1:a", t),
            keyed(snap("antigravity", "gemini-weekly", 74.0, Some(cycle_end(t, 4))), "v1:a", t),
            keyed(snap("antigravity", "gemini-5h", 5.0, Some(t + HOUR_MS)), "v1:a", t),
        ], t);
        // Without a plan on this device the most used window counts, but only within the Gemini pool.
        assert_eq!(shown(None), ("gemini-weekly".to_string(), 74.0));
        assert_eq!(shown(Some("mac")), ("gemini-weekly".to_string(), 74.0));

        // This device last looked days ago: its Gemini cycles are over, while the unused Claude / GPT
        // pool had no reset time and so still counts as current.
        let seen = t - 6 * DAY_MS;
        let window = |name: &str, used: f64, minutes: i64, reset: Option<i64>| ObservedRateLimitWindow {
            provider_id: "antigravity".to_string(),
            window_name: name.to_string(),
            used_percent: used,
            window_minutes: Some(minutes),
            resets_at_ms: reset,
            observed_at_ms: seen,
            source: Some("official_cli".to_string()),
            plan_hint: Some("ultra".to_string()),
            account_key: Some("v1:a".to_string()),
        };
        db.replace_provider_source_rate_limits("antigravity", "official_cli", &[
            window("gemini-weekly", 34.0, 10_080, Some(t - DAY_MS)),
            window("gemini-5h", 18.0, 300, Some(seen + HOUR_MS)),
            window("3p-weekly", 0.0, 10_080, None),
            window("3p-5h", 0.0, 300, None),
        ]).expect("observe");
        let plans = db.query_subscriptions(t).expect("plans");
        let ids: Vec<_> = plans[0].windows.iter().map(|w| w.window_id.as_str()).collect();
        assert_eq!(ids, ["gemini-5h", "gemini-weekly", "3p-weekly"]);
        assert_eq!(shown(None), ("gemini-5h".to_string(), 5.0));
    }

    #[test]
    fn same_account_shows_the_freshest_reading_once() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        push(&db, "mac", vec![keyed(snap("claude_code", "7d", 60.0, Some(reset)), "v1:a", t - MIN)], t);
        // The PC synced later, but its reading is older.
        push(&db, "pc", vec![
            keyed(snap("claude_code", "7d", 36.0, Some(reset)), "v1:a", t - 90 * MIN),
            keyed(snap("claude_code", "5h", 10.0, Some(t + HOUR_MS)), "v1:a", t - 90 * MIN),
        ], t + MIN);

        let rows = merged(&db, t + MIN);
        assert_eq!(rows.len(), 2, "one row per window");
        let week = rows.iter().find(|r| r.snapshot.window_id == "7d").expect("7d");
        assert_eq!(week.snapshot.used_percent, 60.0);
        assert_eq!(week.reported_by_device_id, "mac");
        assert_eq!(week.snapshot.device_display_name, "MAC + PC");
        assert_eq!(week.member_ids, ["mac::auto_claude_code::7d", "pc::auto_claude_code::7d"]);
        // The window only the PC knows is kept under the same identity.
        let session = rows.iter().find(|r| r.snapshot.window_id == "5h").expect("5h");
        assert_eq!(session.snapshot.device_id, "mac");

        // Once the PC reads again it takes over, and the row keeps its id.
        push(&db, "pc", vec![keyed(snap("claude_code", "7d", 71.0, Some(reset)), "v1:a", t + 2 * MIN)], t + 3 * MIN);
        let week = merged(&db, t + 3 * MIN).remove(0);
        assert_eq!((week.snapshot.used_percent, week.reported_by_device_id.as_str()), (71.0, "pc"));
        assert_eq!(week.snapshot.device_id, "mac");
    }

    #[test]
    fn different_or_unknown_accounts_stay_separate() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        push(&db, "a", vec![keyed(snap("claude_code", "7d", 60.0, Some(reset)), "v1:a", t)], t);
        push(&db, "b", vec![keyed(snap("claude_code", "7d", 36.0, Some(reset)), "v1:b", t)], t);
        // An older version sends no key. Claude rounds its reset times, so equal times prove nothing.
        push(&db, "c", vec![snap("claude_code", "7d", 36.0, Some(reset))], t);
        push(&db, "d", vec![snap("claude_code", "7d", 36.0, Some(reset))], t);
        assert_eq!(merged(&db, t).len(), 4);
    }

    #[test]
    fn codex_is_matched_by_its_weekly_cycle() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        push(&db, "mac", vec![snap("codex", "7d", 92.0, Some(reset)), snap("codex", "5h", 5.0, Some(t + HOUR_MS))], t);
        push(&db, "pc", vec![snap("codex", "7d", 34.0, Some(reset + 1_000))], t + MIN);
        let rows = merged(&db, t + MIN);
        assert_eq!(rows.len(), 2);
        // No observation times (older Worker): usage only grows within a cycle.
        assert_eq!(rows[0].snapshot.used_percent, 92.0);

        // After the reset the PC starts a new cycle while the Mac still reports the old one.
        let later = reset + 10 * MIN;
        let next = cycle_end(later, 7);
        push(&db, "pc", vec![snap("codex", "7d", 2.0, Some(next))], later);
        let rows = merged(&db, later);
        let week: Vec<_> = rows.iter().filter(|r| r.snapshot.window_id == "7d").collect();
        assert_eq!(week.len(), 1, "the match is remembered across the reset");
        assert_eq!(week[0].snapshot.used_percent, 2.0);

        // Two cycles running at once mean one device switched accounts.
        push(&db, "mac", vec![snap("codex", "7d", 8.0, Some(next + 2 * DAY_MS))], later + MIN);
        assert_eq!(merged(&db, later + MIN).len(), 2);
        push(&db, "mac", vec![snap("codex", "7d", 8.0, Some(later))], later + 2 * MIN);
        assert_eq!(merged(&db, later + 2 * MIN).len(), 2, "the old match is forgotten");
    }

    #[test]
    fn weak_cycle_evidence_is_not_enough() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        let on_the_hour = reset.div_euclid(HOUR_MS) * HOUR_MS;
        let cases = [
            // Untouched quotas all report "7 days from now".
            snap("codex", "7d", 0.0, Some(reset)),
            // Calendar-aligned cycles are the same for everyone.
            snap("codex", "7d", 20.0, Some(on_the_hour)),
            // Short cycles line up too easily.
            snap("codex", "5h", 20.0, Some(t + HOUR_MS + 17_000)),
            snap("kimi_code", "7d", 20.0, Some(reset)),
        ];
        for case in cases {
            push(&db, "a", vec![case.clone()], t);
            push(&db, "b", vec![case.clone()], t);
            assert_eq!(merged(&db, t).len(), 2, "{case:?}");
        }
    }

    #[test]
    fn a_stale_device_never_bridges_two_accounts() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 1);
        for dev in ["a", "b", "c"] {
            push(&db, dev, vec![snap("codex", "7d", 50.0, Some(reset))], t);
        }
        assert_eq!(merged(&db, t).len(), 1);
        // "a" has gone quiet; "b" and "c" now run different cycles.
        let later = reset + HOUR_MS;
        push(&db, "b", vec![snap("codex", "7d", 5.0, Some(cycle_end(later, 7)))], later);
        push(&db, "c", vec![snap("codex", "7d", 6.0, Some(cycle_end(later, 5)))], later);
        let rows = merged(&db, later);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.devices.len() < 3));
    }

    #[test]
    fn devices_known_to_differ_stay_apart_after_one_cycle_ends() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 1);
        for dev in ["a", "b", "c"] {
            push(&db, dev, vec![snap("codex", "7d", 50.0, Some(reset))], t);
        }
        let later = reset + HOUR_MS;
        let end_c = cycle_end(later, 5);
        push(&db, "b", vec![snap("codex", "7d", 5.0, Some(cycle_end(later, 7)))], later);
        push(&db, "c", vec![snap("codex", "7d", 6.0, Some(end_c)), snap("codex", "5h", 90.0, Some(end_c + HOUR_MS))], end_c - MIN);
        let apart = |at: i64| {
            let rows = merged(&db, at);
            !rows.iter().any(|r| {
                let has = |d: &str| r.devices.iter().any(|x| x.device_id == d);
                has("b") && has("c")
            })
        };
        assert!(apart(end_c - MIN));
        // Nothing contradicts any more, but nothing proves it either; "a" must not join them.
        assert!(apart(end_c + MIN));
        push(&db, "c", vec![snap("codex", "5h", 90.0, Some(end_c + HOUR_MS))], end_c + 2 * MIN);
        assert!(apart(end_c + 2 * MIN));
    }

    #[test]
    fn this_device_takes_part_in_the_merged_rows() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let key = compute_account_key("qcode", &["sk-test"]).expect("key");
        let own = |db: &Storage| db.local_device().expect("device").device_id;
        let payload = r#"{"data":{"balance":5.0,"daily_used":10.0,"daily_limit":10.0,"currency":"USD"}}"#;
        let mut remote = keyed(snap("qcode", "24h", 90.0, None), &key, t - MIN);
        remote.source = "official_api".to_string();
        push(&db, "pc", vec![remote], t);
        db.apply_official_balance_payload("qcode", "https://api.qcode.cc/api/v1/usage", payload, Some(&key), t)
            .expect("apply");
        let rows = merged(&db, t);
        assert_eq!((rows.len(), rows[0].snapshot.used_percent, rows[0].devices.len()), (1, 100.0, 2));
        assert_eq!(rows[0].reported_by_device_id, own(&db));
        let plans = db.query_subscriptions(t).expect("plans");
        assert_eq!((&plans[0].shared_devices[..], &plans[0].shared_device_ids[..]), (&["PC".to_string()][..], &["pc".to_string()][..]));
        // An account only this device uses is not part of the synced list.
        push(&db, "pc", vec![], t);
        assert!(merged(&db, t).is_empty());
    }

    #[test]
    fn a_new_api_key_without_quota_clears_the_old_one() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let url = "https://api.qcode.cc/api/v1/usage";
        let with_quota = r#"{"data":{"balance":5.0,"daily_used":9.0,"daily_limit":10.0,"currency":"USD"}}"#;
        let without = r#"{"data":{"balance":10.0,"currency":"USD"}}"#;
        let sent = |db: &Storage| db.build_sync_envelope_v1(0, t).expect("envelope").subscription_snapshots;
        db.apply_official_balance_payload("qcode", url, with_quota, Some("v1:a"), t).expect("a");
        assert_eq!(sent(&db).len(), 1);
        // The same account may leave the quota out for once.
        db.apply_official_balance_payload("qcode", url, without, Some("v1:a"), t).expect("a");
        assert_eq!(sent(&db).len(), 1);
        db.apply_official_balance_payload("qcode", url, without, Some("v1:b"), t).expect("b");
        assert!(sent(&db).is_empty());
        assert!(db.list_subscription_plans().expect("plans").is_empty(), "its plan belonged to the old account");
    }

    #[test]
    fn a_late_api_answer_changes_nothing() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now() - 60 * MIN);
        let url = "https://api.qcode.cc/api/v1/usage";
        let quota = |used: f64| format!(r#"{{"data":{{"balance":{used},"daily_used":{used},"daily_limit":10.0,"currency":"USD"}}}}"#);
        let state = |db: &Storage| {
            (
                db.list_observed_rate_limits().expect("windows"),
                db.get_provider_balance("qcode").expect("balance"),
                db.list_subscription_plans().expect("plans"),
            )
        };
        db.apply_official_balance_payload("qcode", url, &quota(9.0), Some("v1:b"), t).expect("b");
        let before = state(&db);
        assert_eq!((before.0.len(), before.0[0].used_percent), (1, 90.0));
        let late = db.apply_official_balance_payload("qcode", url, &quota(1.0), Some("v1:a"), t - 5_000).expect("a");
        assert_eq!((late.observed_windows_updated, Some(late.balance)), (0, before.1.clone()));
        let without = r#"{"data":{"balance":10.0,"currency":"USD"}}"#;
        db.apply_official_balance_payload("qcode", url, without, Some("v1:c"), t - 10_000).expect("c");
        assert_eq!(state(&db), before);
    }

    #[test]
    fn a_changed_account_keeps_plans_the_user_set_up() {
        let t = now() - 60 * MIN;
        let url = "https://api.qcode.cc/api/v1/usage";
        let quota = r#"{"data":{"balance":5.0,"daily_used":9.0,"daily_limit":10.0,"currency":"USD"}}"#;
        let without = r#"{"data":{"balance":10.0,"currency":"USD"}}"#;
        for is_paused in [false, true] {
            let db = Storage::open_in_memory().expect("db");
            db.apply_official_balance_payload("qcode", url, quota, Some("v1:a"), t).expect("a");
            let mut plan = db.list_subscription_plans().expect("plans").remove(0);
            if is_paused {
                db.set_subscription_plan_enabled(&plan.plan_id, false).expect("pause");
            } else {
                plan.monthly_fee_micro_usd = 30_000_000;
                db.upsert_subscription_plan(&plan).expect("customize");
            }
            db.apply_official_balance_payload("qcode", url, without, Some("v1:b"), t + MIN).expect("b");
            let plans = db.list_subscription_plans().expect("plans");
            assert_eq!((plans.len(), plans[0].enabled), (1, !is_paused));
        }
    }

    #[test]
    fn a_late_reading_of_the_previous_account_changes_nothing() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let window = |name: &str, key: &str, at: i64| ObservedRateLimitWindow {
            provider_id: "minimax_code".to_string(),
            window_name: name.to_string(),
            used_percent: 30.0,
            window_minutes: Some(300),
            resets_at_ms: Some(t + HOUR_MS),
            observed_at_ms: at,
            source: Some("official_api".to_string()),
            plan_hint: None,
            account_key: Some(key.to_string()),
        };
        for w in [window("a", "v1:new", t - 2 * MIN), window("b", "v1:new", t), window("b", "v1:old", t - MIN), window("c", "v1:old", t - MIN)] {
            db.upsert_observed_rate_limits(&[w]).expect("store");
        }
        let mut names: Vec<_> = db
            .list_observed_rate_limits()
            .expect("list")
            .into_iter()
            .map(|w| (w.window_name, w.account_key.unwrap_or_default()))
            .collect();
        names.sort();
        assert_eq!(names, [("a".to_string(), "v1:new".to_string()), ("b".to_string(), "v1:new".to_string())]);
    }

    /// Codex reports limits only while it is used, so its 5h window used to vanish after a break.
    #[test]
    fn a_codex_5h_window_that_ran_out_is_shown_as_reset_but_not_synced() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let week_end = cycle_end(t, 3);
        let end = t - 20 * MIN;
        let read = |name: &str, minutes: i64, used: f64, reset: i64, at: i64| ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: name.to_string(),
            used_percent: used,
            window_minutes: Some(minutes),
            resets_at_ms: Some(reset),
            observed_at_ms: at,
            source: Some("local_log".to_string()),
            plan_hint: Some("plus".to_string()),
            account_key: Some("v1:a".to_string()),
        };
        let used = t - 2 * HOUR_MS;
        db.upsert_observed_rate_limits(&[
            read("primary", 300, 90.0, end, used),
            read("secondary", 10_080, 27.0, week_end, used),
        ])
        .expect("store");
        let shown_at = |db: &Storage, at: i64| -> Vec<(String, f64, Option<i64>, String)> {
            db.query_subscriptions(at).expect("plans")[0]
                .windows
                .iter()
                .map(|w| (w.window_id.clone(), w.used_percent, w.resets_at_ms, w.alert_level.clone()))
                .collect()
        };
        let shown = |db: &Storage| shown_at(db, t);
        let normal = || "normal".to_string();
        let week = ("7d".to_string(), 27.0, Some(week_end), normal());
        assert_eq!(shown(&db), [("5h".to_string(), 0.0, Some(end), normal()), week.clone()]);
        assert_eq!(db.query_tray_summary(t, 0).expect("tray").subscriptions[0].windows.len(), 2);
        let sent = db.build_sync_envelope_v1(0, t).expect("envelope").subscription_snapshots;
        assert_eq!(sent.iter().map(|s| s.window_id.as_str()).collect::<Vec<_>>(), ["7d"]);

        // A window another device sees running wins over the one that ran out here.
        push(&db, "pc", vec![
            keyed(snap("codex", "5h", 12.0, Some(t + HOUR_MS)), "v1:a", t - MIN),
            keyed(snap("codex", "7d", 28.0, Some(week_end)), "v1:a", t - MIN),
        ], t);
        let merged = shown(&db);
        assert_eq!(merged.len(), 2);
        assert_eq!((merged[0].1, merged[0].2), (12.0, Some(t + HOUR_MS)));
        assert_eq!(merged[1].1, 28.0);

        // Another device's reading from before the end says nothing about the 5h window, as that device
        // stops sending it too. One from after the end would have come with a new 5h window.
        // That proof must outlast the time the new window would have run.
        for (read_at, windows) in [(end - MIN, 2), (end + MIN, 2), (end + 10 * MIN, 1)] {
            push(&db, "pc", vec![keyed(snap("codex", "7d", 28.0, Some(week_end)), "v1:a", read_at)], t);
            for at in [t, t + 5 * HOUR_MS] {
                let merged = shown_at(&db, at);
                assert_eq!(merged.len(), windows, "read at {read_at}, shown at {at}");
                assert_eq!(merged[windows - 1].1, 28.0);
            }
        }

        // Reading the same log again, say after it was archived, does not bring the window back; a new
        // reading of it does.
        db.upsert_observed_rate_limits(&[read("primary", 300, 90.0, end, used)]).expect("replay");
        assert_eq!(shown(&db).len(), 1);
        db.upsert_observed_rate_limits(&[read("primary", 300, 3.0, t + HOUR_MS, t)]).expect("new");
        assert_eq!(shown(&db).len(), 2);
        let after = shown_at(&db, t + HOUR_MS);
        assert_eq!((after[0].1, after[0].2), (0.0, Some(t + HOUR_MS)));

        // The window that is gone may be the only reading that names this device's account.
        let db = Storage::open_in_memory().expect("db");
        db.upsert_observed_rate_limits(&[read("primary", 300, 90.0, end, used)]).expect("store");
        for used_percent in [28.0, 29.0] {
            let week = snap("codex", "7d", used_percent, Some(week_end));
            push(&db, "pc", vec![keyed(week, "v1:a", end + 10 * MIN)], t);
            let merged = shown(&db);
            assert_eq!(merged.len(), 1);
            assert_eq!((merged[0].0.as_str(), merged[0].1), ("7d", used_percent));
        }

        // A later reading without the 5h window means the account no longer has one.
        let db = Storage::open_in_memory().expect("db");
        db.upsert_observed_rate_limits(&[
            read("primary", 300, 90.0, end, used),
            read("secondary", 10_080, 27.0, week_end, used + MIN),
        ])
        .expect("store");
        assert_eq!(shown(&db), [week]);
    }

    #[test]
    fn local_plan_shows_a_fresher_reading_but_syncs_only_its_own() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        observe(&db, "claude_code", 40.0, reset, t - 60 * MIN, Some("v1:a"));
        push(&db, "pc", vec![
            keyed(snap("claude_code", "7d", 85.0, Some(reset)), "v1:a", t - MIN),
            keyed(snap("claude_code", "5h", 12.0, Some(t + HOUR_MS)), "v1:a", t - MIN),
        ], t);
        push(&db, "work", vec![keyed(snap("claude_code", "7d", 5.0, Some(reset)), "v1:b", t)], t);

        let plans = db.query_subscriptions(t).expect("plans");
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].shared_devices, ["PC"]);
        let week = plans[0].windows.iter().find(|w| w.window_id == "7d").expect("7d");
        assert_eq!((week.used_percent, week.used_value, week.alert_level.as_str()), (85.0, 85, "warning"));
        assert!(plans[0].windows.iter().any(|w| w.window_id == "5h" && w.used_percent == 12.0));
        assert_eq!(db.query_tray_summary(t, 0).expect("tray").subscriptions[0].windows.len(), 2);

        // The list of other accounts no longer repeats this one.
        let others = db.list_other_account_subscriptions(t).expect("others");
        assert_eq!(others.len(), 1);
        assert_eq!(others[0].snapshot.device_id, "work");

        // Passing on a borrowed value would make an old reading look new.
        let sent = db.build_sync_envelope_v1(0, t).expect("envelope").subscription_snapshots;
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].used_percent, sent[0].observed_at_ms), (40.0, Some(t - 60 * MIN)));
        assert_eq!(sent[0].account_key.as_deref(), Some("v1:a"));

        // A newer reading on this device wins again.
        observe(&db, "claude_code", 88.0, reset, t + MIN, Some("v1:a"));
        let plans = db.query_subscriptions(t + MIN).expect("plans");
        let week = plans[0].windows.iter().find(|w| w.window_id == "7d").expect("7d");
        assert_eq!(week.used_percent, 88.0);

        // Signing in to another account here ends the sharing.
        observe(&db, "claude_code", 1.0, reset, t + 2 * MIN, Some("v1:c"));
        let plans = db.query_subscriptions(t + 2 * MIN).expect("plans");
        assert!(plans[0].shared_devices.is_empty());
        assert_eq!(db.list_other_account_subscriptions(t + 2 * MIN).expect("others").len(), 3);
    }

    #[test]
    fn a_paused_local_plan_does_not_hide_other_devices() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        observe(&db, "claude_code", 40.0, reset, t, Some("v1:a"));
        push(&db, "pc", vec![keyed(snap("claude_code", "7d", 85.0, Some(reset)), "v1:a", t)], t);
        db.set_subscription_plan_enabled("auto_claude_code", false).expect("pause");
        assert_eq!(db.list_other_account_subscriptions(t).expect("others").len(), 1);
        assert!(db.query_subscriptions(t).expect("plans")[0].shared_devices.is_empty());
    }

    #[test]
    fn a_fast_clock_does_not_win_forever() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        push(&db, "fast", vec![keyed(snap("claude_code", "7d", 10.0, Some(reset)), "v1:a", t + DAY_MS)], t);
        push(&db, "ok", vec![keyed(snap("claude_code", "7d", 20.0, Some(reset)), "v1:a", t + MIN)], t + MIN);
        assert_eq!(merged(&db, t + MIN)[0].snapshot.used_percent, 20.0);
    }

    #[test]
    fn a_shared_account_is_paid_once() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        let fee = |db: &Storage, device: Option<&str>| {
            let query = MonthlyQuery {
                year: 2026,
                month: 12,
                provider_id: None,
                device_id: device.map(str::to_string),
                tz_offset_minutes: 0,
                start_ms: None,
                end_ms: None,
            };
            db.query_monthly(&query).expect("monthly").subscription_monthly_fee_micro_usd
        };
        push(&db, "mac", vec![keyed(snap("claude_code", "7d", 1.0, Some(reset)), "v1:a", t)], t);
        push(&db, "pc", vec![keyed(snap("claude_code", "7d", 1.0, Some(reset)), "v1:a", t)], t);
        assert_eq!(fee(&db, None), 100_000_000);
        assert_eq!(fee(&db, Some("pc")), 100_000_000);
        push(&db, "work", vec![keyed(snap("claude_code", "7d", 1.0, Some(reset)), "v1:b", t)], t);
        assert_eq!(fee(&db, None), 200_000_000);
        // "max" on this device is the $100 tier of account a.
        observe(&db, "claude_code", 1.0, reset, t, Some("v1:a"));
        assert_eq!(fee(&db, None), 200_000_000);
    }

    #[test]
    fn one_disagreeing_window_outweighs_a_matching_one() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        let windows = |gemini: i64| {
            vec![
                snap("antigravity", "3p-weekly", 20.0, Some(reset)),
                snap("antigravity", "gemini-weekly", 30.0, Some(gemini)),
            ]
        };
        push(&db, "a", windows(reset), t);
        push(&db, "b", windows(reset), t);
        assert_eq!(merged(&db, t).len(), 2);
        // One pool still lines up, the other does not: the link has to go as well.
        push(&db, "b", windows(reset + DAY_MS), t);
        assert_eq!(merged(&db, t).len(), 4);
        assert_eq!(merged(&db, reset + MIN).len(), 4, "not revived once one cycle is over");
    }

    #[test]
    fn switching_accounts_here_ends_a_remembered_match_for_good() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 1);
        observe(&db, "codex", 40.0, reset, t - MIN, None);
        push(&db, "pc", vec![snap("codex", "7d", 50.0, Some(reset))], t);
        let shared = |at: i64| db.query_subscriptions(at).expect("plans")[0].shared_devices.clone();
        assert_eq!(shared(t), ["PC"]);
        // The PC is offline from here on.
        observe(&db, "codex", 5.0, cycle_end(t, 5), t + MIN, None);
        assert!(shared(t + MIN).is_empty());
        assert!(shared(reset + HOUR_MS).is_empty());
    }

    #[test]
    fn switching_accounts_while_paused_is_noticed_too() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 1);
        observe(&db, "codex", 40.0, reset, t - MIN, None);
        push(&db, "pc", vec![snap("codex", "7d", 50.0, Some(reset))], t);
        db.set_subscription_plan_enabled("auto_codex", false).expect("pause");
        observe(&db, "codex", 5.0, cycle_end(t, 5), t + MIN, None);
        db.set_subscription_plan_enabled("auto_codex", true).expect("resume");
        let plans = db.query_subscriptions(reset + HOUR_MS).expect("plans");
        assert!(plans[0].shared_devices.is_empty());
    }

    #[test]
    fn a_second_plan_on_the_device_needs_its_own_evidence() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        let week = snap("codex", "7d", 20.0, Some(reset));
        push(&db, "a", vec![week.clone()], t);
        push(&db, "b", vec![week.clone()], t);
        let mut other = snap("codex", "5h", 80.0, Some(t + HOUR_MS));
        other.plan_id = "other".to_string();
        push(&db, "a", vec![week, other], t);
        let rows = merged(&db, t);
        assert_eq!(rows.len(), 2);
        let other = rows.iter().find(|r| r.snapshot.plan_id == "other").expect("other");
        assert_eq!((other.devices.len(), other.member_ids.len()), (1, 1));
    }

    #[test]
    fn a_finished_cycle_never_hides_the_running_one() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        push(&db, "a", vec![keyed(snap("claude_code", "5h", 99.0, Some(t - 5_000)), "v1:a", t - 10_000)], t);
        // Slow clock: the reading looks older than it is.
        push(&db, "b", vec![keyed(snap("claude_code", "5h", 2.0, Some(t + 5 * HOUR_MS)), "v1:a", t - MIN)], t);
        let rows = merged(&db, t);
        assert_eq!((rows.len(), rows[0].snapshot.used_percent), (1, 2.0));
    }

    #[test]
    fn a_reading_without_reset_time_expires_with_its_window() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        observe(&db, "claude_code", 40.0, reset, t, Some("v1:a"));
        push(&db, "pc", vec![
            keyed(snap("claude_code", "5h", 96.0, None), "v1:a", t - 5 * DAY_MS),
            keyed(snap("claude_code", "24h", 30.0, None), "v1:a", t - 5 * HOUR_MS),
        ], t);
        let plan = db.query_subscriptions(t).expect("plans").remove(0);
        let ids: Vec<_> = plan.windows.iter().map(|w| w.window_id.as_str()).collect();
        assert_eq!(ids, ["24h", "7d"]);
        assert!(plan.windows.iter().all(|w| w.alert_level == "normal"));
    }

    #[test]
    fn the_chosen_reading_does_not_depend_on_device_ids() {
        let t = now();
        let reset = cycle_end(t, 3);
        let readings = [(80.0, Some(t - 2 * MIN)), (10.0, Some(t - MIN)), (50.0, None)];
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let db = Storage::open_in_memory().expect("db");
            for (device, idx) in ["a", "b", "c"].iter().zip(order) {
                let (used, observed) = readings[idx];
                let mut s = snap("codex", "7d", used, Some(reset));
                s.observed_at_ms = observed;
                push(&db, device, vec![s], t);
            }
            let rows = merged(&db, t);
            assert_eq!((rows.len(), rows[0].snapshot.used_percent), (1, 50.0), "{order:?}");
        }
    }

    #[test]
    fn every_member_is_listed_even_without_the_window() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        push(&db, "a", vec![
            keyed(snap("claude_code", "7d", 20.0, Some(reset)), "v1:a", t),
            keyed(snap("claude_code", "5h", 20.0, Some(t + HOUR_MS)), "v1:a", t),
        ], t);
        push(&db, "b", vec![keyed(snap("claude_code", "7d", 20.0, Some(reset)), "v1:a", t)], t);
        let rows = merged(&db, t);
        let session = rows.iter().find(|r| r.snapshot.window_id == "5h").expect("5h");
        assert_eq!(session.member_ids, ["a::auto_claude_code::5h", "b::auto_claude_code::5h"]);
    }

    #[test]
    fn windows_of_the_previous_api_key_are_dropped() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let window = |name: &str, key: &str, at: i64| ObservedRateLimitWindow {
            provider_id: "minimax_code".to_string(),
            window_name: name.to_string(),
            used_percent: 30.0,
            window_minutes: Some(300),
            resets_at_ms: Some(t + HOUR_MS),
            observed_at_ms: at,
            source: Some("official_api".to_string()),
            plan_hint: None,
            account_key: Some(key.to_string()),
        };
        db.upsert_observed_rate_limits(&[window("5h · A", "v1:a", t - MIN), window("5h · C", "v1:a", t - MIN)])
            .expect("a");
        // The same key may leave a window out.
        db.upsert_observed_rate_limits(&[window("5h · A", "v1:a", t)]).expect("a again");
        let sent = |db: &Storage| {
            db.build_sync_envelope_v1(0, t)
                .expect("envelope")
                .subscription_snapshots
                .into_iter()
                .map(|s| (s.window_id, s.account_key.unwrap_or_default()))
                .collect::<Vec<_>>()
        };
        assert_eq!(sent(&db).len(), 2);
        db.upsert_observed_rate_limits(&[window("5h · B", "v1:b", t)]).expect("b");
        assert_eq!(sent(&db), [("5h · B".to_string(), "v1:b".to_string())]);
    }

    #[test]
    fn a_plan_with_readings_of_two_accounts_is_not_merged() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        push(&db, "a", vec![
            keyed(snap("claude_code", "7d", 20.0, Some(reset)), "v1:a", t),
            keyed(snap("claude_code", "5h", 20.0, Some(t + HOUR_MS)), "v1:b", t),
        ], t);
        push(&db, "b", vec![keyed(snap("claude_code", "7d", 20.0, Some(reset)), "v1:a", t)], t);
        assert_eq!(merged(&db, t).len(), 3);
    }

    #[test]
    fn model_costs_and_monthly_report_charge_the_same_fees() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);
        let device = db.local_device().expect("device").device_id;
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO usage_hourly_rollups (device_id, provider_id, model_id, bucket_start_ms, request_count, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, estimated_cost_micro_usd, total_duration_ms, tps_sample_count, tps_sum, max_output_tps, updated_at_ms)
                 VALUES (?1, 'claude_code', 'claude-opus-5-5', ?2, 1, 1000, 100, 0, 0, 0, 5000, 0, 0, 0, 0, ?3)",
                params![device, t.div_euclid(HOUR_MS) * HOUR_MS, t],
            )?;
            Ok(())
        })
        .expect("usage");
        let fees = |db: &Storage| {
            let monthly = db
                .query_monthly(&MonthlyQuery {
                    year: 2026,
                    month: 12,
                    provider_id: None,
                    device_id: None,
                    tz_offset_minutes: 0,
                    start_ms: None,
                    end_ms: None,
                })
                .expect("monthly")
                .subscription_monthly_fee_micro_usd;
            let models = db
                .query_models_pricing(&crate::analytics::AnalyticsFilter {
                    start_ms: t - DAY_MS,
                    end_ms: t + HOUR_MS,
                    provider_id: None,
                    device_id: None,
                    tz_offset_minutes: 0,
                    all_time: false,
                })
                .expect("models");
            (monthly, models.subscription_allocations[0].monthly_fee_micro_usd)
        };
        observe(&db, "claude_code", 1.0, reset, t, Some("v1:a"));
        push(&db, "mac", vec![keyed(snap("claude_code", "7d", 1.0, Some(reset)), "v1:a", t)], t);
        assert_eq!(fees(&db), (100_000_000, 100_000_000));
        // Another account under the same plan id is another subscription.
        push(&db, "work", vec![keyed(snap("claude_code", "7d", 1.0, Some(reset)), "v1:b", t)], t);
        assert_eq!(fees(&db), (200_000_000, 200_000_000));
        // All devices settle on the same fee, whichever of them knows the higher one.
        let mut pricier = keyed(snap("claude_code", "7d", 1.0, Some(reset)), "v1:a", t);
        pricier.monthly_fee_micro_usd = 200_000_000;
        push(&db, "mac", vec![pricier], t);
        assert_eq!(fees(&db), (300_000_000, 300_000_000));
        push(&db, "mac", vec![], t);
        // Two plans on one device are two purchases; a second device does not buy them again.
        let mut extra = keyed(snap("claude_code", "5h", 1.0, Some(t + HOUR_MS)), "v1:b", t);
        extra.plan_id = "extra".to_string();
        extra.monthly_fee_micro_usd = 20_000_000;
        let both = vec![keyed(snap("claude_code", "7d", 1.0, Some(reset)), "v1:b", t), extra];
        push(&db, "work", both.clone(), t);
        push(&db, "work2", both, t);
        assert_eq!(fees(&db), (220_000_000, 220_000_000));
    }

    #[test]
    fn account_keys_need_a_complete_identity() {
        let key = compute_account_key("claude_code", &["org", "me@example.com"]).expect("key");
        assert!(key.starts_with("v1:") && key.len() == 35 && !key.contains("example"));
        assert_ne!(Some(key), compute_account_key("codex", &["org", "me@example.com"]));
        assert_ne!(
            compute_account_key("p", &["ab", "c"]),
            compute_account_key("p", &["a", "bc"])
        );
        assert_eq!(compute_account_key("p", &["org", " "]), None);
        assert_eq!(compute_account_key("p", &[]), None);
    }

    fn codex_credits_snap(
        balance_micro: i64,
        fetched_at_ms: i64,
        today_cost_micro_usd: i64,
        month_cost_micro_usd: i64,
        updated_at_ms: i64,
    ) -> crate::domain::SyncPaygSnapshot {
        crate::domain::SyncPaygSnapshot {
            account_id: "auto_codex".to_string(),
            provider_id: "codex".to_string(),
            account_name: "Codex Credits".to_string(),
            enabled: true,
            currency: Some("CREDITS".to_string()),
            total_balance_micro: Some(balance_micro),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            remaining_manual_balance_micro_usd: None,
            monthly_budget_micro_usd: None,
            today_cost_micro_usd,
            month_cost_micro_usd,
            fetched_at_ms: Some(fetched_at_ms),
            updated_at_ms,
            account_key: None,
            device_scoped_spend: true,
            cycle_reset_ms: None,
        }
    }

    fn push_with_payg(
        storage: &Storage,
        device: &str,
        snaps: Vec<SyncSubscriptionSnapshot>,
        payg: Vec<crate::domain::SyncPaygSnapshot>,
        at: i64,
    ) {
        let envelope = SyncEnvelopeV1 {
            schema_version: 1,
            device_id: device.to_string(),
            device_display_name: device.to_uppercase(),
            generated_at_ms: at,
            since_watermark_ms: 0,
            hourly_deltas: Vec::new(),
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: snaps,
            payg_snapshots: payg,
        };
        storage.apply_remote_sync_envelope_v1(&envelope, at).expect("apply");
    }

    fn keyed_credits(key: &str, micro: i64, at: i64) -> crate::domain::SyncPaygSnapshot {
        let mut credits = codex_credits_snap(micro, at, 0, 0, at);
        credits.account_key = Some(key.to_string());
        credits
    }

    #[test]
    fn codex_accounts_named_by_their_login_survive_an_early_weekly_reset() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let (old_end, new_end) = (cycle_end(t, 3), cycle_end(t, 6));
        let key = compute_account_key("codex", &["ws", "me"]).expect("key");
        let other = compute_account_key("codex", &["ws", "colleague"]).expect("key");
        let credits = |db: &Storage| db.list_merged_remote_payg_snapshots(t, 480).expect("payg");

        // The Mac was last used before the weekly limit was reset ahead of time, the PC after it.
        push_with_payg(
            &db,
            "mac",
            vec![keyed(snap("codex", "7d", 100.0, Some(old_end)), &key, t - HOUR_MS)],
            vec![keyed_credits(&key, 41_771_000_000, t - HOUR_MS)],
            t - HOUR_MS,
        );
        push_with_payg(
            &db,
            "pc",
            vec![keyed(snap("codex", "7d", 16.0, Some(new_end)), &key, t)],
            vec![keyed_credits(&key, 41_643_000_000, t)],
            t,
        );
        let rows = merged(&db, t);
        assert_eq!((rows.len(), rows[0].snapshot.used_percent), (1, 16.0));
        let payg = credits(&db);
        assert_eq!((payg.len(), payg[0].snapshot.total_balance_micro), (1, Some(41_643_000_000)));

        // Someone else's login stays apart, even in the same cycle.
        push_with_payg(
            &db,
            "laptop",
            vec![keyed(snap("codex", "7d", 20.0, Some(new_end)), &other, t)],
            vec![keyed_credits(&other, 5_000_000, t)],
            t,
        );
        assert_eq!((merged(&db, t).len(), credits(&db).len()), (2, 2));
    }

    #[test]
    fn a_codex_device_without_a_login_fingerprint_is_still_matched_by_cycle() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let end = cycle_end(t, 3);
        let key = compute_account_key("codex", &["ws", "me"]).expect("key");
        let other = compute_account_key("codex", &["ws", "colleague"]).expect("key");
        let push_old_version = |end: i64, micro: i64, at: i64| {
            push_with_payg(
                &db,
                "pc",
                vec![snap("codex", "7d", 40.0, Some(end))],
                vec![codex_credits_snap(micro, at, 0, 0, at)],
                at,
            );
        };
        push_with_payg(
            &db,
            "mac",
            vec![keyed(snap("codex", "7d", 30.0, Some(end)), &key, t - MIN)],
            vec![keyed_credits(&key, 700_000_000, t - MIN)],
            t - MIN,
        );
        push_old_version(end, 690_000_000, t);
        let credits = |at: i64| db.list_merged_remote_payg_snapshots(at, 480).expect("payg");
        assert_eq!(merged(&db, t).len(), 1);
        let payg = credits(t);
        assert_eq!((payg.len(), payg[0].snapshot.total_balance_micro), (1, Some(690_000_000)));
        assert_eq!(payg[0].snapshot.account_key.as_ref(), Some(&key));

        // A device that names no account must not join two that do.
        push(&db, "laptop", vec![keyed(snap("codex", "7d", 35.0, Some(end)), &other, t)], t);
        let rows = merged(&db, t);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.devices.len() < 3));
        push(&db, "laptop", Vec::new(), t);

        push_old_version(end + DAY_MS, 9_000_000, t + MIN);
        assert_eq!((merged(&db, t + MIN).len(), credits(t + MIN).len()), (2, 2), "another cycle");
    }

    #[test]
    fn signing_in_to_another_codex_account_drops_the_old_balance() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let window = |key: Option<&str>, name: &str, at: i64| ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: name.to_string(),
            used_percent: 20.0,
            window_minutes: Some(10_080),
            resets_at_ms: Some(cycle_end(t, 3)),
            observed_at_ms: at,
            source: Some("local_log".to_string()),
            plan_hint: None,
            account_key: key.map(str::to_string),
        };
        let store = |key: Option<&str>, name: &str, at: i64| {
            db.upsert_observed_rate_limits(&[window(key, name, at)]).expect("window");
        };
        let balance = |key: Option<&str>, micro: i64, at: i64| {
            let snapshot = ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(micro),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: at,
            };
            db.upsert_logged_balance_if_newer(&snapshot, None, key).expect("balance");
        };
        let sent = || {
            let envelope = db.build_sync_envelope_v1(0, t).expect("envelope");
            let credits = envelope.payg_snapshots.first().cloned();
            credits.and_then(|p| Some((p.account_key, p.total_balance_micro?)))
        };
        balance(None, 1_000_000, t - 9 * MIN);
        store(Some("v1:a"), "secondary", t - 8 * MIN);
        assert_eq!(sent(), None, "nothing tells whose balance that was");
        balance(Some("v1:a"), 2_000_000, t - 8 * MIN);
        store(Some("v1:a"), "primary", t - 7 * MIN);
        assert_eq!(sent(), Some((Some("v1:a".to_string()), 2_000_000)));
        assert_eq!(db.list_observed_rate_limits().expect("limits").len(), 1, "one weekly window");

        store(Some("v1:b"), "secondary", t - 5 * MIN);
        assert_eq!(sent(), None);
        balance(Some("v1:b"), 3_000_000, t - 5 * MIN);
        // A file of the old account that is read late changes nothing.
        store(Some("v1:a"), "secondary", t - 6 * MIN);
        balance(Some("v1:a"), 2_000_000, t - 6 * MIN);
        assert_eq!(sent(), Some((Some("v1:b".to_string()), 3_000_000)));
    }

    #[test]
    fn codex_credits_follow_subscription_account_merging_and_split_on_switch() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);

        // Mac read 766.76 Credits an hour ago; PC read 710.25 Credits a minute ago on the same Codex account.
        push_with_payg(
            &db,
            "mac",
            vec![snap("codex", "7d", 40.0, Some(reset))],
            vec![codex_credits_snap(766_760_000, t - HOUR_MS, 200_000, 1_000_000, t - HOUR_MS)],
            t - HOUR_MS,
        );
        push_with_payg(
            &db,
            "pc",
            vec![snap("codex", "7d", 52.0, Some(reset + 1_000))],
            vec![codex_credits_snap(710_250_000, t - MIN, 450_000, 1_500_000, t)],
            t,
        );

        let merged_payg = db.list_merged_remote_payg_snapshots(t, 480).expect("merged payg");
        assert_eq!(merged_payg.len(), 1, "two computers on one Codex account show one Credits row");
        assert_eq!(merged_payg[0].snapshot.account_name, "Codex Credits");
        assert_eq!(merged_payg[0].snapshot.device_display_name, "MAC + PC");
        assert_eq!(merged_payg[0].snapshot.total_balance_micro, Some(710_250_000));
        assert_eq!(merged_payg[0].reported_by_device_id, "pc");
        assert_eq!(
            merged_payg[0].member_ids,
            ["mac::auto_codex", "pc::auto_codex"]
        );

        // Widget snapshot and mobile bootstrap both collapse the shared Codex Credits row to one entry.
        let boot = db.get_mobile_bootstrap(t, 480).expect("bootstrap");
        assert_eq!(boot.remote_payg_accounts.len(), 2);
        assert_eq!(boot.merged_payg_accounts.len(), 1);
        let widget = db.build_mobile_widget_snapshot(t, 480).expect("widget");
        assert_eq!(widget.payg_accounts.len(), 1);
        assert_eq!(widget.payg_accounts[0].total_balance_micro, Some(710_250_000));

        // After the weekly reset, PC enters the new cycle first: remembered account link keeps Credits merged.
        let later = reset + 10 * MIN;
        let next_reset = cycle_end(later, 7);
        push_with_payg(
            &db,
            "pc",
            vec![snap("codex", "7d", 3.0, Some(next_reset))],
            vec![codex_credits_snap(705_000_000, later - MIN, 100_000, 1_600_000, later)],
            later,
        );
        let merged_after_reset = db
            .list_merged_remote_payg_snapshots(later, 480)
            .expect("merged after reset");
        assert_eq!(merged_after_reset.len(), 1);
        assert_eq!(merged_after_reset[0].snapshot.total_balance_micro, Some(705_000_000));

        // Once Mac reports a different running 7d cycle (switched to another Codex account), Credits split apart.
        push_with_payg(
            &db,
            "mac",
            vec![snap("codex", "7d", 15.0, Some(next_reset + 2 * DAY_MS))],
            vec![codex_credits_snap(500_000_000, later + MIN, 50_000, 50_000, later + MIN)],
            later + MIN,
        );
        let split_payg = db
            .list_merged_remote_payg_snapshots(later + MIN, 480)
            .expect("split payg");
        assert_eq!(split_payg.len(), 2, "different Codex accounts stay separate");
    }

    #[test]
    fn local_codex_credits_and_api_balances_borrow_fresher_readings_without_re_exporting() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);

        // Local device observed Codex 7d + 766.76 Credits an hour ago.
        observe(&db, "codex", 35.0, reset, t - HOUR_MS, None);
        db.upsert_provider_balance_if_newer(&ProviderBalanceSnapshot {
            provider_id: "codex".to_string(),
            currency: "CREDITS".to_string(),
            total_balance_micro: Some(766_760_000),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: t - HOUR_MS,
        })
        .expect("local codex credits");

        // Remote PC shares the same Codex cycle and has a fresher 680.00 Credits reading,
        // plus a manual budget tracker that must never merge without an official balance.
        push_with_payg(
            &db,
            "pc",
            vec![snap("codex", "7d", 48.0, Some(reset))],
            vec![
                codex_credits_snap(680_000_000, t - MIN, 300_000, 900_000, t),
                crate::domain::SyncPaygSnapshot {
                    account_id: "manual_codex_budget".to_string(),
                    provider_id: "codex".to_string(),
                    account_name: "Codex 预算".to_string(),
                    enabled: true,
                    currency: None,
                    total_balance_micro: None,
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    remaining_manual_balance_micro_usd: Some(25_000_000),
                    monthly_budget_micro_usd: Some(50_000_000),
                    today_cost_micro_usd: 0,
                    month_cost_micro_usd: 0,
                    fetched_at_ms: None,
                    updated_at_ms: t,
                    account_key: None,
                    device_scoped_spend: true,
                    cycle_reset_ms: None,
                },
            ],
            t,
        );

        let local_payg = db.query_payg_accounts(t, 480).expect("local payg");
        assert_eq!(local_payg.len(), 1);
        assert_eq!(local_payg[0].shared_devices, ["PC"]);
        assert_eq!(
            local_payg[0].official_balance.as_ref().and_then(|b| b.total_balance_micro),
            Some(680_000_000)
        );

        // Sync export must still carry this device's own local reading (766.76), not the borrowed one.
        let exported = db.build_sync_envelope_v1(0, t).expect("export").payg_snapshots;
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].total_balance_micro, Some(766_760_000));

        // Balance-only API accounts (no subscription windows) merge by account_key and clamp fast clocks.
        let ds_key = compute_account_key("deepseek_harness", &["sk-ds-shared"]).expect("ds key");
        db.apply_official_balance_payload(
            "deepseek_harness",
            "https://api.deepseek.com/user/balance",
            r#"{"balance_infos":[{"currency":"CNY","total_balance":"40.00"}]}"#,
            Some(&ds_key),
            t - 10 * MIN,
        )
        .expect("local ds");
        push_with_payg(
            &db,
            "fast_mac",
            Vec::new(),
            vec![crate::domain::SyncPaygSnapshot {
                account_id: "auto_deepseek_harness".to_string(),
                provider_id: "deepseek_harness".to_string(),
                account_name: "DeepSeek 官方账户余额".to_string(),
                enabled: true,
                currency: Some("CNY".to_string()),
                total_balance_micro: Some(99_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 0,
                month_cost_micro_usd: 0,
                fetched_at_ms: Some(t + DAY_MS),
                updated_at_ms: t - 20 * MIN,
                account_key: Some(ds_key.clone()),
                device_scoped_spend: false,
                cycle_reset_ms: None,
            }],
            t - 20 * MIN,
        );
        // fast_mac's future fetched_at_ms was clamped to its receive time (t - 20min), so local (t - 10min) wins!
        let ds_status = db
            .query_payg_accounts(t, 480)
            .expect("query ds")
            .into_iter()
            .find(|s| s.account.provider_id == "deepseek_harness")
            .expect("ds status");
        assert_eq!(ds_status.shared_devices, ["FAST_MAC"]);
        assert_eq!(
            ds_status.official_balance.as_ref().and_then(|b| b.total_balance_micro),
            Some(40_000_000)
        );
        let ds_exported = db
            .build_sync_envelope_v1(0, t)
            .expect("export ds")
            .payg_snapshots
            .into_iter()
            .find(|p| p.provider_id == "deepseek_harness")
            .expect("ds snap");
        assert_eq!(ds_exported.account_key.as_deref(), Some(ds_key.as_str()));
    }

    #[test]
    fn shared_payg_spend_isolates_distinct_accounts_honors_corrections_and_incomplete_rollups() {
        use chrono::TimeZone;
        use crate::domain::{compute_event_id, NormalizedUsageEvent, PaygAccount, SyncHourlyDelta};

        let db = Storage::open_in_memory().expect("db");
        let local_id = db.local_device().expect("local").device_id;
        let bucket = chrono::Utc
            .with_ymd_and_hms(2026, 12, 15, 8, 0, 0)
            .single()
            .expect("bucket")
            .timestamp_millis();
        let t = bucket + 30 * MIN;
        let key_ab = compute_account_key("deepseek_harness", &["sk-shared-ab"]).expect("key ab");
        let key_c = compute_account_key("deepseek_harness", &["sk-other-c"]).expect("key c");

        // Local device A spends $1.00 on `deepseek_harness` (key_ab) with a $10.00 monthly budget.
        // (`deepseek-chat` catalog rule: $0.28/1M input, $0.42/1M output -> 2M input + 1.047619M output = $1.00)
        db.ingest_events_with_cursor(
            &[NormalizedUsageEvent {
                event_id: compute_event_id("deepseek_harness", "s-a", "1", bucket + MIN),
                device_id: local_id,
                provider_id: "deepseek_harness".to_string(),
                session_id: "s-a".to_string(),
                project_label: "proj".to_string(),
                model_id: "deepseek-chat".to_string(),
                timestamp_ms: bucket + MIN,
                input_tokens: 2_000_000,
                output_tokens: 1_047_619,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                observable_only: false,
                duration_ms: None,
                ttft_ms: None,
                output_tps: None,
                estimated_cost_micro_usd: 1_000_000,
                cache_saved_micro_usd: 0,
            }],
            None,
            &[],
        )
        .expect("ingest local $1");
        db.upsert_payg_account(&PaygAccount {
            account_id: "manual_ds_a".to_string(),
            provider_id: "deepseek_harness".to_string(),
            account_name: "DeepSeek Team AB".to_string(),
            enabled: true,
            manual_balance_micro_usd: None,
            balance_anchor_ms: None,
            monthly_budget_micro_usd: Some(10_000_000),
            is_auto: false,
            updated_at_ms: t,
        })
        .expect("upsert local budget");
        db.apply_official_balance_payload(
            "deepseek_harness",
            "https://api.deepseek.com/user/balance",
            r#"{"balance_infos":[{"currency":"CNY","total_balance":"50.00"}]}"#,
            Some(&key_ab),
            t - 5 * MIN,
        )
        .expect("local ds balance");

        let make_delta = |cost_micro: i64, updated_ms: i64| SyncHourlyDelta {
            provider_id: "deepseek_harness".to_string(),
            model_id: "custom-unpriced-ds-model".to_string(),
            bucket_start_ms: bucket,
            request_count: 1,
            observable_step_count: 0,
            input_tokens: 1_000,
            output_tokens: 1_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            reasoning_tokens: 0,
            estimated_cost_micro_usd: cost_micro,
            cache_saved_micro_usd: 0,
            total_duration_ms: 0,
            tps_sample_count: 0,
            tps_sum: 0.0,
            max_output_tps: 0.0,
            updated_at_ms: updated_ms,
        };

        // Remote B shares key_ab and spends $2.00; remote C uses key_c and spends $9.00.
        db.apply_remote_sync_envelope_v1(
            &SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "dev_b".to_string(),
                device_display_name: "DEV_B".to_string(),
                generated_at_ms: t,
                since_watermark_ms: 0,
                hourly_deltas: vec![make_delta(2_000_000, t - 2 * MIN)],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: vec![crate::domain::SyncPaygSnapshot {
                    account_id: "auto_deepseek_harness".to_string(),
                    provider_id: "deepseek_harness".to_string(),
                    account_name: "DeepSeek 官方账户余额".to_string(),
                    enabled: true,
                    currency: Some("CNY".to_string()),
                    total_balance_micro: Some(48_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    remaining_manual_balance_micro_usd: None,
                    monthly_budget_micro_usd: None,
                    // Even if an older B exported an inflated legacy provider-wide snapshot ($11),
                    // complete rollups for A ($1) + B ($2) must produce $3, never $11 or $12!
                    today_cost_micro_usd: 11_000_000,
                    month_cost_micro_usd: 11_000_000,
                    fetched_at_ms: Some(t - MIN),
                    updated_at_ms: t,
                    account_key: Some(key_ab.clone()),
                    device_scoped_spend: false,
                    cycle_reset_ms: None,
                }],
            },
            t,
        )
        .expect("apply B");

        db.apply_remote_sync_envelope_v1(
            &SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "dev_c".to_string(),
                device_display_name: "DEV_C".to_string(),
                generated_at_ms: t,
                since_watermark_ms: 0,
                hourly_deltas: vec![make_delta(9_000_000, t - MIN)],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: vec![crate::domain::SyncPaygSnapshot {
                    account_id: "auto_deepseek_harness".to_string(),
                    provider_id: "deepseek_harness".to_string(),
                    account_name: "DeepSeek 官方账户余额".to_string(),
                    enabled: true,
                    currency: Some("CNY".to_string()),
                    total_balance_micro: Some(200_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    remaining_manual_balance_micro_usd: None,
                    monthly_budget_micro_usd: None,
                    today_cost_micro_usd: 9_000_000,
                    month_cost_micro_usd: 9_000_000,
                    fetched_at_ms: Some(t - MIN),
                    updated_at_ms: t,
                    account_key: Some(key_c.clone()),
                    device_scoped_spend: true,
                    cycle_reset_ms: None,
                }],
            },
            t,
        )
        .expect("apply C");

        // 1. Export from A must carry ONLY A's $1.00 spend (not A+B+C = $12.00) with device_scoped_spend=true.
        let exported = db
            .build_sync_envelope_v1(0, t)
            .expect("export A")
            .payg_snapshots;
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].today_cost_micro_usd, 1_000_000);
        assert_eq!(exported[0].month_cost_micro_usd, 1_000_000);
        assert!(exported[0].device_scoped_spend);

        // 2. Local status and merged synced rows show A+B = $3.00 (30% of $10 budget) and C = $9.00 separately.
        let local_payg = db.query_payg_accounts(t, 480).expect("local payg");
        assert_eq!(local_payg.len(), 1);
        assert_eq!(local_payg[0].today_cost_micro_usd, 3_000_000);
        assert_eq!(local_payg[0].month_cost_micro_usd, 3_000_000);
        assert_eq!(local_payg[0].budget_used_percent, Some(30.0));

        let merged = db.list_merged_remote_payg_snapshots(t, 480).expect("merged");
        assert_eq!(merged.len(), 2);
        let merged_ab = merged
            .iter()
            .find(|m| m.snapshot.account_key.as_deref() == Some(key_ab.as_str()))
            .expect("ab group");
        let merged_c = merged
            .iter()
            .find(|m| m.snapshot.account_key.as_deref() == Some(key_c.as_str()))
            .expect("c group");
        assert_eq!(merged_ab.snapshot.today_cost_micro_usd, 3_000_000);
        assert_eq!(merged_ab.snapshot.month_cost_micro_usd, 3_000_000);
        assert_eq!(merged_c.snapshot.today_cost_micro_usd, 9_000_000);

        // 3. Correction: B sends a corrected rollup reducing spend from $2.00 -> $1.00; merged drops to $2.00.
        db.apply_remote_sync_envelope_v1(
            &SyncEnvelopeV1 {
                schema_version: 1,
                device_id: "dev_b".to_string(),
                device_display_name: "DEV_B".to_string(),
                generated_at_ms: t + MIN,
                since_watermark_ms: t,
                hourly_deltas: vec![make_delta(1_000_000, t + MIN)],
                deleted_hourly_buckets: Vec::new(),
                replace_all_rollups: false,
                subscription_snapshots: Vec::new(),
                payg_snapshots: vec![crate::domain::SyncPaygSnapshot {
                    account_id: "auto_deepseek_harness".to_string(),
                    provider_id: "deepseek_harness".to_string(),
                    account_name: "DeepSeek 官方账户余额".to_string(),
                    enabled: true,
                    currency: Some("CNY".to_string()),
                    total_balance_micro: Some(48_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    remaining_manual_balance_micro_usd: None,
                    monthly_budget_micro_usd: None,
                    today_cost_micro_usd: 2_000_000,
                    month_cost_micro_usd: 2_000_000,
                    fetched_at_ms: Some(t - MIN),
                    updated_at_ms: t + MIN,
                    account_key: Some(key_ab.clone()),
                    device_scoped_spend: true,
                    cycle_reset_ms: None,
                }],
            },
            t + MIN,
        )
        .expect("correct B");
        let after_correction = db
            .query_payg_accounts(t + MIN, 480)
            .expect("after correction");
        assert_eq!(after_correction[0].today_cost_micro_usd, 2_000_000);
        assert_eq!(after_correction[0].month_cost_micro_usd, 2_000_000);

        // 4. Incomplete rollups: D joins key_ab with a device_scoped_spend=true snapshot ($4.00) before rollups arrive.
        push_with_payg(
            &db,
            "dev_d",
            Vec::new(),
            vec![crate::domain::SyncPaygSnapshot {
                account_id: "auto_deepseek_harness".to_string(),
                provider_id: "deepseek_harness".to_string(),
                account_name: "DeepSeek 官方账户余额".to_string(),
                enabled: true,
                currency: Some("CNY".to_string()),
                total_balance_micro: Some(47_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 4_000_000,
                month_cost_micro_usd: 4_000_000,
                fetched_at_ms: Some(t + 2 * MIN),
                updated_at_ms: t + 2 * MIN,
                account_key: Some(key_ab.clone()),
                device_scoped_spend: true,
                cycle_reset_ms: None,
            }],
            t + 2 * MIN,
        );
        let with_incomplete_d = db
            .query_payg_accounts(t + 2 * MIN, 480)
            .expect("with D");
        assert_eq!(with_incomplete_d[0].today_cost_micro_usd, 6_000_000);
        assert_eq!(with_incomplete_d[0].month_cost_micro_usd, 6_000_000);
    }

    #[test]
    fn codex_account_switch_clears_or_quarantines_stale_credits() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset_x = cycle_end(t, 2);
        let reset_y = cycle_end(t, 5);

        // 1. Fresh DB receiving `CREDITS_NONE` must NOT create a spurious `auto_codex` row.
        db.upsert_provider_balance_if_newer(&ProviderBalanceSnapshot {
            provider_id: "codex".to_string(),
            currency: "CREDITS_NONE".to_string(),
            total_balance_micro: None,
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: t - 50 * MIN,
        })
        .expect("initial clear");
        assert!(db.query_payg_accounts(t, 480).expect("empty").is_empty());

        // 2. Local device logs account X (766.76 Credits at t - 30m), while remote B uses account Y (120 Credits at t - 40m).
        observe(&db, "codex", 40.0, reset_x, t - 30 * MIN, None);
        db.upsert_provider_balance_if_newer(&ProviderBalanceSnapshot {
            provider_id: "codex".to_string(),
            currency: "CREDITS".to_string(),
            total_balance_micro: Some(766_760_000),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: t - 30 * MIN,
        })
        .expect("credits X");
        push_with_payg(
            &db,
            "dev_b",
            vec![snap("codex", "7d", 22.0, Some(reset_y))],
            vec![codex_credits_snap(
                120_000_000,
                t - 40 * MIN,
                0,
                0,
                t - 40 * MIN,
            )],
            t - 40 * MIN,
        );

        // Local device switches X -> Y and logs Y's 7d window WITHOUT any credits line yet.
        // Mid-cycle reset jump must clear X's cached 766.76 Credits so it never overwrites B's 120.00 Credits,
        // and an out-of-order rescan of X's older file (t - 25m < t - 1) must not resurrect X's credits.
        observe(&db, "codex", 23.0, reset_y, t, None);
        db.upsert_provider_balance_if_newer(&ProviderBalanceSnapshot {
            provider_id: "codex".to_string(),
            currency: "CREDITS".to_string(),
            total_balance_micro: Some(766_760_000),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: t - 25 * MIN,
        })
        .expect("stale rescan ignored");
        assert!(db.get_provider_balance("codex").expect("get bal").is_none());
        assert!(db.query_payg_accounts(t, 480).expect("no stale local").is_empty());

        let merged_y = db.list_merged_remote_payg_snapshots(t, 480).expect("merged y");
        assert_eq!(merged_y.len(), 1);
        assert_eq!(merged_y[0].snapshot.total_balance_micro, Some(120_000_000));

        // 3. Remote un-upgraded peer `dev_a` switches X -> Y and re-pushes its stale pre-switch X balance
        //    (`fetched_at_ms = t - 30m`) alongside Y's newly observed 7d window (`observed_at_ms = t`).
        //    Coherence guard quarantines `dev_a`'s stale unkeyed balance so B's 120.00 Credits stays intact.
        let mut y_snap = snap("codex", "7d", 24.0, Some(reset_y));
        y_snap.observed_at_ms = Some(t);
        push_with_payg(
            &db,
            "dev_a",
            vec![y_snap],
            vec![codex_credits_snap(766_760_000, t - 30 * MIN, 0, 0, t)],
            t,
        );
        let merged_with_stale_peer = db
            .list_merged_remote_payg_snapshots(t, 480)
            .expect("merged with stale peer");
        let b_group = merged_with_stale_peer
            .iter()
            .find(|m| m.member_ids.iter().any(|id| id == "dev_b::auto_codex"))
            .expect("b group");
        assert_eq!(b_group.snapshot.total_balance_micro, Some(120_000_000));
        assert!(!b_group.member_ids.iter().any(|id| id == "dev_a::auto_codex"));
    }

    #[test]
    fn key_invalidation_fast_clock_replay_and_disabled_rows_behave_safely() {
        use crate::domain::PaygAccount;

        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let key_x = compute_account_key("deepseek_harness", &["sk-key-x"]).expect("key x");
        let key_y = compute_account_key("deepseek_harness", &["sk-key-y"]).expect("key y");

        // 1. Local user configures manual row with key_x (40 CNY at t - 20m); remote PC has key_x (35 CNY at t - 5m).
        db.upsert_payg_account(&PaygAccount {
            account_id: "manual_ds_1".to_string(),
            provider_id: "deepseek_harness".to_string(),
            account_name: "DeepSeek Primary".to_string(),
            enabled: true,
            manual_balance_micro_usd: None,
            balance_anchor_ms: None,
            monthly_budget_micro_usd: None,
            is_auto: false,
            updated_at_ms: t - 20 * MIN,
        })
        .expect("manual ds 1");
        db.apply_official_balance_payload(
            "deepseek_harness",
            "https://api.deepseek.com/user/balance",
            r#"{"balance_infos":[{"currency":"CNY","total_balance":"40.00"}]}"#,
            Some(&key_x),
            t - 20 * MIN,
        )
        .expect("apply key_x");
        push_with_payg(
            &db,
            "ok_pc",
            Vec::new(),
            vec![crate::domain::SyncPaygSnapshot {
                account_id: "auto_deepseek_harness".to_string(),
                provider_id: "deepseek_harness".to_string(),
                account_name: "DeepSeek 官方账户余额".to_string(),
                enabled: true,
                currency: Some("CNY".to_string()),
                total_balance_micro: Some(35_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 0,
                month_cost_micro_usd: 0,
                fetched_at_ms: Some(t - 5 * MIN),
                updated_at_ms: t - 5 * MIN,
                account_key: Some(key_x.clone()),
                device_scoped_spend: true,
                cycle_reset_ms: None,
            }],
            t - 5 * MIN,
        );
        assert_eq!(
            db.query_payg_accounts(t, 480).expect("merged x")[0].shared_devices,
            ["OK_PC"]
        );

        // User replaces key_x with key_y whose verification fails: invalidation must sever key_x immediately.
        db.invalidate_provider_balance_for_key_change("deepseek_harness", Some(&key_y), true)
            .expect("invalidate on key replacement");
        let after_replace = db.query_payg_accounts(t, 480).expect("after replace");
        assert_eq!(after_replace.len(), 1);
        assert!(after_replace[0].shared_devices.is_empty());
        assert!(after_replace[0].official_balance.is_none());
        assert_eq!(
            db.build_sync_envelope_v1(0, t).expect("export").payg_snapshots[0].account_key,
            None
        );

        // Two manual rows for the same provider must NOT both inherit one provider-level balance/key.
        db.apply_official_balance_payload(
            "deepseek_harness",
            "https://api.deepseek.com/user/balance",
            r#"{"balance_infos":[{"currency":"CNY","total_balance":"90.00"}]}"#,
            Some(&key_y),
            t - 4 * MIN,
        )
        .expect("apply key_y");
        db.upsert_payg_account(&PaygAccount {
            account_id: "manual_ds_2".to_string(),
            provider_id: "deepseek_harness".to_string(),
            account_name: "DeepSeek Secondary".to_string(),
            enabled: true,
            manual_balance_micro_usd: Some(15_000_000),
            balance_anchor_ms: Some(t - HOUR_MS),
            monthly_budget_micro_usd: None,
            is_auto: false,
            updated_at_ms: t - 3 * MIN,
        })
        .expect("manual ds 2");
        let two_manual = db.query_payg_accounts(t, 480).expect("two manual");
        assert_eq!(two_manual.len(), 2);
        assert!(two_manual.iter().all(|s| s.official_balance.is_none() && s.shared_devices.is_empty()));

        // 2. Fast-clock replay: `fast_mac` reports future `t + DAY_MS` (99 CNY) at `t - 20m` (clamped to `t - 20m`),
        //    so `ok_pc` (`t - 5m`, 35 CNY) wins. Re-pushing the UNCHANGED future reading from `fast_mac` at `t`
        //    must preserve `t - 20m` and NOT overtake `ok_pc`'s 35 CNY!
        let fast_snap = crate::domain::SyncPaygSnapshot {
            account_id: "auto_deepseek_harness".to_string(),
            provider_id: "deepseek_harness".to_string(),
            account_name: "DeepSeek 官方账户余额".to_string(),
            enabled: true,
            currency: Some("CNY".to_string()),
            total_balance_micro: Some(99_000_000),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            remaining_manual_balance_micro_usd: None,
            monthly_budget_micro_usd: None,
            today_cost_micro_usd: 0,
            month_cost_micro_usd: 0,
            fetched_at_ms: Some(t + DAY_MS),
            updated_at_ms: t - 20 * MIN,
            account_key: Some(key_x.clone()),
            device_scoped_spend: true,
            cycle_reset_ms: None,
        };
        push_with_payg(&db, "fast_mac", Vec::new(), vec![fast_snap.clone()], t - 20 * MIN);
        push_with_payg(
            &db,
            "fast_mac",
            Vec::new(),
            vec![crate::domain::SyncPaygSnapshot {
                updated_at_ms: t,
                ..fast_snap
            }],
            t,
        );
        let merged_after_replay = db
            .list_merged_remote_payg_snapshots(t, 480)
            .expect("merged after replay");
        let x_group = merged_after_replay
            .iter()
            .find(|m| m.snapshot.account_key.as_deref() == Some(key_x.as_str()) && m.snapshot.enabled)
            .expect("active key_x group");
        assert_eq!(x_group.snapshot.total_balance_micro, Some(35_000_000));
        assert_eq!(x_group.reported_by_device_id, "ok_pc");

        // 3. Disabled remote row (`enabled: false`) with fresher timestamp, custom name, and budget
        //    must NOT merge into active `key_x`, override balance/name/budget, or appear on widgets.
        push_with_payg(
            &db,
            "paused_mac",
            Vec::new(),
            vec![crate::domain::SyncPaygSnapshot {
                account_id: "manual_paused".to_string(),
                provider_id: "deepseek_harness".to_string(),
                account_name: "Paused Custom Name".to_string(),
                enabled: false,
                currency: Some("CNY".to_string()),
                total_balance_micro: Some(1_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: Some(999_000_000),
                today_cost_micro_usd: 0,
                month_cost_micro_usd: 0,
                fetched_at_ms: Some(t),
                updated_at_ms: t,
                account_key: Some(key_x.clone()),
                device_scoped_spend: true,
                cycle_reset_ms: None,
            }],
            t,
        );
        let merged_with_paused = db
            .list_merged_remote_payg_snapshots(t, 480)
            .expect("merged with paused");
        let active_x = merged_with_paused
            .iter()
            .find(|m| m.snapshot.enabled && m.snapshot.account_key.as_deref() == Some(key_x.as_str()))
            .expect("active key_x");
        assert_eq!(active_x.snapshot.total_balance_micro, Some(35_000_000));
        assert_ne!(active_x.snapshot.account_name, "Paused Custom Name");
        assert_eq!(active_x.snapshot.monthly_budget_micro_usd, None);
        assert!(!active_x.member_ids.iter().any(|m| m.starts_with("paused_mac::")));

        let widget = db.build_mobile_widget_snapshot(t, 480).expect("widget");
        assert!(widget.payg_accounts.iter().all(|w| w.enabled && w.account_name != "Paused Custom Name"));
    }

    #[test]
    fn unchanged_ordinary_credits_refresh_stays_merged_and_two_device_legacy_spend_never_doubles() {
        use chrono::TimeZone;
        use crate::domain::{compute_event_id, NormalizedUsageEvent};

        let db = Storage::open_in_memory().expect("db");
        let bucket = chrono::Utc
            .with_ymd_and_hms(2026, 12, 16, 8, 0, 0)
            .single()
            .expect("bucket")
            .timestamp_millis();
        let t = bucket + 15 * MIN;
        let reset = cycle_end(t, 3);

        // 1. Two successive ordinary unchanged Credits readings (`100` Credits at `t`, then `100` Credits
        //    again at `t + 60s` with `observed_at_ms = t + 60s`, received at `t + 61s`) must advance
        //    `fetched_at_ms` to `t + 60s` and stay merged as 1 row (never split by 5s coherence guard).
        let mut mac_w1 = snap("codex", "7d", 30.0, Some(reset));
        mac_w1.observed_at_ms = Some(t);
        let mut pc_w1 = snap("codex", "7d", 30.0, Some(reset));
        pc_w1.observed_at_ms = Some(t);
        push_with_payg(
            &db,
            "mac",
            vec![mac_w1],
            vec![codex_credits_snap(100_000_000, t, 0, 0, t)],
            t + 1_000,
        );
        push_with_payg(
            &db,
            "pc",
            vec![pc_w1],
            vec![codex_credits_snap(100_000_000, t, 0, 0, t)],
            t + 1_000,
        );

        let mut mac_w2 = snap("codex", "7d", 31.0, Some(reset));
        mac_w2.observed_at_ms = Some(t + 60_000);
        push_with_payg(
            &db,
            "mac",
            vec![mac_w2],
            vec![codex_credits_snap(100_000_000, t + 60_000, 0, 0, t + 60_000)],
            t + 61_000,
        );

        let merged = db
            .list_merged_remote_payg_snapshots(t + 61_000, 480)
            .expect("merged unchanged refresh");
        assert_eq!(merged.len(), 1, "unchanged ordinary refresh must stay merged");
        assert_eq!(merged[0].snapshot.device_display_name, "MAC + PC");
        assert_eq!(merged[0].snapshot.fetched_at_ms, Some(t + 60_000));
        assert_eq!(merged[0].reported_by_device_id, "mac");

        let widget = db
            .build_mobile_widget_snapshot(t + 61_000, 480)
            .expect("widget unchanged refresh");
        assert_eq!(widget.payg_accounts.len(), 1);

        // 2. Two-device legacy unscoped spend: local device A has $3.00 of Codex rollups (`gpt-5`:
        //    $1.25/1M input -> 2.4M input = $3.00), while remote B shares the same Codex cycle, has
        //    NO own rollups, and (on an old client, `device_scoped_spend: false`) exports the $3.00
        //    it synced from A, with zero foreign devices. Merged spend must stay $3.00, NOT $6.00!
        let db2 = Storage::open_in_memory().expect("db2");
        let local_id2 = db2.local_device().expect("local2").device_id;
        db2.ingest_events_with_cursor(
            &[NormalizedUsageEvent {
                event_id: compute_event_id("codex", "s-cx", "1", bucket + MIN),
                device_id: local_id2,
                provider_id: "codex".to_string(),
                session_id: "s-cx".to_string(),
                project_label: "proj".to_string(),
                model_id: "gpt-5".to_string(),
                timestamp_ms: bucket + MIN,
                input_tokens: 2_400_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                observable_only: false,
                duration_ms: None,
                ttft_ms: None,
                output_tps: None,
                estimated_cost_micro_usd: 3_000_000,
                cache_saved_micro_usd: 0,
            }],
            None,
            &[],
        )
        .expect("local $3 codex");
        observe(&db2, "codex", 35.0, reset, t, None);
        db2.upsert_provider_balance_if_newer(&ProviderBalanceSnapshot {
            provider_id: "codex".to_string(),
            currency: "CREDITS".to_string(),
            total_balance_micro: Some(100_000_000),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: t,
        })
        .expect("local codex bal");

        let mut legacy_b_snap = codex_credits_snap(100_000_000, t, 3_000_000, 3_000_000, t);
        legacy_b_snap.device_scoped_spend = false;
        push_with_payg(
            &db2,
            "old_b",
            vec![snap("codex", "7d", 35.0, Some(reset))],
            vec![legacy_b_snap],
            t,
        );

        let local_cx = db2.query_payg_accounts(t, 480).expect("local cx");
        assert_eq!(local_cx.len(), 1);
        assert_eq!(local_cx[0].today_cost_micro_usd, 3_000_000, "must not double-count legacy B");
        assert_eq!(local_cx[0].month_cost_micro_usd, 3_000_000);

        let merged_cx = db2.list_merged_remote_payg_snapshots(t, 480).expect("merged cx");
        assert_eq!(merged_cx.len(), 1);
        assert_eq!(merged_cx[0].snapshot.today_cost_micro_usd, 3_000_000);
        assert_eq!(merged_cx[0].snapshot.month_cost_micro_usd, 3_000_000);
    }

    #[test]
    fn switch_tombstone_upserts_when_absent_rejects_one_ms_older_and_accepts_same_instant() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset_x = cycle_end(t, 2);
        let reset_y = cycle_end(t, 5);

        // Rate limits for X then Y arrive BEFORE `provider_balances` has any row at all.
        observe(&db, "codex", 30.0, reset_x, t - 10_000, None);
        observe(&db, "codex", 10.0, reset_y, t, None);

        // Late/buffered X balance from 10s earlier OR 1ms earlier (`t - 1`) must both be rejected!
        for stale_ts in [t - 10_000, t - 1] {
            db.upsert_provider_balance_if_newer(&ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(766_760_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: stale_ts,
            })
            .expect("attempt stale insert");
            assert!(db.get_provider_balance("codex").expect("bal").is_none());
            assert!(db.query_payg_accounts(t, 480).expect("payg").is_empty());
        }

        // A legitimate Y balance reading from the exact same instant `t` IS accepted.
        db.upsert_provider_balance_if_newer(&ProviderBalanceSnapshot {
            provider_id: "codex".to_string(),
            currency: "CREDITS".to_string(),
            total_balance_micro: Some(250_000_000),
            granted_balance_micro: None,
            topped_up_balance_micro: None,
            daily_quota_used_micro: None,
            daily_quota_limit_micro: None,
            fetched_at_ms: t,
        })
        .expect("same-instant Y reading");
        assert_eq!(
            db.get_provider_balance("codex")
                .expect("bal")
                .and_then(|b| b.total_balance_micro),
            Some(250_000_000)
        );
    }

    #[test]
    fn fast_clock_codex_replay_stays_coherent_and_slow_pull_preserves_initial_live_clamp() {
        use crate::domain::SyncHourlyDelta;
        use crate::sync_mobile::{SyncPullItemV1, SyncPullResponseV1};

        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset = cycle_end(t, 3);

        // 1. Fast-clock Codex peer A sends `observed_at_ms = t + 60s` and `fetched_at_ms = t + 60s` at `t`,
        //    while peer B sends `t - 5s`. Replaying A's unchanged snapshot at `t + 10s` must preserve BOTH
        //    clamped timestamps at `t` so A's `observed_at_ms` does not advance to `t + 10s` and split the row.
        let mut fast_sub = snap("codex", "7d", 30.0, Some(reset));
        fast_sub.observed_at_ms = Some(t + 60_000);
        let fast_payg = codex_credits_snap(500_000_000, t + 60_000, 0, 0, t);

        let mut ok_sub = snap("codex", "7d", 31.0, Some(reset));
        ok_sub.observed_at_ms = Some(t - 5_000);
        let ok_payg = codex_credits_snap(480_000_000, t - 5_000, 0, 0, t - 5_000);

        push_with_payg(&db, "dev_b", vec![ok_sub], vec![ok_payg], t - 5_000);
        push_with_payg(
            &db,
            "fast_a",
            vec![fast_sub.clone()],
            vec![fast_payg.clone()],
            t,
        );
        // Unchanged replay of `fast_a` 10 seconds later:
        push_with_payg(
            &db,
            "fast_a",
            vec![fast_sub],
            vec![crate::domain::SyncPaygSnapshot {
                updated_at_ms: t + 10_000,
                ..fast_payg
            }],
            t + 10_000,
        );

        let merged_codex = db
            .list_merged_remote_payg_snapshots(t + 10_000, 480)
            .expect("merged codex after fast replay");
        assert_eq!(merged_codex.len(), 1, "fast-clock replay must not split Codex Credits");
        assert_eq!(merged_codex[0].member_ids.len(), 2);

        // 2. Slow pull after live envelope:
        //    - At `t`: receive A's live keyed balance `100 CNY` with future raw `fetched_at_ms = t + 60s` (clamped to `t`).
        //    - At `t + 5s`: receive B's keyed balance `80 CNY` with `fetched_at_ms = t + 5s` (B wins!).
        //    - At `t + 10s`: ingest an older stored A pull envelope (`generated_at_ms = t - 10s`) with historical rollups
        //      and no PAYG. Historical rollups must merge while A's live balance keeps its `t` clamp so B (80 CNY) STILL wins!
        let ds_key = compute_account_key("deepseek_harness", &["sk-live-shared"]).expect("key");
        let live_a = SyncEnvelopeV1 {
            schema_version: 1,
            device_id: "live_a".to_string(),
            device_display_name: "LIVE_A".to_string(),
            generated_at_ms: t,
            since_watermark_ms: 0,
            hourly_deltas: Vec::new(),
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: Vec::new(),
            payg_snapshots: vec![crate::domain::SyncPaygSnapshot {
                account_id: "auto_deepseek_harness".to_string(),
                provider_id: "deepseek_harness".to_string(),
                account_name: "DeepSeek".to_string(),
                enabled: true,
                currency: Some("CNY".to_string()),
                total_balance_micro: Some(100_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 0,
                month_cost_micro_usd: 0,
                fetched_at_ms: Some(t + 60_000),
                updated_at_ms: t,
                account_key: Some(ds_key.clone()),
                device_scoped_spend: true,
                cycle_reset_ms: None,
            }],
        };
        db.apply_live_envelope_v1(live_a, t)
            .expect("apply live a");

        push_with_payg(
            &db,
            "live_b",
            Vec::new(),
            vec![crate::domain::SyncPaygSnapshot {
                account_id: "auto_deepseek_harness".to_string(),
                provider_id: "deepseek_harness".to_string(),
                account_name: "DeepSeek".to_string(),
                enabled: true,
                currency: Some("CNY".to_string()),
                total_balance_micro: Some(80_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 0,
                month_cost_micro_usd: 0,
                fetched_at_ms: Some(t + 5_000),
                updated_at_ms: t + 5_000,
                account_key: Some(ds_key.clone()),
                device_scoped_spend: true,
                cycle_reset_ms: None,
            }],
            t + 5_000,
        );

        let bucket = t.div_euclid(HOUR_MS) * HOUR_MS;
        let older_stored_pull = SyncPullResponseV1 {
            ok: true,
            error: None,
            server_seq_ms: t - 10_000,
            next_since_ms: t - 10_000,
            has_more: false,
            items: vec![SyncPullItemV1 {
                mode: "plaintext".to_string(),
                seq_ms: t - 10_000,
                device_id: "live_a".to_string(),
                envelope: Some(SyncEnvelopeV1 {
                    schema_version: 1,
                    device_id: "live_a".to_string(),
                    device_display_name: "LIVE_A".to_string(),
                    generated_at_ms: t - 10_000,
                    since_watermark_ms: 0,
                    hourly_deltas: vec![SyncHourlyDelta {
                        provider_id: "deepseek_harness".to_string(),
                        model_id: "deepseek-chat".to_string(),
                        bucket_start_ms: bucket,
                        request_count: 4,
                        observable_step_count: 0,
                        input_tokens: 10_000,
                        output_tokens: 2_000,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        reasoning_tokens: 0,
                        estimated_cost_micro_usd: 3_640,
                        cache_saved_micro_usd: 0,
                        total_duration_ms: 1_000,
                        tps_sample_count: 1,
                        tps_sum: 30.0,
                        max_output_tps: 30.0,
                        updated_at_ms: t - 10_000,
                    }],
                    deleted_hourly_buckets: Vec::new(),
                    replace_all_rollups: false,
                    subscription_snapshots: Vec::new(),
                    payg_snapshots: Vec::new(),
                }),
                encrypted_envelope: None,
            }],
        };
        let pull_json = serde_json::to_string(&older_stored_pull).expect("serialize pull");
        let pull_report = db
            .ingest_sync_pull_payload(&pull_json, None, t + 10_000)
            .expect("ingest slow pull");
        assert_eq!(pull_report.hourly_buckets_applied, 1, "historical rollups still merge");

        let merged_ds = db
            .list_merged_remote_payg_snapshots(t + 10_000, 480)
            .expect("merged ds after slow pull");
        let ds_group = merged_ds
            .iter()
            .find(|m| m.snapshot.account_key.as_deref() == Some(ds_key.as_str()))
            .expect("ds group");
        assert_eq!(
            ds_group.snapshot.total_balance_micro,
            Some(80_000_000),
            "slow pull must not reclamp live_a to t + 10s above live_b's fresher 80 CNY"
        );
        assert_eq!(ds_group.reported_by_device_id, "live_b");
    }

    #[test]
    fn proven_same_cycle_credits_stay_merged_across_window_only_updates_after_5s() {
        let (db_a, t) = (Storage::open_in_memory().expect("db a"), now());
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let reset = cycle_end(t, 3);

        // Device A records 120 Credits + weekly `reset` at `t`, then records a window-only update
        // with the exact same `reset` and NO credits object 10 seconds later (`t + 10s`).
        observe(&db_a, "codex", 30.0, reset, t, None);
        db_a.upsert_provider_balance_for_cycle_if_newer(
            &ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(120_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: t,
            },
            Some(reset),
        )
        .expect("record 120 with cycle");
        observe(&db_a, "codex", 32.0, reset, t + 10_000, None);

        // Exported SyncEnvelopeV1 from A must carry `cycle_reset_ms = Some(reset)` alongside `t + 10s` window.
        let mut env_a = db_a
            .build_sync_envelope_v1(0, t + 10_000)
            .expect("export a");
        env_a.device_id = "dev_a".to_string();
        env_a.device_display_name = "DEV_A".to_string();
        assert_eq!(env_a.payg_snapshots.len(), 1);
        assert_eq!(env_a.payg_snapshots[0].cycle_reset_ms, Some(reset));

        // Peer B shares `reset` and reported a fresher 115 Credits reading at `t + 5s`.
        let mut sub_b = snap("codex", "7d", 31.0, Some(reset));
        sub_b.observed_at_ms = Some(t + 5_000);
        let mut payg_b = codex_credits_snap(115_000_000, t + 5_000, 0, 0, t + 5_000);
        payg_b.cycle_reset_ms = Some(reset);

        // 1) Desktop A must still merge with B and borrow B's fresher 115 Credits reading despite A's `t + 10s` window!
        push_with_payg(&db_a, "dev_b", vec![sub_b.clone()], vec![payg_b.clone()], t + 5_000);
        let local_a = db_a.query_payg_accounts(t + 10_000, 480).expect("local a");
        assert_eq!(local_a.len(), 1);
        assert_eq!(local_a[0].shared_devices, ["DEV_B"]);
        assert_eq!(
            local_a[0]
                .official_balance
                .as_ref()
                .and_then(|b| b.total_balance_micro),
            Some(115_000_000)
        );

        // 2) Remote viewer (iOS / widget) receiving A's envelope and B's envelope must show ONE merged row (115 Credits)!
        db_viewer
            .apply_remote_sync_envelope_v1(&env_a, t + 10_000)
            .expect("apply a");
        push_with_payg(&db_viewer, "dev_b", vec![sub_b], vec![payg_b], t + 5_000);
        let viewer_merged = db_viewer
            .list_merged_remote_payg_snapshots(t + 10_000, 480)
            .expect("viewer merged");
        assert_eq!(viewer_merged.len(), 1, "proven same-cycle Credits must not split after 5s");
        assert_eq!(viewer_merged[0].snapshot.total_balance_micro, Some(115_000_000));
        let viewer_widget = db_viewer
            .build_mobile_widget_snapshot(t + 10_000, 480)
            .expect("viewer widget");
        assert_eq!(viewer_widget.payg_accounts.len(), 1);
    }

    #[test]
    fn expired_old_account_credits_cannot_resurrect_after_switch_while_natural_rollover_keeps_balance() {
        let db_a = Storage::open_in_memory().expect("db a");
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 5 * MIN;
        let reset_x = t + HOUR_MS + 13 * MIN + 9_000;
        let reset_y = cycle_end(t, 3);

        // 1. Device A logs account X (766.76 Credits, reset t + 1h13m) at `t`,
        //    switches to account Y window-only at `t + 1m`, then repeats Y's window at `t + 2h`
        //    (after `reset_x` has expired).
        observe(&db_a, "codex", 45.0, reset_x, t, None);
        db_a.upsert_provider_balance_for_cycle_if_newer(
            &ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(766_760_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: t,
            },
            Some(reset_x),
        )
        .expect("log x at t");
        observe(&db_a, "codex", 12.0, reset_y, t + MIN, None);
        assert!(db_a.get_provider_balance("codex").expect("purged on switch").is_none());

        let t_after_x_expiry = t + 2 * HOUR_MS;
        observe(&db_a, "codex", 18.0, reset_y, t_after_x_expiry, None);

        // Rescanning old X file at `t + 2h` must NOT reinsert X's expired 766.76 Credits!
        db_a.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "secondary".to_string(),
            used_percent: 45.0,
            window_minutes: Some(10_080),
            resets_at_ms: Some(reset_x),
            observed_at_ms: t,
            source: Some("local_log".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("rescan x window");
        db_a.upsert_provider_balance_for_cycle_if_newer(
            &ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(766_760_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: t,
            },
            Some(reset_x),
        )
        .expect("rescan x balance");
        assert!(
            db_a.get_provider_balance("codex").expect("still none").is_none(),
            "expired X Credits must not resurrect after detected X -> Y switch"
        );

        // Even if an older/un-upgraded remote sender exports X's expired non-matching `cycle_reset_ms`
        // alongside Y's `t + 2h` window, grouping must NOT bypass coherence and steal Y's group from B!
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let mut sub_a = snap("codex", "7d", 18.0, Some(reset_y));
        sub_a.observed_at_ms = Some(t_after_x_expiry);
        let mut bogus_payg_a = codex_credits_snap(766_760_000, t, 0, 0, t_after_x_expiry);
        bogus_payg_a.cycle_reset_ms = Some(reset_x);
        push_with_payg(&db_viewer, "dev_a", vec![sub_a], vec![bogus_payg_a], t_after_x_expiry);

        let mut sub_b = snap("codex", "7d", 15.0, Some(reset_y));
        sub_b.observed_at_ms = Some(t - MIN);
        let mut payg_b = codex_credits_snap(120_000_000, t - MIN, 0, 0, t - MIN);
        payg_b.cycle_reset_ms = Some(reset_y);
        push_with_payg(&db_viewer, "dev_b", vec![sub_b], vec![payg_b], t - MIN);

        let merged_payg = db_viewer
            .list_merged_remote_payg_snapshots(t_after_x_expiry, 480)
            .expect("viewer merged");
        let b_group = merged_payg
            .iter()
            .find(|g| g.devices.iter().any(|d| d.device_id == "dev_b"))
            .expect("dev_b group");
        assert_eq!(
            b_group.snapshot.total_balance_micro,
            Some(120_000_000),
            "expired non-matching X cycle must never win Y's group over B's 120 Credits"
        );

        // 2. Control: on a single account Y with NO switch, natural rollover from Cycle 1 (`t + 1h13m`)
        //    to Cycle 2 (`t + 2h + 7d`) via a window-only update preserves Y's 120 Credits!
        let db_same = Storage::open_in_memory().expect("db same");
        observe(&db_same, "codex", 80.0, reset_x, t, None);
        db_same
            .upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(120_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t,
                },
                Some(reset_x),
            )
            .expect("y cycle 1 credits");
        let next_cycle_reset = cycle_end(t_after_x_expiry, 7);
        observe(&db_same, "codex", 2.0, next_cycle_reset, t_after_x_expiry, None);
        assert_eq!(
            db_same
                .get_provider_balance("codex")
                .expect("natural rollover balance")
                .and_then(|b| b.total_balance_micro),
            Some(120_000_000),
            "natural single-account weekly cycle rollover must keep existing Credits"
        );
    }

    #[test]
    fn antigravity_dual_pool_weekly_windows_coexist_without_false_alias_pruning() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset_3p = cycle_end(t, 2);
        let reset_gemini = cycle_end(t, 5);
        db.upsert_observed_rate_limits(&[
            ObservedRateLimitWindow {
                provider_id: "antigravity".to_string(),
                window_name: "3p-weekly".to_string(),
                used_percent: 25.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_3p),
                observed_at_ms: t,
                source: Some("official_cli".to_string()),
                plan_hint: Some("pro".to_string()),
                account_key: None,
            },
            ObservedRateLimitWindow {
                provider_id: "antigravity".to_string(),
                window_name: "gemini-weekly".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_gemini),
                observed_at_ms: t + 1_000,
                source: Some("official_cli".to_string()),
                plan_hint: Some("pro".to_string()),
                account_key: None,
            },
        ])
        .expect("upsert dual pools");
        let names: BTreeSet<String> = db
            .list_observed_rate_limits()
            .expect("list")
            .into_iter()
            .filter(|w| w.provider_id == "antigravity")
            .map(|w| w.window_name)
            .collect();
        assert!(names.contains("3p-weekly"));
        assert!(names.contains("gemini-weekly"));
    }

    #[test]
    fn delayed_pull_breaks_contradicted_inferred_link_while_consecutive_rollover_keeps_it() {
        let db = Storage::open_in_memory().expect("db");
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 5 * MIN;
        let reset_x = t + HOUR_MS + 13 * MIN + 9_000;
        let reset_y = cycle_end(t, 3);

        // 1. At `t`, viewer sees A and B sharing account X (`reset_x`, 766.76 Credits).
        let mut sub_a_x = snap("codex", "7d", 40.0, Some(reset_x));
        sub_a_x.observed_at_ms = Some(t);
        let mut payg_a_x = codex_credits_snap(766_760_000, t, 1_000_000, 1_000_000, t);
        payg_a_x.cycle_reset_ms = Some(reset_x);

        let mut sub_b_x = snap("codex", "7d", 40.0, Some(reset_x));
        sub_b_x.observed_at_ms = Some(t);
        let mut payg_b_x = codex_credits_snap(766_760_000, t, 2_000_000, 2_000_000, t);
        payg_b_x.cycle_reset_ms = Some(reset_x);

        push_with_payg(&db, "dev_a", vec![sub_a_x], vec![payg_a_x], t);
        push_with_payg(&db, "dev_b", vec![sub_b_x], vec![payg_b_x], t);
        assert_eq!(
            db.list_merged_remote_payg_snapshots(t, 480)
                .expect("initial merged")
                .len(),
            1
        );

        // 2. B goes offline; A switches to account Y at `t + 1m` (120 Credits, `reset_y`),
        //    and the viewer only pulls A's update at `t + 2h` (after `reset_x` expired!).
        let t_pull = t + 2 * HOUR_MS;
        let mut sub_a_y = snap("codex", "7d", 12.0, Some(reset_y));
        sub_a_y.observed_at_ms = Some(t + MIN);
        let mut payg_a_y = codex_credits_snap(120_000_000, t + MIN, 3_000_000, 3_000_000, t + MIN);
        payg_a_y.cycle_reset_ms = Some(reset_y);
        push_with_payg(&db, "dev_a", vec![sub_a_y], vec![payg_a_y], t_pull);

        let rows = db
            .list_merged_remote_payg_snapshots(t_pull, 480)
            .expect("merged after delayed pull");
        assert_eq!(
            rows.len(),
            2,
            "overlapping contradictory spans must break the old A/B link even on a delayed pull"
        );
        let row_a = rows
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "dev_a")
            .expect("dev_a row");
        assert_eq!(row_a.snapshot.total_balance_micro, Some(120_000_000));
        assert_eq!(row_a.snapshot.today_cost_micro_usd, 3_000_000);
        let row_b = rows
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "dev_b")
            .expect("dev_b row");
        assert_eq!(row_b.snapshot.total_balance_micro, Some(766_760_000));
        assert_eq!(row_b.snapshot.today_cost_micro_usd, 2_000_000);

        // 3. Control: genuinely consecutive weekly cycles on the same account DO preserve the link.
        let db_consec = Storage::open_in_memory().expect("db consec");
        let mut s_a1 = snap("codex", "7d", 85.0, Some(reset_x));
        s_a1.observed_at_ms = Some(t);
        let mut s_b1 = snap("codex", "7d", 85.0, Some(reset_x));
        s_b1.observed_at_ms = Some(t);
        push(&db_consec, "dev_a", vec![s_a1], t);
        push(&db_consec, "dev_b", vec![s_b1], t);
        assert_eq!(merged(&db_consec, t).len(), 1);

        let reset_x2 = t_pull + 7 * DAY_MS + 11_000;
        let mut s_a2 = snap("codex", "7d", 4.0, Some(reset_x2));
        s_a2.observed_at_ms = Some(t_pull);
        push(&db_consec, "dev_a", vec![s_a2], t_pull);
        assert_eq!(
            merged(&db_consec, t_pull).len(),
            1,
            "genuinely consecutive cycles must retain their remembered link"
        );
    }

    #[test]
    fn reverse_scan_switch_preserves_valid_credits_across_next_natural_rollover() {
        let (db, t) = (Storage::open_in_memory().expect("db"), now());
        let reset_x = cycle_end(t, 1);
        let reset_y1 = cycle_end(t, 3);

        // Ingest Y 120 Credits at `t`, then matching Y window-only at `t + 2s`.
        observe(&db, "codex", 20.0, reset_y1, t, None);
        db.upsert_provider_balance_for_cycle_if_newer(
            &ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(120_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: t,
            },
            Some(reset_y1),
        )
        .expect("y 120 at t");
        observe(&db, "codex", 22.0, reset_y1, t + 2_000, None);

        // Reverse-scan an overlapping X window at `t + 1s` (sets `switched_at_ms = t + 2s`).
        db.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "secondary".to_string(),
            used_percent: 55.0,
            window_minutes: Some(10_080),
            resets_at_ms: Some(reset_x),
            observed_at_ms: t + 1_000,
            source: Some("local_log".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("reverse scan x at t+1s");
        assert_eq!(
            db.query_payg_accounts(t + 2_000, 480).expect("payg before rollover")[0]
                .official_balance
                .as_ref()
                .and_then(|b| b.total_balance_micro),
            Some(120_000_000)
        );

        // After `reset_y1` expires, Y first reports 0% placeholder WITH a fresh 110 Credits reading
        // in its own flush, and then >0% in the next non-overlapping weekly cycle without Credits.
        let later_zero = reset_y1 + 10 * MIN;
        observe(&db, "codex", 0.0, later_zero + 7 * DAY_MS, later_zero, None);
        db.upsert_provider_balance_for_cycle_if_newer(
            &ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(110_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: later_zero,
            },
            None,
        )
        .expect("fresh 110 credits at 0% rollover");
        assert_eq!(
            db.build_sync_envelope_v1(0, later_zero)
                .expect("export during 0% rollover")
                .payg_snapshots[0]
                .total_balance_micro,
            Some(110_000_000)
        );

        let later_active = later_zero + MIN;
        let reset_y2 = later_active + 7 * DAY_MS;
        observe(&db, "codex", 3.0, reset_y2, later_active, None);

        let payg_after = db
            .query_payg_accounts(later_active, 480)
            .expect("payg after natural rollover");
        assert_eq!(payg_after.len(), 1);
        assert_eq!(
            payg_after[0]
                .official_balance
                .as_ref()
                .and_then(|b| b.total_balance_micro),
            Some(110_000_000),
            "fresh 0%-rollover Y Credits must adopt the next weekly cycle across separate flushes"
        );
        let env_after = db
            .build_sync_envelope_v1(0, later_active)
            .expect("export after natural rollover");
        assert_eq!(env_after.payg_snapshots.len(), 1);
        assert_eq!(env_after.payg_snapshots[0].total_balance_micro, Some(110_000_000));
        assert_eq!(env_after.payg_snapshots[0].cycle_reset_ms, Some(reset_y2));
    }

    #[test]
    fn replaying_old_active_account_cannot_undo_switch_to_untouched_zero_account() {
        let t = now();
        let reset_x = cycle_end(t, 2);
        let zero_reset_y = t + 2_000 + 7 * DAY_MS;

        for forward_then_replay in [true, false] {
            let db = Storage::open_in_memory().expect("db");
            if forward_then_replay {
                observe(&db, "codex", 40.0, reset_x, t, None);
                db.upsert_provider_balance_for_cycle_if_newer(
                    &ProviderBalanceSnapshot {
                        provider_id: "codex".to_string(),
                        currency: "CREDITS".to_string(),
                        total_balance_micro: Some(766_760_000),
                        granted_balance_micro: None,
                        topped_up_balance_micro: None,
                        daily_quota_used_micro: None,
                        daily_quota_limit_micro: None,
                        fetched_at_ms: t,
                    },
                    Some(reset_x),
                )
                .expect("x 766.76 at t");
            }

            // Switch to untouched Y (0% with distinct future reset + 120 Credits untagged) at `t + 2s`,
            // followed by a second moving 0% window at `t + 60s` without Credits.
            db.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 0.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(zero_reset_y),
                observed_at_ms: t + 2_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("y 0% at t+2s");
            assert!(db.get_provider_balance("codex").expect("purged").is_none());
            db.upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(120_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t + 2_000,
                },
                None,
            )
            .expect("y 120 untagged at t+2s");
            db.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 0.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(zero_reset_y + 58_000),
                observed_at_ms: t + 60_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("y second 0% at t+60s");

            // Replay / reverse-scan old X file (`40%` + `766.76` at `t`).
            db.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("replay x window at t");
            db.upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(766_760_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t,
                },
                Some(reset_x),
            )
            .expect("replay x balance at t");

            assert_eq!(
                db.get_provider_balance("codex")
                    .expect("y 120 retained")
                    .and_then(|b| b.total_balance_micro),
                Some(120_000_000),
                "forward_then_replay={forward_then_replay}: stale X rescan must not purge Y's 120 Credits after second 0% update"
            );
            let exported = db
                .build_sync_envelope_v1(0, t + 61_000)
                .expect("export")
                .payg_snapshots;
            assert_eq!(
                exported.len(),
                1,
                "forward_then_replay={forward_then_replay}: Y's 120 Credits must still export"
            );
            assert_eq!(exported[0].total_balance_micro, Some(120_000_000));
        }
    }

    #[test]
    fn mid_cycle_active_to_zero_switch_breaks_legacy_peer_link_while_natural_rollover_keeps_it() {
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 5 * MIN;
        let reset_x = t + HOUR_MS + 17 * MIN + 31_000;

        // 1. Link A + B at 40% (`reset_x`), with BOTH A and B omitting `cycle_reset_ms`
        //    (legacy Worker / pre-v25 payload).
        let mut sub_x = snap("codex", "7d", 40.0, Some(reset_x));
        sub_x.observed_at_ms = Some(t);
        let payg_a_x = codex_credits_snap(766_760_000, t, 1_000_000, 1_000_000, t);
        let payg_b_x = codex_credits_snap(766_760_000, t, 2_000_000, 2_000_000, t);
        push_with_payg(&db_viewer, "dev_a", vec![sub_x.clone()], vec![payg_a_x], t);
        push_with_payg(&db_viewer, "dev_b", vec![sub_x.clone()], vec![payg_b_x.clone()], t);
        assert_eq!(
            db_viewer
                .list_merged_remote_payg_snapshots(t, 480)
                .expect("initially linked")
                .len(),
            1
        );

        // 1b. At `t + 10s`, A sends an incomplete 41% reading (`resets_at_ms = None`) with a
        //     freshly fetched untagged PAYG balance (`cycle_reset_ms = None`). Viewer retains X's
        //     `last_reliable_reset_ms` on the remote window row and keeps the A + B link.
        let mut sub_a_null = snap("codex", "7d", 41.0, None);
        sub_a_null.observed_at_ms = Some(t + 10_000);
        let payg_a_x_untagged =
            codex_credits_snap(760_000_000, t + 10_000, 1_000_000, 1_000_000, t + 10_000);
        push_with_payg(
            &db_viewer,
            "dev_a",
            vec![sub_a_null],
            vec![payg_a_x_untagged],
            t + 10_000,
        );
        assert_eq!(
            db_viewer
                .list_merged_remote_payg_snapshots(t + 10_000, 480)
                .expect("still linked via retained window reset")
                .len(),
            1
        );

        // 2. While `reset_x` is still running (`t + 1m < reset_x`), A switches to untouched Y (`0%`,
        //    `t + 1m + 7d` reset, 120 Credits with NO `cycle_reset_ms`). Retained `last_reliable_reset_ms`
        //    proves X was still running and breaks the old A + B link even without PAYG cycle tags!
        let mut sub_a_zero_y = snap("codex", "7d", 0.0, Some(t + MIN + 7 * DAY_MS));
        sub_a_zero_y.observed_at_ms = Some(t + MIN);
        let payg_a_zero_y = codex_credits_snap(120_000_000, t + MIN, 3_000_000, 3_000_000, t + MIN);
        push_with_payg(&db_viewer, "dev_a", vec![sub_a_zero_y], vec![payg_a_zero_y], t + MIN);

        let rows = db_viewer
            .list_merged_remote_payg_snapshots(t + MIN, 480)
            .expect("split after active->zero switch");
        assert_eq!(rows.len(), 2, "mid-cycle active->zero switch must break legacy peer link");
        let row_a = rows
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "dev_a")
            .expect("dev_a");
        assert_eq!(row_a.snapshot.total_balance_micro, Some(120_000_000));
        assert_eq!(row_a.snapshot.today_cost_micro_usd, 3_000_000);
        let row_b = rows
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "dev_b")
            .expect("dev_b");
        assert_eq!(row_b.snapshot.total_balance_micro, Some(766_760_000));
        assert_eq!(row_b.snapshot.today_cost_micro_usd, 2_000_000);

        // 3. Control: natural rollover to `0%` AFTER `reset_x` expires (`t_after > reset_x`) retains the link.
        let db_roll = Storage::open_in_memory().expect("db roll");
        push_with_payg(&db_roll, "dev_a", vec![sub_x.clone()], vec![payg_b_x.clone()], t);
        push_with_payg(&db_roll, "dev_b", vec![sub_x], vec![payg_b_x], t);
        let t_after = reset_x + 10 * MIN;
        let mut sub_a_roll_zero = snap("codex", "7d", 0.0, Some(t_after + 7 * DAY_MS));
        sub_a_roll_zero.observed_at_ms = Some(t_after);
        let payg_a_roll = codex_credits_snap(750_000_000, t_after, 500_000, 500_000, t_after);
        push_with_payg(&db_roll, "dev_a", vec![sub_a_roll_zero], vec![payg_a_roll], t_after);
        assert_eq!(
            db_roll
                .list_merged_remote_payg_snapshots(t_after, 480)
                .expect("natural 0% rollover stays linked")
                .len(),
            1
        );
    }

    #[test]
    fn usage_samples_never_leak_fake_reset_into_incomplete_observed_window_export() {
        use crate::domain::{compute_event_id, NormalizedUsageEvent};

        let (db_a, t) = (Storage::open_in_memory().expect("db a"), now());
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let reset_shared = cycle_end(t, 3);

        // Seed A with a positive-cost Codex usage event at `t - 1h` so `samples` is non-empty!
        let dev_a_local = db_a.local_device().expect("dev a").device_id;
        db_a.ingest_events_with_cursor(
            &[NormalizedUsageEvent {
                event_id: compute_event_id("codex", "s-1", "gpt-5.3-codex", t - HOUR_MS),
                device_id: dev_a_local,
                provider_id: "codex".to_string(),
                session_id: "s-1".to_string(),
                project_label: "proj".to_string(),
                model_id: "gpt-5.3-codex".to_string(),
                timestamp_ms: t - HOUR_MS,
                input_tokens: 100_000,
                output_tokens: 20_000,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                observable_only: false,
                duration_ms: Some(1_000),
                ttft_ms: None,
                output_tps: Some(40.0),
                estimated_cost_micro_usd: 500_000,
                cache_saved_micro_usd: 0,
            }],
            None,
            &[],
        )
        .expect("ingest codex event");

        // A observes `reset_shared` + 120 Credits at `t`, then an incomplete `local_log` window
        // missing `resets_at_ms` at `t + 1s`.
        db_a.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "secondary".to_string(),
            used_percent: 25.0,
            window_minutes: Some(10_080),
            resets_at_ms: Some(reset_shared),
            observed_at_ms: t,
            source: Some("local_log".to_string()),
            plan_hint: Some("plus".to_string()),
            account_key: None,
        }])
        .expect("a observes shared reset");
        db_a.upsert_provider_balance_for_cycle_if_newer(
            &ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(120_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: t,
            },
            Some(reset_shared),
        )
        .expect("a stores 120");
        db_a.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "secondary".to_string(),
            used_percent: 26.0,
            window_minutes: Some(10_080),
            resets_at_ms: None,
            observed_at_ms: t + 1_000,
            source: Some("local_log".to_string()),
            plan_hint: Some("plus".to_string()),
            account_key: None,
        }])
        .expect("a observes incomplete window");

        let mut env_a = db_a
            .build_sync_envelope_v1(0, t + 1_000)
            .expect("build a envelope");
        env_a.device_id = "dev_a".to_string();
        env_a.device_display_name = "DEV_A".to_string();
        assert_eq!(
            env_a.subscription_snapshots[0].resets_at_ms, None,
            "sync export must preserve NULL reset instead of leaking oldest_sample + 7d"
        );
        assert_eq!(env_a.payg_snapshots[0].cycle_reset_ms, Some(reset_shared));

        // Peer B reports the same `reset_shared` and 118 Credits: viewer must merge A + B into ONE row!
        let mut sub_b = snap("codex", "7d", 27.0, Some(reset_shared));
        sub_b.observed_at_ms = Some(t + 2_000);
        let mut payg_b = codex_credits_snap(118_000_000, t + 2_000, 0, 0, t + 2_000);
        payg_b.cycle_reset_ms = Some(reset_shared);

        db_viewer
            .apply_remote_sync_envelope_v1(&env_a, t + 1_000)
            .expect("apply a");
        push_with_payg(&db_viewer, "dev_b", vec![sub_b], vec![payg_b], t + 2_000);

        let merged_subs = merged(&db_viewer, t + 2_000);
        assert_eq!(merged_subs.len(), 1, "A and B must stay merged as one subscription account");
        let merged_payg = db_viewer
            .list_merged_remote_payg_snapshots(t + 2_000, 480)
            .expect("viewer merged payg");
        assert_eq!(merged_payg.len(), 1, "A and B must stay merged as one Credits account");
        assert_eq!(merged_payg[0].snapshot.total_balance_micro, Some(118_000_000));
    }

    #[test]
    fn adopting_cycle_tag_preserves_first_fast_clock_clamp_so_fresher_peer_balance_wins() {
        let (db_a, db_viewer) = (
            Storage::open_in_memory().expect("db a"),
            Storage::open_in_memory().expect("db viewer"),
        );
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 11 * MIN;
        let reset_r = t + 5_000 + 7 * DAY_MS;

        // 1. At `t`, fast-clock A (+60s skew) reports `0%` and 120 Credits (`raw_fetched = t + 60s`),
        //    which the viewer clamps to `t`.
        observe(&db_a, "codex", 0.0, t + 60_000 + 7 * DAY_MS, t + 60_000, None);
        db_a.upsert_provider_balance_for_cycle_if_newer(
            &ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(120_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: t + 60_000,
            },
            None,
        )
        .expect("a 0% 120 at t+60s");
        let mut env_a1 = db_a.build_sync_envelope_v1(0, t + 60_000).expect("env a1");
        env_a1.device_id = "fast_a".to_string();
        env_a1.device_display_name = "FAST_A".to_string();
        assert_eq!(env_a1.payg_snapshots[0].cycle_reset_ms, None);
        db_viewer
            .apply_remote_sync_envelope_v1(&env_a1, t)
            .expect("viewer receives a1 at t");

        // 2. At `t + 5s`, B starts the shared cycle `reset_r` and reports 110 Credits (`fetched = t + 5s`).
        let mut sub_b = snap("codex", "7d", 2.0, Some(reset_r));
        sub_b.observed_at_ms = Some(t + 5_000);
        let mut payg_b = codex_credits_snap(110_000_000, t + 5_000, 0, 0, t + 5_000);
        payg_b.cycle_reset_ms = Some(reset_r);
        push_with_payg(&db_viewer, "dev_b", vec![sub_b], vec![payg_b], t + 5_000);

        // 3. At `t + 10s`, fast-clock A observes `reset_r` on a window-only line (`raw_obs = t + 70s`),
        //    adopting `Some(reset_r)` onto its unchanged `t + 60s` 120 Credits reading, and syncs!
        observe(&db_a, "codex", 3.0, reset_r, t + 70_000, None);
        let mut env_a2 = db_a.build_sync_envelope_v1(0, t + 70_000).expect("env a2");
        env_a2.device_id = "fast_a".to_string();
        env_a2.device_display_name = "FAST_A".to_string();
        assert_eq!(env_a2.payg_snapshots[0].cycle_reset_ms, Some(reset_r));
        assert_eq!(env_a2.payg_snapshots[0].fetched_at_ms, Some(t + 60_000));
        db_viewer
            .apply_remote_sync_envelope_v1(&env_a2, t + 10_000)
            .expect("viewer receives a2 at t+10s");

        let rows = db_viewer
            .list_merged_remote_payg_snapshots(t + 10_000, 480)
            .expect("merged after tag adoption");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].snapshot.total_balance_micro,
            Some(110_000_000),
            "tag adoption on an unchanged fast-clock reading must preserve its initial clamp `t` so B's `t + 5s` 110 wins"
        );
        assert_eq!(rows[0].reported_by_device_id, "dev_b");
    }

    #[test]
    fn incomplete_null_reset_subscription_snapshot_with_new_payg_cycle_breaks_old_viewer_link() {
        let (db_a, t) = (Storage::open_in_memory().expect("db a"), now());
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let reset_x = cycle_end(t, 1);
        let reset_y = cycle_end(t, 4);

        // 1. Link A + B on account X (`reset_x`, 766.76 Credits) on the viewer.
        let mut sub_x = snap("codex", "7d", 40.0, Some(reset_x));
        sub_x.observed_at_ms = Some(t);
        let mut payg_a_x = codex_credits_snap(766_760_000, t, 1_000_000, 1_000_000, t);
        payg_a_x.cycle_reset_ms = Some(reset_x);
        let mut payg_b_x = codex_credits_snap(766_760_000, t, 2_000_000, 2_000_000, t);
        payg_b_x.cycle_reset_ms = Some(reset_x);
        push_with_payg(&db_viewer, "dev_a", vec![sub_x.clone()], vec![payg_a_x], t);
        push_with_payg(&db_viewer, "dev_b", vec![sub_x], vec![payg_b_x], t);
        assert_eq!(
            db_viewer
                .list_merged_remote_payg_snapshots(t, 480)
                .expect("linked")
                .len(),
            1
        );

        // 2. Before A syncs again, A observes Y (`reset_y`, 120 Credits) at `t + 1s`, followed by
        //    an incomplete Y window-only update with `resets_at_ms: None` at `t + 2s` (no samples).
        db_a.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "secondary".to_string(),
            used_percent: 12.0,
            window_minutes: Some(10_080),
            resets_at_ms: Some(reset_y),
            observed_at_ms: t + 1_000,
            source: Some("local_log".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("a observes y at t+1s");
        db_a.upsert_provider_balance_for_cycle_if_newer(
            &ProviderBalanceSnapshot {
                provider_id: "codex".to_string(),
                currency: "CREDITS".to_string(),
                total_balance_micro: Some(120_000_000),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                daily_quota_used_micro: None,
                daily_quota_limit_micro: None,
                fetched_at_ms: t + 1_000,
            },
            Some(reset_y),
        )
        .expect("a stores y 120");
        db_a.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
            provider_id: "codex".to_string(),
            window_name: "secondary".to_string(),
            used_percent: 14.0,
            window_minutes: Some(10_080),
            resets_at_ms: None,
            observed_at_ms: t + 2_000,
            source: Some("local_log".to_string()),
            plan_hint: None,
            account_key: None,
        }])
        .expect("a observes incomplete y window at t+2s");

        let mut env_a = db_a
            .build_sync_envelope_v1(0, t + 2_000)
            .expect("build a envelope");
        env_a.device_id = "dev_a".to_string();
        env_a.device_display_name = "DEV_A".to_string();
        assert_eq!(env_a.subscription_snapshots[0].resets_at_ms, None);
        assert_eq!(env_a.payg_snapshots[0].cycle_reset_ms, Some(reset_y));
        env_a.payg_snapshots[0].today_cost_micro_usd = 3_000_000;
        env_a.payg_snapshots[0].month_cost_micro_usd = 3_000_000;

        db_viewer
            .apply_remote_sync_envelope_v1(&env_a, t + 2_000)
            .expect("viewer applies a");

        // Both subscriptions and PAYG rows must now separate A (Y, 120 Credits) from B (X, 766.76 Credits)!
        assert_eq!(merged(&db_viewer, t + 2_000).len(), 2);
        let payg_rows = db_viewer
            .list_merged_remote_payg_snapshots(t + 2_000, 480)
            .expect("viewer payg after incomplete y");
        assert_eq!(payg_rows.len(), 2, "incomplete subscription with conflicting PAYG cycle must split");
        let row_a = payg_rows
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "dev_a")
            .expect("dev_a row");
        assert_eq!(row_a.snapshot.total_balance_micro, Some(120_000_000));
        assert_eq!(row_a.snapshot.today_cost_micro_usd, 3_000_000);
        let row_b = payg_rows
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "dev_b")
            .expect("dev_b row");
        assert_eq!(row_b.snapshot.total_balance_micro, Some(766_760_000));
        assert_eq!(row_b.snapshot.today_cost_micro_usd, 2_000_000);
    }

    #[test]
    fn zero_placeholder_to_null_reset_never_falsely_merges_distinct_accounts() {
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 7 * MIN + 13_000;

        // 1. At off-hour `t`, Mac and PC report untouched `0%` with moving `now + 7d` placeholders
        //    within 1 second of each other (`t + 7d` vs `t + 1s + 7d`).
        let mut mac_zero = snap("codex", "7d", 0.0, Some(t + 7 * DAY_MS));
        mac_zero.observed_at_ms = Some(t);
        let mac_payg_0 = codex_credits_snap(120_000_000, t, 1_000_000, 1_000_000, t);
        push_with_payg(&db_viewer, "mac", vec![mac_zero], vec![mac_payg_0], t);

        let mut pc_zero = snap("codex", "7d", 0.0, Some(t + 1_000 + 7 * DAY_MS));
        pc_zero.observed_at_ms = Some(t + 1_000);
        let pc_payg_0 = codex_credits_snap(766_000_000, t + 1_000, 2_000_000, 2_000_000, t + 1_000);
        push_with_payg(&db_viewer, "pc", vec![pc_zero], vec![pc_payg_0], t + 1_000);

        // 2. Mac reports `3%` + 119 Credits at `t + 60s` and PC reports `4%` + 765 Credits at `t + 120s`,
        //    both with `resets_at_ms = None` and no PAYG cycle tags.
        let mut mac_active_null = snap("codex", "7d", 3.0, None);
        mac_active_null.observed_at_ms = Some(t + 60_000);
        let mac_payg_1 =
            codex_credits_snap(119_000_000, t + 60_000, 1_500_000, 1_500_000, t + 60_000);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![mac_active_null],
            vec![mac_payg_1],
            t + 60_000,
        );

        let mut pc_active_null = snap("codex", "7d", 4.0, None);
        pc_active_null.observed_at_ms = Some(t + 120_000);
        let pc_payg_1 =
            codex_credits_snap(765_000_000, t + 120_000, 2_500_000, 2_500_000, t + 120_000);
        push_with_payg(
            &db_viewer,
            "pc",
            vec![pc_active_null],
            vec![pc_payg_1],
            t + 120_000,
        );

        let rows = db_viewer
            .list_merged_remote_payg_snapshots(t + 120_000, 480)
            .expect("merged payg");
        assert_eq!(
            rows.len(),
            2,
            "unused 0% moving placeholders must never carry forward as reliable cycle proof"
        );
        let widget = db_viewer
            .build_mobile_widget_snapshot(t + 120_000, 480)
            .expect("widget snapshot");
        assert_eq!(widget.payg_accounts.len(), 2);
    }

    #[test]
    fn stale_inherited_tag_on_usage_drop_is_invalidated_across_replays_while_new_cycle_links() {
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 9 * MIN;
        let reset_x = t + 3 * DAY_MS + 17 * MIN + 31_000;
        let reset_z = t + 5 * DAY_MS + 41 * MIN + 19_000;

        // 1. Link Mac + PC on X (`40%`, `reset_x`, 766 Credits) and keep `work` on Z (`22%`, `reset_z`, 500 Credits).
        let mut sub_x = snap("codex", "7d", 40.0, Some(reset_x));
        sub_x.observed_at_ms = Some(t);
        let mut payg_mac_x = codex_credits_snap(766_000_000, t, 1_000_000, 1_000_000, t);
        payg_mac_x.cycle_reset_ms = Some(reset_x);
        let mut payg_pc_x = codex_credits_snap(766_000_000, t, 2_000_000, 2_000_000, t);
        payg_pc_x.cycle_reset_ms = Some(reset_x);
        push_with_payg(&db_viewer, "mac", vec![sub_x.clone()], vec![payg_mac_x], t);
        push_with_payg(&db_viewer, "pc", vec![sub_x], vec![payg_pc_x], t);

        let mut sub_z = snap("codex", "7d", 22.0, Some(reset_z));
        sub_z.observed_at_ms = Some(t);
        let mut payg_work_z = codex_credits_snap(500_000_000, t, 400_000, 400_000, t);
        payg_work_z.cycle_reset_ms = Some(reset_z);
        push_with_payg(&db_viewer, "work", vec![sub_z], vec![payg_work_z], t);

        assert_eq!(
            db_viewer
                .list_merged_remote_payg_snapshots(t, 480)
                .expect("mac+pc merged, work separate")
                .len(),
            2
        );

        // 2. Un-upgraded sender pushes Mac switching mid-cycle to `5%` (`resets_at_ms = None`, 120 Credits)
        //    WHILE STILL TAGGING PAYG WITH STALE INHERITED `reset_x`!
        let mut sub_mac_drop = snap("codex", "7d", 5.0, None);
        sub_mac_drop.observed_at_ms = Some(t + 60_000);
        let mut payg_mac_stale_tag =
            codex_credits_snap(120_000_000, t + 60_000, 3_000_000, 3_000_000, t + 60_000);
        payg_mac_stale_tag.cycle_reset_ms = Some(reset_x);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![sub_mac_drop.clone()],
            vec![payg_mac_stale_tag.clone()],
            t + 60_000,
        );

        let split_rows = db_viewer
            .list_merged_remote_payg_snapshots(t + 60_000, 480)
            .expect("split despite stale inherited tag");
        assert_eq!(split_rows.len(), 3, "stale inherited X tag must not restore revoked link");

        // 3. Repeated replay (and subsequent monotonic `6%` NULL-reset still carrying stale `reset_x`)
        //    must stay unlinked from PC!
        push_with_payg(
            &db_viewer,
            "mac",
            vec![sub_mac_drop],
            vec![payg_mac_stale_tag],
            t + 90_000,
        );
        let mut sub_mac_6 = snap("codex", "7d", 6.0, None);
        sub_mac_6.observed_at_ms = Some(t + 100_000);
        let mut payg_mac_6_stale =
            codex_credits_snap(119_000_000, t + 100_000, 3_000_000, 3_000_000, t + 100_000);
        payg_mac_6_stale.cycle_reset_ms = Some(reset_x);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![sub_mac_6],
            vec![payg_mac_6_stale],
            t + 100_000,
        );
        assert_eq!(
            db_viewer
                .list_merged_remote_payg_snapshots(t + 100_000, 480)
                .expect("still split after replays")
                .len(),
            3
        );

        // 4. An independently observed new cycle `reset_z` IS allowed and links Mac with `work`!
        let mut sub_mac_z_null = snap("codex", "7d", 23.0, None);
        sub_mac_z_null.observed_at_ms = Some(t + 120_000);
        let mut payg_mac_z =
            codex_credits_snap(490_000_000, t + 120_000, 3_000_000, 3_000_000, t + 120_000);
        payg_mac_z.cycle_reset_ms = Some(reset_z);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![sub_mac_z_null],
            vec![payg_mac_z],
            t + 120_000,
        );
        let relinked = db_viewer
            .list_merged_remote_payg_snapshots(t + 120_000, 480)
            .expect("mac links with work on reset_z");
        assert_eq!(relinked.len(), 2);
        let z_group = relinked
            .iter()
            .find(|r| r.devices.len() == 2)
            .expect("mac+work group");
        assert_eq!(z_group.snapshot.total_balance_micro, Some(490_000_000));
    }

    #[test]
    fn legacy_worker_stripping_live_cycle_tag_preserves_first_fast_clock_clamp() {
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 11 * MIN;
        let reset_x = t + 4 * DAY_MS + 23 * MIN + 17_000;

        // 1. At `t`, receive live Mac `X = 120` with fast clock (`raw_observed = raw_fetched = t + 60s`,
        //    clamped to `t`, `cycle_reset_ms = Some(reset_x)`).
        let mut sub_mac = snap("codex", "7d", 35.0, Some(reset_x));
        sub_mac.observed_at_ms = Some(t + 60_000);
        let mut payg_mac_live =
            codex_credits_snap(120_000_000, t + 60_000, 1_000_000, 1_000_000, t + 60_000);
        payg_mac_live.cycle_reset_ms = Some(reset_x);
        push_with_payg(&db_viewer, "mac", vec![sub_mac.clone()], vec![payg_mac_live], t);

        // 2. At `t + 5s`, receive PC `X = 110` (`fetched_at_ms = t + 5s`). Widget & merged show 110.
        let mut sub_pc = snap("codex", "7d", 36.0, Some(reset_x));
        sub_pc.observed_at_ms = Some(t + 5_000);
        let mut payg_pc =
            codex_credits_snap(110_000_000, t + 5_000, 2_000_000, 2_000_000, t + 5_000);
        payg_pc.cycle_reset_ms = Some(reset_x);
        push_with_payg(&db_viewer, "pc", vec![sub_pc], vec![payg_pc], t + 5_000);
        assert_eq!(
            db_viewer
                .build_mobile_widget_snapshot(t + 5_000, 480)
                .expect("widget at t+5s")
                .payg_accounts[0]
                .total_balance_micro,
            Some(110_000_000)
        );

        // 3. At `t + 10s`, pull Mac's stored snapshot from an older plaintext Worker (`generated_at_ms = t + 70s`,
        //    `cycle_reset_ms = None`, `device_scoped_spend = false`, unchanged `raw_fetched = t + 60s`).
        let mut payg_mac_pulled =
            codex_credits_snap(120_000_000, t + 60_000, 1_000_000, 1_000_000, t + 70_000);
        payg_mac_pulled.cycle_reset_ms = None;
        payg_mac_pulled.device_scoped_spend = false;
        let mut pulled_env = SyncEnvelopeV1 {
            schema_version: 1,
            device_id: "mac".to_string(),
            device_display_name: "MAC".to_string(),
            generated_at_ms: t + 70_000,
            since_watermark_ms: 0,
            hourly_deltas: Vec::new(),
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: vec![sub_mac.clone()],
            payg_snapshots: vec![payg_mac_pulled],
        };
        db_viewer
            .apply_remote_sync_envelope_v1(&pulled_env, t + 10_000)
            .expect("apply legacy worker pull");
        assert_eq!(
            db_viewer
                .list_merged_remote_payg_snapshots(t + 10_000, 480)
                .expect("merged at t+10s")[0]
                .snapshot
                .total_balance_micro,
            Some(110_000_000),
            "older Worker pull stripping cycle_reset_ms must not re-date Mac's stale 120 past PC's 110"
        );
        assert_eq!(
            db_viewer
                .build_mobile_widget_snapshot(t + 10_000, 480)
                .expect("widget at t+10s")
                .payg_accounts[0]
                .total_balance_micro,
            Some(110_000_000)
        );

        // 4. Control: a genuinely newer raw observation timestamp (`raw_fetched = t + 75s`) via the
        //    older Worker DOES advance and win!
        pulled_env.generated_at_ms = t + 75_000;
        pulled_env.payg_snapshots[0].fetched_at_ms = Some(t + 75_000);
        pulled_env.payg_snapshots[0].total_balance_micro = Some(105_000_000);
        db_viewer
            .apply_remote_sync_envelope_v1(&pulled_env, t + 15_000)
            .expect("apply genuine newer pull");
        assert_eq!(
            db_viewer
                .build_mobile_widget_snapshot(t + 15_000, 480)
                .expect("widget at t+15s")
                .payg_accounts[0]
                .total_balance_micro,
            Some(105_000_000)
        );
    }

    #[test]
    fn reverse_scan_null_reset_switch_rejects_old_codex_credits_while_monotonic_null_adopts_cycle() {
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 13 * MIN;
        let reset_x = t + 4 * DAY_MS + 17 * MIN + 31_000;

        // 1. Reverse scan of `40%` X (`t`, 766.76 Credits) -> `5%` NULL-reset Y (`t + 60s`, window-only):
        //    ingest File Y first, then File X. Sender must reject X's balance and must NOT merge with PC on X!
        let db_sender_switch = Storage::open_in_memory().expect("sender switch");
        db_sender_switch
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 5.0,
                window_minutes: Some(10_080),
                resets_at_ms: None,
                observed_at_ms: t + 60_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("file y window at t+60s");
        db_sender_switch
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("file x window at t");
        db_sender_switch
            .upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(766_760_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t,
                },
                Some(reset_x),
            )
            .expect("file x balance at t");

        assert!(
            db_sender_switch
                .get_provider_balance("codex")
                .expect("query sender switch balance")
                .is_none(),
            "reverse-scanned old X balance must be rejected when newer stored incomplete window dropped to 5%"
        );
        let mut env_switch = db_sender_switch
            .build_sync_envelope_v1(0, t + 61_000)
            .expect("export switch");
        env_switch.device_id = "mac".to_string();
        env_switch.device_display_name = "MAC".to_string();
        assert!(env_switch.payg_snapshots.is_empty());

        let db_viewer = Storage::open_in_memory().expect("viewer");
        let mut sub_pc = snap("codex", "7d", 40.0, Some(reset_x));
        sub_pc.observed_at_ms = Some(t);
        let mut payg_pc = codex_credits_snap(766_760_000, t, 2_000_000, 2_000_000, t);
        payg_pc.cycle_reset_ms = Some(reset_x);
        push_with_payg(&db_viewer, "pc", vec![sub_pc.clone()], vec![payg_pc.clone()], t);
        db_viewer
            .apply_remote_sync_envelope_v1(&env_switch, t + 61_000)
            .expect("apply mac switch");
        assert_eq!(
            merged(&db_viewer, t + 61_000).len(),
            2,
            "reverse-scanned 5% Y must not merge with PC on X"
        );

        // 2. Control: reverse scan of monotonic `40%` X (`t`) -> `41%` NULL-reset (`t + 60s`)!
        //    Ingest `41%` NULL-reset (+ 760 Credits untagged) first, then `40%` `reset_x` (+ 766.76 Credits).
        let db_sender_mono = Storage::open_in_memory().expect("sender mono");
        db_sender_mono
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 41.0,
                window_minutes: Some(10_080),
                resets_at_ms: None,
                observed_at_ms: t + 60_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("file x2 41% null at t+60s");
        db_sender_mono
            .upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(760_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t + 60_000,
                },
                None,
            )
            .expect("file x2 760 untagged at t+60s");
        db_sender_mono
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("file x1 40% reset_x at t");
        db_sender_mono
            .upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(766_760_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t,
                },
                Some(reset_x),
            )
            .expect("file x1 766.76 at t");

        let mut env_mono = db_sender_mono
            .build_sync_envelope_v1(0, t + 61_000)
            .expect("export mono");
        env_mono.device_id = "mac".to_string();
        env_mono.device_display_name = "MAC".to_string();
        assert_eq!(env_mono.payg_snapshots.len(), 1);
        assert_eq!(env_mono.payg_snapshots[0].total_balance_micro, Some(760_000_000));
        assert_eq!(env_mono.payg_snapshots[0].cycle_reset_ms, Some(reset_x));

        let db_viewer_mono = Storage::open_in_memory().expect("viewer mono");
        push_with_payg(&db_viewer_mono, "pc", vec![sub_pc.clone()], vec![payg_pc.clone()], t);
        db_viewer_mono
            .apply_remote_sync_envelope_v1(&env_mono, t + 61_000)
            .expect("apply mac mono");
        let merged_payg = db_viewer_mono
            .list_merged_remote_payg_snapshots(t + 61_000, 480)
            .expect("merged mono");
        assert_eq!(merged_payg.len(), 1);
        assert_eq!(merged_payg[0].snapshot.total_balance_micro, Some(760_000_000));

        // 3. Pre-existing active pool state (`1%` X at `t`, then `5%` NULL Y at `t + 120s`, then
        //    delayed `40%` X + 766.76 Credits at `t + 60s`): must STILL detect `40% -> 5%` drop,
        //    evict X, reject X's 766.76 balance, and stay split from PC on X!
        let db_seeded_switch = Storage::open_in_memory().expect("seeded switch");
        db_seeded_switch
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 1.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("seed 1% x at t");
        db_seeded_switch
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 5.0,
                window_minutes: Some(10_080),
                resets_at_ms: None,
                observed_at_ms: t + 120_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("y 5% null at t+120s");
        db_seeded_switch
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t + 60_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("delayed 40% x at t+60s");
        db_seeded_switch
            .upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(766_760_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t + 60_000,
                },
                Some(reset_x),
            )
            .expect("delayed 766.76 x balance at t+60s");

        assert!(
            db_seeded_switch
                .get_provider_balance("codex")
                .expect("seeded switch bal")
                .is_none(),
            "delayed 40% X balance must be rejected when newer stored 5% NULL contradicts it"
        );
        let mut env_seeded_switch = db_seeded_switch
            .build_sync_envelope_v1(0, t + 121_000)
            .expect("export seeded switch");
        env_seeded_switch.device_id = "mac".to_string();
        env_seeded_switch.device_display_name = "MAC".to_string();
        assert!(env_seeded_switch.payg_snapshots.is_empty());

        let db_viewer_seeded = Storage::open_in_memory().expect("viewer seeded");
        push_with_payg(&db_viewer_seeded, "pc", vec![sub_pc.clone()], vec![payg_pc.clone()], t);
        db_viewer_seeded
            .apply_remote_sync_envelope_v1(&env_seeded_switch, t + 121_000)
            .expect("apply seeded switch");
        assert_eq!(merged(&db_viewer_seeded, t + 121_000).len(), 2);

        // 4. Control with pre-existing active pool state (`1%` X at `t`, then `41%` NULL + 760 untagged
        //    at `t + 120s`, then delayed `40%` X + 766.76 at `t + 60s`): adopts `reset_x` and merges!
        let db_seeded_mono = Storage::open_in_memory().expect("seeded mono");
        db_seeded_mono
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 1.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("seed 1% x");
        db_seeded_mono
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 41.0,
                window_minutes: Some(10_080),
                resets_at_ms: None,
                observed_at_ms: t + 120_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("41% null at t+120s");
        db_seeded_mono
            .upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(760_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t + 120_000,
                },
                None,
            )
            .expect("760 untagged at t+120s");
        db_seeded_mono
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t + 60_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("40% x at t+60s");
        let mut env_seeded_mono = db_seeded_mono
            .build_sync_envelope_v1(0, t + 121_000)
            .expect("export seeded mono");
        env_seeded_mono.device_id = "mac".to_string();
        env_seeded_mono.device_display_name = "MAC".to_string();
        assert_eq!(env_seeded_mono.payg_snapshots[0].cycle_reset_ms, Some(reset_x));
        assert_eq!(env_seeded_mono.payg_snapshots[0].total_balance_micro, Some(760_000_000));
    }

    #[test]
    fn vanished_long_window_mid_cycle_breaks_link_while_natural_expiry_keeps_it() {
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 14 * MIN;
        let reset_x = t + 2 * HOUR_MS + 19 * MIN + 37_000;

        let mut sub_5h = snap("codex", "5h", 12.0, Some(t + 4 * HOUR_MS));
        sub_5h.observed_at_ms = Some(t);
        let mut sub_7d = snap("codex", "7d", 40.0, Some(reset_x));
        sub_7d.observed_at_ms = Some(t);
        let mut payg_x = codex_credits_snap(766_000_000, t, 2_000_000, 2_000_000, t);
        payg_x.cycle_reset_ms = Some(reset_x);

        // 1. Mid-cycle (`t + 60s < reset_x`): un-upgraded sender drops `7d` (leaving only `5h`)
        //    and sends untagged `120` Credits -> viewer revokes inferred link and splits!
        let db_viewer = Storage::open_in_memory().expect("viewer");
        push_with_payg(
            &db_viewer,
            "mac",
            vec![sub_5h.clone(), sub_7d.clone()],
            vec![payg_x.clone()],
            t,
        );
        push_with_payg(
            &db_viewer,
            "pc",
            vec![sub_5h.clone(), sub_7d.clone()],
            vec![payg_x.clone()],
            t,
        );
        assert_eq!(
            db_viewer
                .list_merged_remote_payg_snapshots(t, 480)
                .expect("initially linked")
                .len(),
            1
        );

        let mut mac_5h_only = snap("codex", "5h", 3.0, Some(t + 60_000 + 5 * HOUR_MS));
        mac_5h_only.observed_at_ms = Some(t + 60_000);
        let mac_120_untagged =
            codex_credits_snap(120_000_000, t + 60_000, 1_000_000, 1_000_000, t + 60_000);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![mac_5h_only],
            vec![mac_120_untagged],
            t + 60_000,
        );
        let split = db_viewer
            .list_merged_remote_payg_snapshots(t + 60_000, 480)
            .expect("split when 7d vanishes mid-cycle");
        assert_eq!(split.len(), 2);
        let mac_split_1 = split
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "mac")
            .expect("mac split row at t+60s");
        assert_eq!(
            mac_split_1.snapshot.invalidated_cycle_reset_ms,
            Some(reset_x),
            "5h short window reset must not clear vanished weekly cycle invalidation"
        );
        assert_eq!(
            db_viewer
                .build_mobile_widget_snapshot(t + 60_000, 480)
                .expect("widget split")
                .payg_accounts
                .len(),
            2
        );

        // 1b. Refreshing Mac after `reset_x` expires (`reset_x + 30s`) with `Y = 119` and STILL
        //     only `5h` (positive future `5h` reset) must retain `invalidated_cycle_reset_ms = Some(reset_x)`!
        let t_post_exp = reset_x + 30_000;
        let mut mac_5h_post = snap("codex", "5h", 4.0, Some(t_post_exp + 5 * HOUR_MS));
        mac_5h_post.observed_at_ms = Some(t_post_exp);
        let mac_119_post =
            codex_credits_snap(119_000_000, t_post_exp, 1_200_000, 1_200_000, t_post_exp);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![mac_5h_post],
            vec![mac_119_post],
            t_post_exp,
        );
        let split_post = db_viewer
            .list_merged_remote_payg_snapshots(t_post_exp, 480)
            .expect("split retained post-expiry");
        let mac_split_2 = split_post
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "mac")
            .expect("mac split row post-expiry");
        assert_eq!(
            mac_split_2.snapshot.invalidated_cycle_reset_ms,
            Some(reset_x),
            "post-expiry 5h-only refresh must preserve invalidated_cycle_reset_ms"
        );

        // 2. Control A (`t_after = reset_x + 10m`): `7d` naturally expired and vanished from export
        //    with fresh `5h` + `750` reading -> viewer preserves the inferred link!
        let db_roll = Storage::open_in_memory().expect("viewer roll");
        push_with_payg(
            &db_roll,
            "mac",
            vec![sub_5h.clone(), sub_7d.clone()],
            vec![payg_x.clone()],
            t,
        );
        push_with_payg(
            &db_roll,
            "pc",
            vec![sub_5h.clone(), sub_7d.clone()],
            vec![payg_x.clone()],
            t,
        );
        let t_after = reset_x + 10 * MIN;
        let mut mac_5h_after = snap("codex", "5h", 8.0, Some(t_after + 4 * HOUR_MS));
        mac_5h_after.observed_at_ms = Some(t_after);
        let mac_750_after = codex_credits_snap(750_000_000, t_after, 500_000, 500_000, t_after);
        push_with_payg(&db_roll, "mac", vec![mac_5h_after], vec![mac_750_after], t_after);
        let rolled = db_roll
            .list_merged_remote_payg_snapshots(t_after, 480)
            .expect("natural expiry keeps link");
        assert_eq!(rolled.len(), 1);
        assert_eq!(rolled[0].snapshot.total_balance_micro, Some(750_000_000));

        // 3. Control B: Legacy untagged Mac & PC with `7d` ending at `t + 90s` and `5h` observed at `t`
        //    ending at `t + 2h`. At `t + 120s`, Mac re-exports unchanged `5h` (`observed_at_ms = t`)
        //    and unchanged untagged `766` (`fetched_at_ms = t`) with expired `7d` dropped out!
        let db_idle_exp = Storage::open_in_memory().expect("viewer idle expiry");
        let short_reset = t + 90_000;
        let mut idle_5h = snap("codex", "5h", 12.0, Some(t + 2 * HOUR_MS));
        idle_5h.observed_at_ms = Some(t);
        let mut idle_7d = snap("codex", "7d", 40.0, Some(short_reset));
        idle_7d.observed_at_ms = Some(t);
        let untagged_766 = codex_credits_snap(766_000_000, t, 1_000_000, 1_000_000, t);
        push_with_payg(
            &db_idle_exp,
            "mac",
            vec![idle_5h.clone(), idle_7d.clone()],
            vec![untagged_766.clone()],
            t,
        );
        push_with_payg(
            &db_idle_exp,
            "pc",
            vec![idle_5h.clone(), idle_7d],
            vec![untagged_766.clone()],
            t,
        );
        assert_eq!(
            db_idle_exp
                .build_mobile_widget_snapshot(t, 480)
                .expect("widget linked at t")
                .payg_accounts
                .len(),
            1
        );

        let idle_env = SyncEnvelopeV1 {
            schema_version: 1,
            device_id: "mac".to_string(),
            device_display_name: "MAC".to_string(),
            generated_at_ms: t + 120_000,
            since_watermark_ms: 0,
            hourly_deltas: Vec::new(),
            deleted_hourly_buckets: Vec::new(),
            replace_all_rollups: false,
            subscription_snapshots: vec![idle_5h],
            payg_snapshots: vec![untagged_766],
        };
        db_idle_exp
            .apply_remote_sync_envelope_v1(&idle_env, t + 120_000)
            .expect("apply post-expiry unchanged 5h envelope");
        let idle_merged = db_idle_exp
            .list_merged_remote_payg_snapshots(t + 120_000, 480)
            .expect("post-expiry unchanged 5h keeps link");
        assert_eq!(
            idle_merged.len(),
            1,
            "post-expiry re-export of unchanged 5h + balance must not split naturally expired weekly link"
        );
        assert_eq!(idle_merged[0].snapshot.total_balance_micro, Some(766_000_000));
        assert_eq!(
            db_idle_exp
                .build_mobile_widget_snapshot(t + 120_000, 480)
                .expect("widget after idle expiry")
                .payg_accounts
                .len(),
            1
        );
    }

    #[test]
    fn replaying_pre_switch_x_after_informative_y_and_null_y_preserves_y_reset_and_credits() {
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 16 * MIN;
        let reset_x = t + 3 * DAY_MS + 11 * MIN + 19_000;
        let reset_y = t + 5 * DAY_MS + 29 * MIN + 43_000;

        for forward_then_replay in [true, false] {
            let db = Storage::open_in_memory().expect("db");
            if forward_then_replay {
                db.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                    provider_id: "codex".to_string(),
                    window_name: "secondary".to_string(),
                    used_percent: 40.0,
                    window_minutes: Some(10_080),
                    resets_at_ms: Some(reset_x),
                    observed_at_ms: t,
                    source: Some("local_log".to_string()),
                    plan_hint: None,
                    account_key: None,
                }])
                .expect("seed x at t");
            }

            // Y observed at `t + 60s` (`5%`, `reset_y`, `120` Credits tagged `Some(reset_y)`),
            // followed by `6%` Y window-only with `NULL` reset at `t + 120s`.
            db.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 5.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_y),
                observed_at_ms: t + 60_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("y 5% reset_y at t+60s");
            db.upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(120_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t + 60_000,
                },
                Some(reset_y),
            )
            .expect("y 120 tagged reset_y");
            db.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 6.0,
                window_minutes: Some(10_080),
                resets_at_ms: None,
                observed_at_ms: t + 120_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("y 6% null at t+120s");

            // Replay (or reverse-scan) old `40%` X at `t`.
            db.upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("replay x at t");
            db.upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(766_760_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t,
                },
                Some(reset_x),
            )
            .expect("replay x bal at t");

            let payg = db
                .query_payg_accounts(t + 121_000, 480)
                .expect("query payg after pre-switch x replay");
            assert_eq!(payg.len(), 1);
            assert_eq!(
                payg[0]
                    .official_balance
                    .as_ref()
                    .and_then(|b| b.total_balance_micro),
                Some(120_000_000),
                "forward_then_replay={forward_then_replay}: pre-switch X replay must not evict Y's active reset or hide Y's 120 Credits"
            );
            let env = db
                .build_sync_envelope_v1(0, t + 121_000)
                .expect("export after pre-switch x replay");
            assert_eq!(env.payg_snapshots.len(), 1);
            assert_eq!(env.payg_snapshots[0].total_balance_micro, Some(120_000_000));
            assert_eq!(env.payg_snapshots[0].cycle_reset_ms, Some(reset_y));
        }
    }

    #[test]
    fn legacy_worker_stripping_and_restoring_keyed_payg_account_key_preserves_first_clamp() {
        let db_viewer = Storage::open_in_memory().expect("db viewer");
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 15 * MIN;

        let ds_snap = |balance_micro: i64, fetched_ms: i64, key: Option<&str>, updated_ms: i64| {
            crate::domain::SyncPaygSnapshot {
                account_id: "auto_deepseek_harness".to_string(),
                provider_id: "deepseek_harness".to_string(),
                account_name: "DeepSeek".to_string(),
                enabled: true,
                currency: Some("CNY".to_string()),
                total_balance_micro: Some(balance_micro),
                granted_balance_micro: None,
                topped_up_balance_micro: None,
                remaining_manual_balance_micro_usd: None,
                monthly_budget_micro_usd: None,
                today_cost_micro_usd: 0,
                month_cost_micro_usd: 0,
                fetched_at_ms: Some(fetched_ms),
                updated_at_ms: updated_ms,
                account_key: key.map(ToString::to_string),
                device_scoped_spend: key.is_some(),
                cycle_reset_ms: None,
            }
        };

        // 1. Live Mac K = 120 CNY at `t` with fast clock (`raw_fetched = t + 60s`, clamped to `t`).
        push_with_payg(
            &db_viewer,
            "mac",
            Vec::new(),
            vec![ds_snap(120_000_000, t + 60_000, Some("v1:key_k"), t + 60_000)],
            t,
        );
        // 2. Live PC K = 110 CNY at `t + 5s` wins.
        push_with_payg(
            &db_viewer,
            "pc",
            Vec::new(),
            vec![ds_snap(110_000_000, t + 5_000, Some("v1:key_k"), t + 5_000)],
            t + 5_000,
        );
        assert_eq!(
            db_viewer
                .build_mobile_widget_snapshot(t + 5_000, 480)
                .expect("widget at t+5s")
                .payg_accounts[0]
                .total_balance_micro,
            Some(110_000_000)
        );

        // 3. Pull same Mac reading without `account_key` at `t + 10s` (old plaintext Worker),
        //    then replay it live WITH `account_key` restored at `t + 15s`!
        push_with_payg(
            &db_viewer,
            "mac",
            Vec::new(),
            vec![ds_snap(120_000_000, t + 60_000, None, t + 70_000)],
            t + 10_000,
        );
        push_with_payg(
            &db_viewer,
            "mac",
            Vec::new(),
            vec![ds_snap(120_000_000, t + 60_000, Some("v1:key_k"), t + 75_000)],
            t + 15_000,
        );

        let merged_rows = db_viewer
            .list_merged_remote_payg_snapshots(t + 15_000, 480)
            .expect("merged at t+15s");
        assert_eq!(merged_rows.len(), 1);
        assert_eq!(
            merged_rows[0].snapshot.total_balance_micro,
            Some(110_000_000),
            "stripping and restoring account_key on an unchanged raw reading must preserve first clamp t"
        );
        assert_eq!(
            db_viewer
                .build_mobile_widget_snapshot(t + 15_000, 480)
                .expect("widget at t+15s")
                .payg_accounts[0]
                .total_balance_micro,
            Some(110_000_000)
        );

        // 4. Control: genuinely new raw observation timestamp (`t + 80s`) advances and wins!
        push_with_payg(
            &db_viewer,
            "mac",
            Vec::new(),
            vec![ds_snap(105_000_000, t + 80_000, Some("v1:key_k"), t + 80_000)],
            t + 20_000,
        );
        assert_eq!(
            db_viewer
                .build_mobile_widget_snapshot(t + 20_000, 480)
                .expect("widget at t+20s")
                .payg_accounts[0]
                .total_balance_micro,
            Some(105_000_000)
        );
    }

    #[test]
    fn positive_switch_after_natural_rollover_splits_from_idle_peer_and_relinks_on_positive_evidence()
    {
        let base_t = now() + 5 * MIN;
        let rem = (base_t + 90_000).rem_euclid(HOUR_MS);
        let t = if rem <= 15_000 || rem >= HOUR_MS - 15_000 {
            base_t + 37_000
        } else {
            base_t
        };
        let tz = noon_offset(t);
        let reset_w = t + 90_000;
        let reset_x = t + 120_000 + 7 * DAY_MS;
        let cand_y = t + HOUR_MS + 13 * MIN + 29_000 + 7 * DAY_MS;
        let rem_y = cand_y.rem_euclid(HOUR_MS);
        let reset_y = if rem_y <= 15_000 || rem_y >= HOUR_MS - 15_000 {
            cand_y + 37_000
        } else {
            cand_y
        };

        // 1. Remote viewer: Mac & PC share cycle W (`40%`, `reset_w = t + 90s`, 766 Credits each).
        let db_viewer = Storage::open_in_memory().expect("viewer");
        let mut sub_w = snap("codex", "7d", 40.0, Some(reset_w));
        sub_w.observed_at_ms = Some(t);
        let mut payg_mac_w = codex_credits_snap(766_000_000, t, 1_000_000, 1_000_000, t);
        payg_mac_w.cycle_reset_ms = Some(reset_w);
        let mut payg_pc_w = codex_credits_snap(766_000_000, t, 2_000_000, 2_000_000, t);
        payg_pc_w.cycle_reset_ms = Some(reset_w);
        push_with_payg(&db_viewer, "mac", vec![sub_w.clone()], vec![payg_mac_w], t);
        push_with_payg(&db_viewer, "pc", vec![sub_w.clone()], vec![payg_pc_w.clone()], t);

        let mut sub_work_y = snap("codex", "7d", 9.0, Some(reset_y));
        sub_work_y.observed_at_ms = Some(t);
        let mut payg_work_y = codex_credits_snap(500_000_000, t, 400_000, 400_000, t);
        payg_work_y.cycle_reset_ms = Some(reset_y);
        push_with_payg(&db_viewer, "work", vec![sub_work_y], vec![payg_work_y], t);

        // 2. PC goes idle; at `t + 120s` Mac naturally rolls to X (`2%`, `reset_x`, 760 Credits).
        //    Natural W -> X rollover must keep Mac + PC merged!
        let mut sub_mac_x = snap("codex", "7d", 2.0, Some(reset_x));
        sub_mac_x.observed_at_ms = Some(t + 120_000);
        let mut payg_mac_x =
            codex_credits_snap(760_000_000, t + 120_000, 1_000_000, 1_000_000, t + 120_000);
        payg_mac_x.cycle_reset_ms = Some(reset_x);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![sub_mac_x],
            vec![payg_mac_x],
            t + 120_000,
        );
        let after_roll = db_viewer
            .list_merged_remote_payg_snapshots(t + 120_000, tz)
            .expect("merged after natural w->x rollover");
        assert_eq!(after_roll.len(), 2, "mac+pc merged on W->X, work separate");
        let mac_pc_roll = after_roll
            .iter()
            .find(|r| r.devices.len() == 2)
            .expect("mac+pc group");
        assert_eq!(mac_pc_roll.snapshot.total_balance_micro, Some(760_000_000));

        // 3. At `t + 1h`, while X is still running, Mac switches positively to Y (`1%`, `reset_y`, 120 Credits).
        //    Mac must split from idle PC (leaving PC at 766 with its own spend) and relink with `work` on Y!
        let mut sub_mac_y = snap("codex", "7d", 1.0, Some(reset_y));
        sub_mac_y.observed_at_ms = Some(t + HOUR_MS);
        let mut payg_mac_y =
            codex_credits_snap(120_000_000, t + HOUR_MS, 3_000_000, 3_000_000, t + HOUR_MS);
        payg_mac_y.cycle_reset_ms = Some(reset_y);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![sub_mac_y],
            vec![payg_mac_y],
            t + HOUR_MS,
        );
        let after_switch = db_viewer
            .list_merged_remote_payg_snapshots(t + HOUR_MS, tz)
            .expect("after post-rollover positive switch");
        assert_eq!(after_switch.len(), 2);
        let pc_only = after_switch
            .iter()
            .find(|r| r.devices.len() == 1 && r.devices[0].device_id == "pc")
            .expect("idle pc isolated");
        assert_eq!(pc_only.snapshot.total_balance_micro, Some(766_000_000));
        assert_eq!(pc_only.snapshot.today_cost_micro_usd, 2_000_000);
        let mac_work_y = after_switch
            .iter()
            .find(|r| r.devices.len() == 2)
            .expect("mac relinked with work on y");
        assert_eq!(mac_work_y.snapshot.total_balance_micro, Some(120_000_000));
        assert_eq!(mac_work_y.snapshot.today_cost_micro_usd, 3_400_000);

        // 4. Equivalent local path: local device + remote PC share W, local naturally rolls to X
        //    at `t + 120s`, then local switches positively to Y at `t + 1h` while PC is idle.
        let db_local = Storage::open_in_memory().expect("local");
        push_with_payg(&db_local, "pc", vec![sub_w], vec![payg_pc_w], t);
        db_local
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 40.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_w),
                observed_at_ms: t,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("local w");
        db_local
            .upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(766_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t,
                },
                Some(reset_w),
            )
            .expect("local w bal");
        assert_eq!(
            db_local
                .query_payg_accounts(t, tz)
                .expect("local linked on w")[0]
                .shared_device_ids,
            vec!["pc".to_string()]
        );

        db_local
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 2.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_x),
                observed_at_ms: t + 120_000,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("local rolls to x");
        assert_eq!(
            db_local
                .query_payg_accounts(t + 120_000, tz)
                .expect("local stays linked on w->x")[0]
                .shared_device_ids,
            vec!["pc".to_string()]
        );

        db_local
            .upsert_observed_rate_limits(&[ObservedRateLimitWindow {
                provider_id: "codex".to_string(),
                window_name: "secondary".to_string(),
                used_percent: 1.0,
                window_minutes: Some(10_080),
                resets_at_ms: Some(reset_y),
                observed_at_ms: t + HOUR_MS,
                source: Some("local_log".to_string()),
                plan_hint: None,
                account_key: None,
            }])
            .expect("local switches to y");
        db_local
            .upsert_provider_balance_for_cycle_if_newer(
                &ProviderBalanceSnapshot {
                    provider_id: "codex".to_string(),
                    currency: "CREDITS".to_string(),
                    total_balance_micro: Some(120_000_000),
                    granted_balance_micro: None,
                    topped_up_balance_micro: None,
                    daily_quota_used_micro: None,
                    daily_quota_limit_micro: None,
                    fetched_at_ms: t + HOUR_MS,
                },
                Some(reset_y),
            )
            .expect("local y bal");
        let local_after_y = db_local
            .query_payg_accounts(t + HOUR_MS, tz)
            .expect("local splits from idle pc");
        assert!(local_after_y[0].shared_device_ids.is_empty());
        assert_eq!(
            local_after_y[0]
                .official_balance
                .as_ref()
                .and_then(|b| b.total_balance_micro),
            Some(120_000_000)
        );
    }

    #[test]
    fn switching_back_to_proven_cycle_clears_5h_invalidation_across_follow_up_updates() {
        let db_viewer = Storage::open_in_memory().expect("viewer");
        let t = now().div_euclid(HOUR_MS) * HOUR_MS + 19 * MIN;
        let reset_x = t + 4 * DAY_MS + 23 * MIN + 17_000;

        let mut sub_5h = snap("codex", "5h", 10.0, Some(t + 4 * HOUR_MS));
        sub_5h.observed_at_ms = Some(t);
        let mut sub_7d = snap("codex", "7d", 40.0, Some(reset_x));
        sub_7d.observed_at_ms = Some(t);
        let mut payg_766 = codex_credits_snap(766_000_000, t, 1_000_000, 1_000_000, t);
        payg_766.cycle_reset_ms = Some(reset_x);

        // 1. Mac + PC share active X (766), each carrying 5h and 7d.
        push_with_payg(
            &db_viewer,
            "mac",
            vec![sub_5h.clone(), sub_7d.clone()],
            vec![payg_766.clone()],
            t,
        );
        push_with_payg(
            &db_viewer,
            "pc",
            vec![sub_5h, sub_7d],
            vec![payg_766],
            t,
        );

        // 2. Mac switches to `0%` Y (NULL weekly reset + 5h, 120 Credits).
        let mut mac_5h_y = snap("codex", "5h", 2.0, Some(t + 30_000 + 5 * HOUR_MS));
        mac_5h_y.observed_at_ms = Some(t + 30_000);
        let mut mac_7d_zero = snap("codex", "7d", 0.0, None);
        mac_7d_zero.observed_at_ms = Some(t + 30_000);
        let mac_120 = codex_credits_snap(120_000_000, t + 30_000, 1_000_000, 1_000_000, t + 30_000);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![mac_5h_y, mac_7d_zero],
            vec![mac_120],
            t + 30_000,
        );
        assert_eq!(
            db_viewer
                .build_mobile_widget_snapshot(t + 30_000, 480)
                .expect("split on y")
                .payg_accounts
                .len(),
            2
        );

        // 3. Mac switches back to `41%` X with explicit `reset_x` (plus 5h) and X-tagged 760.
        let mut mac_5h_x1 = snap("codex", "5h", 12.0, Some(t + 60_000 + 4 * HOUR_MS));
        mac_5h_x1.observed_at_ms = Some(t + 60_000);
        let mut mac_7d_x1 = snap("codex", "7d", 41.0, Some(reset_x));
        mac_7d_x1.observed_at_ms = Some(t + 60_000);
        let mut mac_760 =
            codex_credits_snap(760_000_000, t + 60_000, 1_000_000, 1_000_000, t + 60_000);
        mac_760.cycle_reset_ms = Some(reset_x);
        push_with_payg(
            &db_viewer,
            "mac",
            vec![mac_5h_x1, mac_7d_x1],
            vec![mac_760.clone()],
            t + 60_000,
        );
        let w1 = db_viewer
            .build_mobile_widget_snapshot(t + 60_000, 480)
            .expect("remerged on 41% x");
        assert_eq!(w1.payg_accounts.len(), 1);
        assert_eq!(w1.payg_accounts[0].total_balance_micro, Some(760_000_000));

        // 4. A minute later Mac sends `42%` X (with same tagged 760 / `fetched_at_ms = t + 60s`):
        //    5h row must NOT retain stale X invalidation or strip X's PAYG tag!
        let mut mac_5h_x2 = snap("codex", "5h", 13.0, Some(t + 120_000 + 4 * HOUR_MS));
        mac_5h_x2.observed_at_ms = Some(t + 120_000);
        let mut mac_7d_x2 = snap("codex", "7d", 42.0, Some(reset_x));
        mac_7d_x2.observed_at_ms = Some(t + 120_000);
        mac_760.updated_at_ms = t + 120_000;
        push_with_payg(
            &db_viewer,
            "mac",
            vec![mac_5h_x2.clone(), mac_7d_x2],
            vec![mac_760.clone()],
            t + 120_000,
        );
        let w2 = db_viewer
            .build_mobile_widget_snapshot(t + 120_000, 480)
            .expect("stays merged on 42% x");
        assert_eq!(
            w2.payg_accounts.len(),
            1,
            "5h row must clear stale X invalidation when 7d positively proves X again"
        );
        assert_eq!(w2.payg_accounts[0].total_balance_micro, Some(760_000_000));

        // 5. Follow-up incomplete (`43%` NULL-reset) update at `t + 180s` ALSO preserves X!
        let mut mac_7d_x3_null = snap("codex", "7d", 43.0, None);
        mac_7d_x3_null.observed_at_ms = Some(t + 180_000);
        mac_5h_x2.observed_at_ms = Some(t + 180_000);
        mac_760.updated_at_ms = t + 180_000;
        push_with_payg(
            &db_viewer,
            "mac",
            vec![mac_5h_x2, mac_7d_x3_null],
            vec![mac_760],
            t + 180_000,
        );
        let w3 = db_viewer
            .build_mobile_widget_snapshot(t + 180_000, 480)
            .expect("stays merged on 43% null x");
        assert_eq!(w3.payg_accounts.len(), 1);
        assert_eq!(w3.payg_accounts[0].total_balance_micro, Some(760_000_000));
    }
}
