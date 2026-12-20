import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ExternalLink, PictureInPicture2, RefreshCw } from 'lucide-react';
import { InlineProgressBar } from '../components/InlineProgressBar';
import { LiveSpeedBadge } from '../components/LiveSpeedBadge';
import {
  formatCost,
  formatCountdown,
  formatRelativeTime,
  formatSessionDisplayName,
  formatTokens,
  formatTps,
  providerAccentColor,
  providerDisplayName,
  quotaSeverityColor,
  remainingPercentFromUsed,
} from '../lib/format';
import { ipc, isTauriRuntime, onTrayVisibilityChanged } from '../lib/ipc';
import { TRAY_SUMMARY_QUERY_KEY } from '../lib/queryKeys';
import { hydrateThemeFromBackend, useWorkspaceStore } from '../stores/workspaceStore';
import type { ActiveSessionSummary, CurrencyCode, SubscriptionWindowStatus, ThemeMode, TraySummary } from '../types/ipc';
import { CLOCK_REFRESH_MS } from '../lib/liveRefresh';

function normalizeThemeMode(raw: string | undefined | null): ThemeMode {
  return raw === 'light' || raw === 'dark' || raw === 'system' ? raw : 'dark';
}

export function TrayPopupPage() {
  const queryClient = useQueryClient();
  const {
    tzOffsetMinutes,
    currency: storeCurrency,
    usdToCnyRate: storeRate,
    setCurrency,
    setUsdToCnyRate,
  } = useWorkspaceStore();

  const [onScreen, setOnScreen] = useState(true);
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void onTrayVisibilityChanged((visible) => {
      if (!disposed) setOnScreen(visible);
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const { data: prefs } = useQuery({
    queryKey: ['preferences'],
    queryFn: () => ipc.getPreferences(),
  });

  useEffect(() => {
    if (!prefs) return;
    const nextTheme = normalizeThemeMode(prefs.theme);
    hydrateThemeFromBackend(nextTheme);
    setCurrency(prefs.currency);
    setUsdToCnyRate(prefs.usd_to_cny_rate);
  }, [prefs, setCurrency, setUsdToCnyRate]);

  const { data: summary, isError } = useQuery({
    queryKey: [TRAY_SUMMARY_QUERY_KEY, tzOffsetMinutes],
    queryFn: () => ipc.getTraySummary(tzOffsetMinutes),
    enabled: onScreen,
    refetchInterval: onScreen ? CLOCK_REFRESH_MS : false,
  });

  const scanMutation = useMutation({
    mutationFn: () => ipc.triggerScanNow(),
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: [TRAY_SUMMARY_QUERY_KEY] });
    },
  });

  if (!onScreen) {
    return null;
  }

  const currency = prefs?.currency ?? summary?.currency ?? storeCurrency;
  const rate = prefs?.usd_to_cny_rate ?? summary?.usd_to_cny_rate ?? storeRate;

  const shares = summary?.provider_shares ?? [];
  const subscriptions = trayQuotaGroups(summary);
  const metrics = [
    ['今日总 Token', formatTokens(summary?.today_tokens ?? 0)],
    ['今日等效金额', formatCost(summary?.today_cost_micro_usd ?? 0, currency, rate)],
    ['今日请求', (summary?.today_requests ?? 0).toLocaleString('en-US')],
  ];

  return (
    <div
      className="h-screen w-screen flex flex-col overflow-hidden p-3.5 select-none"
      style={{
        backgroundColor: 'var(--bg-canvas)',
        backgroundImage: 'var(--ambient-mesh)',
        color: 'var(--text-primary)',
        border: '1px solid var(--border-strong)',
        boxShadow: 'var(--border-specular)',
      }}
    >
      <div className="shrink-0">
        {/* Compact Header */}
        <div
          className="flex items-center justify-between pb-2"
          style={{ borderBottom: '1px solid var(--border-subtle)' }}
        >
          <div className="flex items-center gap-2">
            <span
              className={`inline-block w-2 h-2 rounded-full ${isError ? '' : 'collector-dot-live'}`}
              style={{ backgroundColor: isError ? 'var(--accent-amber)' : 'var(--accent-emerald)' }}
            />
            <span className="text-[12.5px] font-semibold">TokenVane 实时摘要</span>
          </div>
          <div className="flex items-center gap-2">
            {isError ? (
              <span role="status" className="text-[11px] text-[var(--text-secondary)]">
                {summary ? '刷新失败，显示上次数据' : '加载失败'}
              </span>
            ) : (
              <LiveSpeedBadge
                activeSessions={summary?.active_sessions}
                liveModelSpeeds={summary?.live_model_speeds}
                align="right"
                placement="bottom"
                className="cursor-default"
              >
                {(breakdown) => (
                  <span
                    className="text-[11px] font-medium tabular-nums"
                    style={{ color: 'var(--accent-sky)' }}
                  >
                    {formatTps(breakdown.primaryTps)}
                  </span>
                )}
              </LiveSpeedBadge>
            )}
            <button
              type="button"
              aria-label="切换桌面悬浮窗"
              title="开启 / 关闭实时桌面悬浮窗"
              onClick={() => void ipc.toggleFloatingWindow()}
              className="btn-interactive p-1 rounded-lg cursor-pointer"
              style={{ color: 'var(--text-secondary)' }}
            >
              <PictureInPicture2 className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        <div className="py-2.5 border-b border-[var(--border-subtle)] tabular-nums">
          <div className="grid grid-cols-[1fr_1fr_auto] gap-2">
            {metrics.map(([label, value]) => (
              <div key={label} className="min-w-0 last:text-right">
                <div className="text-[11px] text-[var(--text-secondary)]">{label}</div>
                <div className="text-[18px] font-semibold tracking-tight truncate" title={value}>
                  {summary ? value : '—'}
                </div>
              </div>
            ))}
          </div>
          {shares.length > 0 && (
            <div className="mt-2 space-y-1">
              <div className="flex h-[5px] rounded-full overflow-hidden">
                {shares.map((share) => (
                  <div
                    key={share.key}
                    style={{
                      width: `${share.token_share_percent}%`,
                      backgroundColor: providerAccentColor(share.key),
                    }}
                    title={`${providerDisplayName(share.key)} ${share.token_share_percent.toFixed(1)}%`}
                  />
                ))}
              </div>
              <div className="flex gap-3 text-[10.5px] text-[var(--text-secondary)]">
                {shares.slice(0, 2).map((share) => (
                  <span key={share.key} className="inline-flex min-w-0 items-center gap-1">
                    <span
                      className="w-1.5 h-1.5 rounded-full shrink-0"
                      style={{ backgroundColor: providerAccentColor(share.key) }}
                    />
                    <span className="truncate">{providerDisplayName(share.key)}</span>
                    <span>{share.token_share_percent.toFixed(0)}%</span>
                  </span>
                ))}
                {shares.length > 2 && (
                  <span className="shrink-0">
                    其他 {shares.slice(2).reduce((sum, s) => sum + s.token_share_percent, 0).toFixed(0)}%
                  </span>
                )}
              </div>
            </div>
          )}
        </div>
      </div>

      <TrayQuotas
        subscriptions={subscriptions}
        emptyText={summary ? '等待官方配额同步' : isError ? '摘要加载失败' : '正在加载配额…'}
      />
      <TraySessions sessions={summary?.active_sessions ?? []} currency={currency} rate={rate} />

      {/* Bottom Actions */}
      <div
        className="pt-2.5 shrink-0 flex items-center justify-between gap-2"
        style={{ borderTop: '1px solid var(--border-subtle)' }}
      >
        <button
          type="button"
          onClick={() => scanMutation.mutate()}
          disabled={scanMutation.isPending}
          className="btn-interactive flex-1 inline-flex items-center justify-center gap-1.5 py-1.5 rounded-lg text-[11.5px] cursor-pointer disabled:opacity-50"
          style={{
            backgroundColor: 'var(--bg-elevated)',
            color: 'var(--text-primary)',
            border: '1px solid var(--border-subtle)',
          }}
        >
          <RefreshCw className={`w-3 h-3 ${scanMutation.isPending ? 'animate-spin' : ''}`} />
          <span>立即扫描</span>
        </button>

        <button
          type="button"
          onClick={() => {
            void ipc.openMainWorkspace();
          }}
          className="btn-primary flex-1 inline-flex items-center justify-center gap-1.5 py-1.5 rounded-lg text-[11.5px] font-medium cursor-pointer"
          style={{
            backgroundColor: 'var(--accent-primary)',
            color: 'var(--accent-primary-fg)',
          }}
        >
          <ExternalLink className="w-3 h-3" />
          <span>打开工作台</span>
        </button>
      </div>
    </div>
  );
}

const quotaColumns = 'grid grid-cols-[minmax(0,1fr)_48px_57px] gap-2 items-center';

function quotaResetText(win: SubscriptionWindowStatus) {
  if (win.resets_in_seconds <= 0) {
    if (win.resets_at_ms === null) return '—';
    return win.resets_at_ms > Date.now() ? '<1m' : '已重置';
  }
  return win.resets_in_seconds < 60 ? '<1m' : formatCountdown(win.resets_in_seconds);
}

function quotaLabel(label: string) {
  if (!label.includes(' 模型池 · ')) return label;
  return label.replace(' 模型池 · ', ' · ').replace(' / ', '/').replace(/ (官方|周|日|月)?限额$/, '');
}

interface TrayQuotaGroup {
  key: string;
  providerId: string;
  planName: string;
  windows: SubscriptionWindowStatus[];
}

function trayQuotaGroups(summary?: TraySummary): TrayQuotaGroup[] {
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
    groups.push({ key: `observed:${providerId}`, providerId, planName: '官方配额', windows });
  }
  return groups;
}

function TrayQuotas({
  subscriptions,
  emptyText,
}: {
  subscriptions: TrayQuotaGroup[];
  emptyText: string;
}) {
  const count = subscriptions.reduce((total, sub) => total + sub.windows.length, 0);
  const compact = subscriptions.length >= 3 || count >= 6;
  const viewport = useRef<HTMLElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [scrollable, setScrollable] = useState(false);

  useLayoutEffect(() => {
    const list = viewport.current!;
    const measure = () => setScrollable(list.scrollHeight > list.clientHeight);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(list);
    observer.observe(content.current!);
    return () => observer.disconnect();
  }, []);

  return (
    <>
      <div className={`${quotaColumns} shrink-0 pt-2.5 pb-1 text-[10.5px] text-[var(--text-secondary)]`}>
        <h2 className="flex items-center gap-1.5">
          <span className="text-[12px] font-semibold text-[var(--text-primary)]">订阅配额</span>
          {count > 0 && <span>{count} 项{scrollable && ' · 可滚动'}</span>}
        </h2>
        {count > 0 && (
          <>
            <span className="text-right">剩余</span>
            <span className="text-right">距重置</span>
          </>
        )}
      </div>
      <section
        aria-label="订阅配额"
        ref={viewport}
        tabIndex={scrollable ? 0 : undefined}
        className="flex-1 min-h-0 overflow-y-auto tabular-nums -mr-2 pr-2 focus-visible:outline-[var(--accent-primary)]"
      >
        <div ref={content}>
          {count === 0 && <p className="py-2 text-[11px] text-[var(--text-muted)]">{emptyText}</p>}
          {subscriptions.map(({ key, providerId, planName, windows }) => (
            <div key={key} className={`border-t first:border-0 border-[var(--border-subtle)] ${compact ? 'py-[2px]' : 'py-1.5 first:pt-1'}`}>
              <div className="flex items-center gap-1.5 text-[11.5px] sticky top-0 bg-[var(--bg-canvas)]">
                <span
                  className="w-2 h-2 rounded-full shrink-0"
                  style={{ backgroundColor: providerAccentColor(providerId) }}
                />
                <span className="font-semibold truncate">{providerDisplayName(providerId)}</span>
                <span className="text-[var(--text-secondary)] truncate" title={planName}>
                  {planName}
                </span>
              </div>
              {windows.map((win) => {
                const remaining = Number(remainingPercentFromUsed(win.used_percent).toFixed(1));
                const color = quotaSeverityColor(win.used_percent, win.alert_level);
                return (
                  <div key={win.window_id} className={`${quotaColumns} text-[11px] ${compact ? 'min-h-[19px]' : 'min-h-[21px]'}`}>
                    <div className="grid grid-cols-[105px_1fr] gap-2 items-center">
                      <span className="text-[var(--text-secondary)] [overflow-wrap:anywhere]" title={win.label}>
                        {quotaLabel(win.label)}
                      </span>
                      <div
                        role="meter"
                        aria-label={`${providerDisplayName(providerId)} · ${planName} · ${win.label} 剩余`}
                        aria-valuenow={remaining}
                        aria-valuemin={0}
                        aria-valuemax={100}
                      >
                        <InlineProgressBar percent={remaining} accentColor={color} heightPx={5} />
                      </div>
                    </div>
                    <span className="text-right font-semibold" style={{ color: remaining <= 20 ? color : undefined }}>
                      {remaining}%
                    </span>
                    <span className="text-right text-[var(--text-secondary)]">{quotaResetText(win)}</span>
                  </div>
                );
              })}
            </div>
          ))}
        </div>
      </section>
    </>
  );
}

function TraySessions({
  sessions,
  currency,
  rate,
}: {
  sessions: ActiveSessionSummary[];
  currency: CurrencyCode;
  rate: string;
}) {
  return (
    <section className="shrink-0 border-t border-[var(--border-subtle)]">
      <h2 className="flex h-[22px] items-center text-[11px] font-semibold text-[var(--text-secondary)]">
        活跃会话（15m）
      </h2>
      {sessions.length === 0 && (
        <p className="pb-2 text-[11px] text-[var(--text-muted)]">暂无活跃会话</p>
      )}
      {sessions.slice(0, 2).map((session) => {
        const isLive = session.activity_state === 'active';
        return (
          <button
            key={`${session.provider_id}-${session.session_key}`}
            type="button"
            onClick={() => {
              void ipc.openMainWorkspace('overview', session.provider_id);
            }}
            className="row-interactive h-[35px] w-full text-left px-1.5 rounded-lg flex items-center justify-between gap-2 cursor-pointer"
            title="点击打开主工作台查看该模型提供商实时用量"
          >
            <div className="min-w-0 flex items-center gap-1.5">
              <span
                className={`inline-block w-1.5 h-1.5 rounded-full shrink-0 ${isLive ? 'collector-dot-live' : ''}`}
                style={{
                  backgroundColor: isLive ? 'var(--accent-emerald)' : 'var(--text-muted)',
                }}
              />
              <div className="min-w-0">
                <div className="text-[11px] font-medium truncate" title={formatSessionDisplayName(session)}>
                  {formatSessionDisplayName(session)}
                </div>
                <div className="text-[10px] truncate" style={{ color: 'var(--text-muted)' }} title={session.model_id}>
                  {providerDisplayName(session.provider_id)} · {session.model_id} ·{' '}
                  {formatRelativeTime(session.last_active_at_ms)}
                </div>
              </div>
            </div>
            <div className="shrink-0 text-right tabular-nums">
              <div className="text-[11px] font-medium">
                {formatTokens(session.total_tokens)}
              </div>
              <div className="text-[10px]" style={{ color: 'var(--text-muted)' }}>
                {formatCost(session.estimated_cost_micro_usd, currency, rate)}
              </div>
            </div>
          </button>
        );
      })}
    </section>
  );
}
