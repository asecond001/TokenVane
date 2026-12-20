//! Merges the quota readings of one provider account that is signed in on several devices.
//!
//! A quota belongs to the account, not to the device, so two devices using the same account report
//! two readings of the same number. Readings are never added up: the freshest one wins.
//!
//! Accounts are matched by `account_key`, a one-way fingerprint taken with each reading. Codex logs
//! and the Antigravity CLI expose no account identity, so those two are matched by evidence instead:
//! their weekly cycle starts at the account's first use, and two devices that report the same
//! cycle end to the second are looking at the same account. Anything unproven stays separate.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::domain::{
    provider_ids, ObservedRateLimitWindow, QuotaUnit, RemoteSubscriptionSnapshot,
    SubscriptionWindowStatus,
};
use crate::error::CoreResult;
use crate::storage::repository::{
    load_observed_rate_limits, load_preferences, load_remote_subscription_snapshots,
    load_subscription_plans, query_local_device, DAY_MS, HOUR_MS,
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
    rows: Vec<RemoteSubscriptionSnapshot>,
}

/// Plans on one or more devices that share an account.
#[derive(Debug, Clone)]
pub(crate) struct AccountQuotaGroup {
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

/// `(provider, smaller device id, larger device id)`.
type LinkKey = (String, String, String);

fn link_key(a: &QuotaNode, b: &QuotaNode) -> LinkKey {
    let provider = a.provider_id.to_ascii_lowercase();
    if a.device_id <= b.device_id {
        (provider, a.device_id.clone(), b.device_id.clone())
    } else {
        (provider, b.device_id.clone(), a.device_id.clone())
    }
}

fn is_long_window(window_id: &str) -> bool {
    let id = window_id.to_ascii_lowercase();
    ["week", "7d", "month", "30d"].iter().any(|s| id.contains(s))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CycleEvidence {
    Same,
    Different,
    None,
}

/// Compare the running long cycles of two devices that know no account identity.
fn compare_cycles(a: &QuotaNode, b: &QuotaNode, now_ms: i64) -> CycleEvidence {
    // An unused window reports "now + 7 days", which says nothing about the account.
    let running = |node: &QuotaNode| -> Vec<(String, i64)> {
        node.rows
            .iter()
            .filter(|r| is_long_window(&r.window_id) && r.used_percent > 0.0)
            .filter_map(|r| {
                let reset = r.resets_at_ms.filter(|&ts| ts > now_ms)?;
                Some((r.window_id.to_ascii_lowercase(), reset))
            })
            .collect()
    };
    let (left, right) = (running(a), running(b));
    let mut evidence = CycleEvidence::None;
    for (window_id, reset_a) in &left {
        for (_, reset_b) in right.iter().filter(|(id, _)| id == window_id) {
            if (reset_a - reset_b).abs() > RESET_TOLERANCE_MS {
                if evidence == CycleEvidence::None {
                    evidence = CycleEvidence::Different;
                }
                continue;
            }
            // A cycle ending on the hour may follow the calendar, which every account shares.
            let past_hour = reset_a.rem_euclid(HOUR_MS);
            if past_hour > RESET_TOLERANCE_MS && past_hour < HOUR_MS - RESET_TOLERANCE_MS {
                return CycleEvidence::Same;
            }
        }
    }
    evidence
}

/// Whether two plans may only be matched by evidence, because neither reading names its account.
fn needs_evidence(a: &QuotaNode, b: &QuotaNode) -> bool {
    a.device_id != b.device_id
        && a.account_key.is_none()
        && b.account_key.is_none()
        && a.provider_id.eq_ignore_ascii_case(&b.provider_id)
        && [provider_ids::CODEX, provider_ids::ANTIGRAVITY]
            .iter()
            .any(|p| a.provider_id.eq_ignore_ascii_case(p))
}

fn may_share_account(a: &QuotaNode, b: &QuotaNode, now_ms: i64) -> bool {
    match (&a.account_key, &b.account_key) {
        (Some(x), Some(y)) => x == y,
        _ => !needs_evidence(a, b) || compare_cycles(a, b, now_ms) != CycleEvidence::Different,
    }
}

/// Order two readings of the same window from stale to fresh.
fn compare_freshness(
    a: &RemoteSubscriptionSnapshot,
    b: &RemoteSubscriptionSnapshot,
    now_ms: i64,
) -> Ordering {
    let by_usage = || {
        a.used_percent
            .partial_cmp(&b.used_percent)
            .unwrap_or(Ordering::Equal)
    };
    if let (Some(x), Some(y)) = (a.observed_at_ms, b.observed_at_ms) {
        return x.cmp(&y).then_with(by_usage);
    }
    // Without both observation times, use what a quota can do: cycles move forward, and usage only
    // grows within a cycle. The sync time would not help; it moves even when the reading is old.
    let cycle_rank = |r: &RemoteSubscriptionSnapshot| match r.resets_at_ms {
        Some(ts) if ts > now_ms => 2,
        None => 1,
        Some(_) => 0,
    };
    let by_cycle_end = match (a.resets_at_ms, b.resets_at_ms) {
        (Some(x), Some(y)) if (x - y).abs() > RESET_TOLERANCE_MS => x.cmp(&y),
        _ => Ordering::Equal,
    };
    cycle_rank(a)
        .cmp(&cycle_rank(b))
        .then(by_cycle_end)
        .then_with(by_usage)
        .then(a.updated_at_ms.cmp(&b.updated_at_ms))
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
        // A chain of links must not join two members that are known to differ.
        let compatible = (0..nodes.len()).filter(|&x| group_of[x] == gi).all(|x| {
            (0..nodes.len())
                .filter(|&y| group_of[y] == gj)
                .all(|y| may_share_account(&nodes[x], &nodes[y], now_ms))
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
    // A device that could not tell the tier reports no fee; prefer one that could.
    let priced = nodes
        .iter()
        .rev()
        .max_by_key(|n| n.monthly_fee_micro_usd)
        .unwrap_or(anchor);

    let mut by_window: BTreeMap<String, Vec<(&QuotaNode, &RemoteSubscriptionSnapshot)>> =
        BTreeMap::new();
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
            let (reporter, best) = readings
                .iter()
                .copied()
                .max_by(|(_, a), (_, b)| compare_freshness(a, b, now_ms))?;
            // Only a device that has been away still reports this window; the others no longer do.
            let long_gone = best.resets_at_ms.is_some_and(|ts| ts > 0 && ts + DAY_MS < now_ms);
            if nodes.len() > 1 && long_gone {
                return None;
            }
            let window_id = readings[0].1.window_id.clone();
            let mut member_ids =
                BTreeSet::from([row_id(&anchor.device_id, &anchor.plan_id, &window_id)]);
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
            snapshot.monthly_fee_micro_usd = priced.monthly_fee_micro_usd;
            // Must not move backwards when another device becomes the reporter.
            snapshot.updated_at_ms = readings
                .iter()
                .map(|(_, r)| r.updated_at_ms)
                .max()
                .unwrap_or(best.updated_at_ms);
            Some(MergedSubscriptionSnapshot {
                snapshot,
                reported_by_device_id: reporter.device_id.clone(),
                devices: devices.clone(),
                member_ids: member_ids.into_iter().collect(),
            })
        })
        .collect();

    AccountQuotaGroup {
        members: nodes
            .iter()
            .map(|n| (n.device_id.clone(), n.plan_id.clone()))
            .collect(),
        devices,
        rows,
    }
}

fn remote_nodes(conn: &Connection) -> CoreResult<Vec<QuotaNode>> {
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
                rows: Vec::new(),
            });
        node.account_key = node.account_key.take().or_else(|| row.account_key.clone());
        node.rows.push(row);
    }
    Ok(nodes.into_values().collect())
}

/// Account of the provider's latest reading on this device.
pub(crate) fn latest_account_key(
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

/// Enabled plans of this device. `statuses` must hold its own readings, not merged ones.
fn local_nodes(conn: &Connection, statuses: &[SubscriptionPlanStatus]) -> CoreResult<Vec<QuotaNode>> {
    let device = query_local_device(conn)?;
    let device_display_name = load_preferences(conn)?.device_display_name;
    let observed = load_observed_rate_limits(conn)?;
    Ok(statuses
        .iter()
        .filter(|s| s.plan.enabled && s.plan.is_user_configured)
        .map(|status| {
            let plan = &status.plan;
            // The account is still known once all of its windows have run out.
            let account_key = latest_account_key(&observed, &plan.provider_id);
            let rows = status
                .windows
                .iter()
                .map(|w| RemoteSubscriptionSnapshot {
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
                    account_key: account_key.clone(),
                    observed_at_ms: w.observed_at_ms,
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
                rows,
            }
        })
        .collect())
}

fn own_plan_statuses(conn: &Connection, now_ms: i64) -> CoreResult<Vec<SubscriptionPlanStatus>> {
    let observed = load_observed_rate_limits(conn)?;
    Ok(load_subscription_plans(conn)?
        .iter()
        .filter(|p| p.enabled && p.is_user_configured)
        .map(|p| evaluate_subscription_plan(p, &[], &observed, now_ms))
        .collect())
}

fn load_links(conn: &Connection) -> CoreResult<HashSet<LinkKey>> {
    let mut stmt =
        conn.prepare_cached("SELECT provider_id, device_a, device_b FROM inferred_account_links")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Remember which devices were seen in the same cycle. Right after a reset only one of them has
/// reported the new cycle; without the memory the account would fall apart until the other follows.
pub(crate) fn refresh_inferred_account_links(conn: &Connection, now_ms: i64) -> CoreResult<()> {
    let mut nodes = remote_nodes(conn)?;
    nodes.extend(local_nodes(conn, &own_plan_statuses(conn, now_ms)?)?);
    for (i, a) in nodes.iter().enumerate() {
        for b in nodes[i + 1..].iter().filter(|b| needs_evidence(a, b)) {
            let (provider, device_a, device_b) = link_key(a, b);
            match compare_cycles(a, b, now_ms) {
                CycleEvidence::Same => conn.execute(
                    "INSERT OR IGNORE INTO inferred_account_links (provider_id, device_a, device_b, linked_at_ms) VALUES (?1, ?2, ?3, ?4)",
                    params![provider, device_a, device_b, now_ms],
                )?,
                CycleEvidence::Different => conn.execute(
                    "DELETE FROM inferred_account_links WHERE provider_id = ?1 AND device_a = ?2 AND device_b = ?3",
                    params![provider, device_a, device_b],
                )?,
                CycleEvidence::None => 0,
            };
        }
    }
    Ok(())
}

/// Synced quotas of the other devices, one group per account.
pub(crate) fn load_remote_account_groups(
    conn: &Connection,
    now_ms: i64,
) -> CoreResult<Vec<AccountQuotaGroup>> {
    Ok(group_nodes(remote_nodes(conn)?, &load_links(conn)?, now_ms))
}

/// Quotas of this device and all others, one group per account.
pub(crate) fn load_all_account_groups(
    conn: &Connection,
    now_ms: i64,
) -> CoreResult<Vec<AccountQuotaGroup>> {
    let mut nodes = remote_nodes(conn)?;
    if !nodes.is_empty() {
        nodes.extend(local_nodes(conn, &own_plan_statuses(conn, now_ms)?)?);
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

fn window_hours(window_id: &str) -> i64 {
    let id = window_id.to_ascii_lowercase();
    if id.contains("month") || id.contains("30d") {
        720
    } else if is_long_window(&id) {
        168
    } else if id.contains("24h") || id.contains("daily") {
        24
    } else {
        5
    }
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
    nodes.extend(local_nodes(conn, statuses)?);
    for group in group_nodes(nodes, &load_links(conn)?, now_ms) {
        let others: Vec<String> = group
            .devices
            .iter()
            .filter(|d| d.device_id != local_id)
            .map(|d| d.device_display_name.clone())
            .collect();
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
            for row in group.rows.iter().filter(|r| r.reported_by_device_id != local_id) {
                apply_reading(&mut status.windows, &row.snapshot, now_ms);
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
    if !reading.used_percent.is_finite() || reading.resets_at_ms.is_some_and(|ts| ts <= now_ms) {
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
}
