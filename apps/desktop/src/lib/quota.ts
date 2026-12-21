import type { SubscriptionWindowStatus, TraySummary } from '../types/ipc';
import { formatCountdown } from './format';

/** The quota windows of one plan, or those a provider reported without a known plan. */
export interface QuotaGroup {
  key: string;
  providerId: string;
  planName: string;
  windows: SubscriptionWindowStatus[];
}

export function quotaGroups(summary?: TraySummary): QuotaGroup[] {
  if (!summary) return [];
  const groups = summary.subscriptions
    .filter(({ windows }) => windows.length > 0)
    .map(({ plan, windows }) => ({
      key: `plan:${plan.plan_id}`,
      providerId: plan.provider_id,
      planName: plan.plan_name,
      windows,
    }));
  for (const [providerId, windows] of Object.entries(summary.unbound_quota_windows ?? {})) {
    if (windows.length > 0) {
      groups.push({ key: `observed:${providerId}`, providerId, planName: '官方配额', windows });
    }
  }
  return groups;
}

function hasReset(win: SubscriptionWindowStatus): boolean {
  return win.resets_in_seconds <= 0 && win.resets_at_ms !== null && win.resets_at_ms <= Date.now();
}

export function quotaResetText(win: SubscriptionWindowStatus): string {
  if (hasReset(win)) return '已重置';
  if (win.resets_in_seconds <= 0 && win.resets_at_ms === null) return '—';
  return win.resets_in_seconds < 60 ? '<1m' : formatCountdown(win.resets_in_seconds);
}

export function quotaLabel(label: string): string {
  if (!label.includes(' 模型池 · ')) return label;
  return label.replace(' 模型池 · ', ' · ').replace(' / ', '/').replace(/ (官方|周|日|月)?限额$/, '');
}

/** The window closest to its limit; one that has reset since the last sync says nothing any more. */
export function tightestQuota(
  groups: ReadonlyArray<QuotaGroup>
): { group: QuotaGroup; win: SubscriptionWindowStatus } | null {
  let tightest: { group: QuotaGroup; win: SubscriptionWindowStatus } | null = null;
  for (const group of groups) {
    for (const win of group.windows) {
      if (hasReset(win)) continue;
      if (!tightest || win.used_percent > tightest.win.used_percent) tightest = { group, win };
    }
  }
  return tightest;
}
