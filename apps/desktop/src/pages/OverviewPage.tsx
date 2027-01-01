import { Fragment, useCallback, useMemo, useState } from 'react';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useShallow } from 'zustand/react/shallow';
import type { EChartsOption } from 'echarts';
import { AnimatedNumber } from '../components/AnimatedNumber';
import { TodayCost, TodayTokens } from '../components/TodayMetric';
import { PageHeader } from '../components/PageLayout';
import { EChartBox } from '../components/EChartBox';
import { InlineProgressBar } from '../components/InlineProgressBar';
import { LiveSpeedBadge } from '../components/LiveSpeedBadge';
import { useChartTheme } from '../lib/chartTheme';
import {
  OTHER_SERIES_COLOR,
  buildModelSeriesColorMap,
  formatBucketInTz,
  formatCost,
  formatExactInt,
  formatPercent,
  formatRelativeTime,
  formatSessionDisplayName,
  formatTokens,
  formatTps,
  providerAccentColor,
  providerDisplayName,
  quotaSeverityColor,
  remainingPercentFromUsed,
} from '../lib/format';
import { ipc } from '../lib/ipc';
import { quotaLabel } from '../lib/quota';
import {
  computeTimeRange,
  getPresetDateInputs,
  useWorkspaceStore,
} from '../stores/workspaceStore';
import type { AnalyticsFilter, TrendSeries } from '../types/ipc';
import { CLOCK_REFRESH_MS } from '../lib/liveRefresh';

export type PulseGroupBy = 'model' | 'provider';
export const OVERVIEW_PULSE_GROUP_BY_KEY = 'tokenvane.overview.pulse_group_by';

const PULSE_OTHER_COLOR = OTHER_SERIES_COLOR;
const MAX_MODEL_SERIES = 6;
const MAX_OTHER_TOOLTIP_ITEMS = 6;

export interface OtherModelBreakdownItem {
  name: string;
  values: number[];
}

export function formatPulseTooltipHtml(
  rawParams: unknown,
  tooltipBorder: string,
  otherModelBreakdown: ReadonlyArray<OtherModelBreakdownItem>
): string {
  const list = Array.isArray(rawParams) ? rawParams : [rawParams];
  const first = list[0] as { axisValueLabel?: unknown; dataIndex?: unknown } | undefined;
  const header = escapeHtml(String(first?.axisValueLabel ?? ''));
  const activeItems: Array<{
    color: string;
    name: string;
    seriesId: string;
    dataIndex: number | null;
    value: number;
  }> = [];

  for (const raw of list) {
    const item = raw as {
      color?: unknown;
      seriesId?: unknown;
      seriesName?: unknown;
      dataIndex?: unknown;
      value?: unknown;
    };
    const val = typeof item.value === 'number' ? item.value : Number(item.value ?? 0);
    if (!Number.isFinite(val) || val <= 0) continue;
    const rawIdx = item.dataIndex ?? first?.dataIndex;
    const dataIndex =
      typeof rawIdx === 'number' && Number.isInteger(rawIdx) && rawIdx >= 0 ? rawIdx : null;
    activeItems.push({
      color: typeof item.color === 'string' ? item.color : PULSE_OTHER_COLOR,
      name: String(item.seriesName ?? ''),
      seriesId: String(item.seriesId ?? ''),
      dataIndex,
      value: val,
    });
  }

  if (activeItems.length === 0) {
    return `<div style="font-weight:600;margin-bottom:2px">${header}</div><div style="opacity:0.75">0</div>`;
  }

  const rows: string[] = [];
  for (const entry of activeItems) {
    const dot = `<span style="display:inline-block;width:8px;height:8px;border-radius:999px;background:${escapeHtml(entry.color)};margin-right:6px"></span>`;
    rows.push(
      `<div style="display:flex;align-items:center;justify-content:space-between;gap:14px">${dot}<span style="flex:1">${escapeHtml(entry.name)}</span><strong style="font-variant-numeric:tabular-nums">${formatTokens(entry.value)}</strong></div>`
    );

    const isOtherSeries = entry.seriesId === 'pulse-model-other' || entry.name === '其他模型';
    if (isOtherSeries && entry.dataIndex !== null && otherModelBreakdown.length > 0) {
      const idx = entry.dataIndex;
      const contributors = otherModelBreakdown
        .map((item) => ({ name: item.name, value: item.values[idx] ?? 0 }))
        .filter((item) => item.value > 0)
        .sort((a, b) => b.value - a.value);
      const visible =
        contributors.length > MAX_OTHER_TOOLTIP_ITEMS
          ? contributors.slice(0, MAX_OTHER_TOOLTIP_ITEMS - 1)
          : contributors;
      for (const sub of visible) {
        rows.push(
          `<div style="display:flex;align-items:center;justify-content:space-between;gap:14px;padding-left:14px;font-size:11px;opacity:0.82"><span>· ${escapeHtml(sub.name)}</span><span style="font-variant-numeric:tabular-nums">${formatTokens(sub.value)}</span></div>`
        );
      }
      if (contributors.length > MAX_OTHER_TOOLTIP_ITEMS) {
        const restCount = contributors.length - (MAX_OTHER_TOOLTIP_ITEMS - 1);
        const restTokens = contributors
          .slice(MAX_OTHER_TOOLTIP_ITEMS - 1)
          .reduce((acc, item) => acc + item.value, 0);
        rows.push(
          `<div style="display:flex;align-items:center;justify-content:space-between;gap:14px;padding-left:14px;font-size:11px;opacity:0.72"><span>· 其余 ${restCount} 款</span><span style="font-variant-numeric:tabular-nums">${formatTokens(restTokens)}</span></div>`
        );
      }
    }
  }

  if (activeItems.length > 1) {
    const sum = activeItems.reduce((acc, entry) => acc + entry.value, 0);
    rows.push(
      `<div style="display:flex;align-items:center;justify-content:space-between;gap:14px;border-top:1px solid ${escapeHtml(tooltipBorder)};margin-top:4px;padding-top:4px"><strong>合计</strong><strong style="font-variant-numeric:tabular-nums">${formatTokens(sum)}</strong></div>`
    );
  }
  return `<div style="font-weight:600;margin-bottom:4px">${header}</div>${rows.join('')}`;
}

const PULSE_GROUP_OPTIONS: ReadonlyArray<{ id: PulseGroupBy; label: string }> = [
  { id: 'model', label: '按模型' },
  { id: 'provider', label: '按提供商' },
];

function loadStoredPulseGroupBy(): PulseGroupBy {
  try {
    if (typeof window === 'undefined' || typeof window.localStorage === 'undefined') {
      return 'model';
    }
    return window.localStorage.getItem(OVERVIEW_PULSE_GROUP_BY_KEY) === 'provider'
      ? 'provider'
      : 'model';
  } catch {
    return 'model';
  }
}

function saveStoredPulseGroupBy(mode: PulseGroupBy): void {
  try {
    if (typeof window !== 'undefined' && typeof window.localStorage !== 'undefined') {
      window.localStorage.setItem(OVERVIEW_PULSE_GROUP_BY_KEY, mode);
    }
  } catch {
    // Ignore storage errors in restricted environments
  }
}

function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function alignSeriesValues(series: TrendSeries, buckets: number[]): number[] {
  const byBucket = new Map(series.points.map((pt) => [pt.bucket_start_ms, pt.tokens]));
  return buckets.map((ts) => byBucket.get(ts) ?? 0);
}

function DeltaBadge({ pct, prefix = '较昨日同期' }: { pct: number | null | undefined; prefix?: string }) {
  if (pct === null || pct === undefined || !Number.isFinite(pct)) {
    return (
      <span className="text-[11px] tabular-nums" style={{ color: 'var(--text-muted)' }}>
        {prefix} —
      </span>
    );
  }
  const positive = pct >= 0;
  const sign = positive ? '+' : '';
  return (
    <span
      className="text-[11px] font-medium tabular-nums"
      style={{ color: positive ? 'var(--accent-emerald)' : 'var(--accent-rose)' }}
    >
      {prefix} {sign}
      {pct.toFixed(1)}%
    </span>
  );
}

export function OverviewPage() {
  const {
    providerFilter,
    deviceFilter,
    currency,
    usdToCnyRate,
    tzOffsetMinutes,
    windowVisible,
    setActivePage,
  } = useWorkspaceStore(
    useShallow((s) => ({
      providerFilter: s.providerFilter,
      deviceFilter: s.deviceFilter,
      currency: s.currency,
      usdToCnyRate: s.usdToCnyRate,
      tzOffsetMinutes: s.tzOffsetMinutes,
      windowVisible: s.windowVisible,
      setActivePage: s.setActivePage,
    }))
  );
  const chartTheme = useChartTheme();
  const [showIdleProviders, setShowIdleProviders] = useState(false);
  const [pulseGroupBy, setPulseGroupBy] = useState<PulseGroupBy>(() => loadStoredPulseGroupBy());
  const [hiddenPulseSeries, setHiddenPulseSeries] = useState<Record<string, boolean>>({});

  const handlePulseGroupByChange = useCallback((next: PulseGroupBy) => {
    saveStoredPulseGroupBy(next);
    setPulseGroupBy(next);
    setHiddenPulseSeries({});
  }, []);

  const togglePulseSeries = useCallback((name: string) => {
    setHiddenPulseSeries((prev) => ({ ...prev, [name]: !prev[name] }));
  }, []);

  const todayDateStr = useMemo(() => getPresetDateInputs('today').start, []);

  const { data, isLoading } = useQuery({
    queryKey: ['overview', 'today', providerFilter, deviceFilter, tzOffsetMinutes],
    queryFn: () => {
      const range = computeTimeRange('today');
      const filter: AnalyticsFilter = {
        start_ms: range.start_ms,
        end_ms: range.end_ms,
        provider_id: providerFilter === 'all' ? null : providerFilter,
        device_id: deviceFilter === 'all' ? null : deviceFilter,
        tz_offset_minutes: tzOffsetMinutes,
        all_time: false,
      };
      return ipc.getOverview(filter);
    },
    placeholderData: keepPreviousData,
    refetchInterval: windowVisible ? CLOCK_REFRESH_MS : false,
  });


  const percentFormatter = useCallback((value: number) => formatPercent(value, true), []);

  const pulsePoints = useMemo(
    () =>
      data?.today_hourly_pulse && data.today_hourly_pulse.length > 0
        ? data.today_hourly_pulse
        : (data?.series ?? []),
    [data]
  );

  const pulseBuckets = useMemo(() => {
    if (pulsePoints.length > 0) {
      return pulsePoints.map((pt) => pt.bucket_start_ms);
    }
    const candidate =
      pulseGroupBy === 'model'
        ? data?.today_hourly_model_series?.[0]
        : (data?.today_hourly_provider_series?.[0] ?? data?.provider_series?.[0]);
    if (candidate && candidate.points.length > 0) {
      return candidate.points.map((pt) => pt.bucket_start_ms);
    }
    return (data?.series ?? []).map((pt) => pt.bucket_start_ms);
  }, [pulsePoints, pulseGroupBy, data]);

  const { seriesDefs: pulseSeriesDefs, otherModelBreakdown } = useMemo(() => {
    if (pulseGroupBy === 'provider') {
      const source = (
        data?.today_hourly_provider_series && data.today_hourly_provider_series.length > 0
          ? data.today_hourly_provider_series
          : (data?.provider_series ?? [])
      ).filter((s) => s.total_tokens > 0);
      return {
        seriesDefs: source
          .map((item) => ({
            id: `pulse-provider-${item.key}`,
            name: providerDisplayName(item.key),
            color: providerAccentColor(item.key),
            values: alignSeriesValues(item, pulseBuckets),
          }))
          .filter((entry) => entry.values.some((v) => v > 0)),
        otherModelBreakdown: [] as OtherModelBreakdownItem[],
      };
    }

    const source = (data?.today_hourly_model_series ?? []).filter((s) => s.total_tokens > 0);
    const primarySource = source.slice(0, MAX_MODEL_SERIES);
    const modelColorMap = buildModelSeriesColorMap(primarySource);
    const primary = primarySource.map((item) => ({
      id: `pulse-model-${item.key}`,
      name: item.label || item.key,
      color: modelColorMap.get(item.key) ?? PULSE_OTHER_COLOR,
      values: alignSeriesValues(item, pulseBuckets),
    }));

    const rest = source.slice(MAX_MODEL_SERIES);
    const breakdown: OtherModelBreakdownItem[] = [];
    if (rest.length > 0) {
      const otherValues = pulseBuckets.map(() => 0);
      for (const item of rest) {
        const aligned = alignSeriesValues(item, pulseBuckets);
        breakdown.push({
          name: item.label || item.key,
          values: aligned,
        });
        for (let i = 0; i < aligned.length; i += 1) {
          otherValues[i] += aligned[i];
        }
      }
      primary.push({
        id: 'pulse-model-other',
        name: '其他模型',
        color: PULSE_OTHER_COLOR,
        values: otherValues,
      });
    }

    return {
      seriesDefs: primary.filter((entry) => entry.values.some((v) => v > 0)),
      otherModelBreakdown: breakdown,
    };
  }, [pulseGroupBy, data, pulseBuckets]);

  const hasPulseData = useMemo(
    () => pulseSeriesDefs.some((entry) => entry.values.some((v) => v > 0)),
    [pulseSeriesDefs]
  );

  const pulseChartOption = useMemo<EChartsOption>(() => {
    const xLabels = pulseBuckets.map((ts) =>
      formatBucketInTz(ts, 'hour_only', tzOffsetMinutes)
    );

    const legendSelected: Record<string, boolean> = {};
    for (const entry of pulseSeriesDefs) {
      legendSelected[entry.name] = !hiddenPulseSeries[entry.name];
    }

    return {
      backgroundColor: 'transparent',
      animationDuration: 260,
      tooltip: {
        trigger: 'axis',
        axisPointer: { type: 'shadow' },
        backgroundColor: chartTheme.tooltipBg,
        borderColor: chartTheme.tooltipBorder,
        textStyle: { color: chartTheme.tooltipText, fontSize: 12 },
        formatter: (rawParams: unknown) =>
          formatPulseTooltipHtml(rawParams, chartTheme.tooltipBorder, otherModelBreakdown),
      },
      legend: {
        show: false,
        selected: legendSelected,
      },
      grid: { top: 12, right: 16, bottom: 22, left: 10, containLabel: true },
      xAxis: {
        type: 'category',
        data: xLabels,
        axisLine: { lineStyle: { color: chartTheme.axisLineColor } },
        axisLabel: { color: chartTheme.textMuted, fontSize: 10.5 },
        axisTick: { show: false },
      },
      yAxis: {
        type: 'value',
        splitLine: { lineStyle: { color: chartTheme.splitLineColor, type: 'dashed' } },
        axisLabel: {
          color: chartTheme.textMuted,
          fontSize: 10.5,
          formatter: (val: number) => formatTokens(val),
        },
      },
      series: pulseSeriesDefs.map((entry) => ({
        id: entry.id,
        name: entry.name,
        type: 'bar' as const,
        stack: 'today-hourly',
        barMaxWidth: 20,
        barCategoryGap: '28%',
        itemStyle: {
          color: entry.color,
          borderColor: chartTheme.canvasBg,
          borderWidth: 1,
          borderRadius: [4, 4, 0, 0],
        },
        data: entry.values,
      })),
    };
  }, [pulseBuckets, pulseSeriesDefs, hiddenPulseSeries, otherModelBreakdown, tzOffsetMinutes, chartTheme]);

  const liveSessions = data?.active_sessions ?? [];
  const activeCount = liveSessions.filter((s) => s.activity_state === 'active').length;
  const recentCount = liveSessions.length - activeCount;

  // Providers with nothing to report stay folded away, unless that would leave the table empty.
  const allProviders = data?.providers ?? [];
  const activeProviders = allProviders.filter(
    (row) =>
      row.today_tokens > 0 ||
      row.month_tokens > 0 ||
      row.quota_windows.length > 0 ||
      Boolean(row.last_error)
  );
  const idleProviderCount =
    activeProviders.length > 0 ? allProviders.length - activeProviders.length : 0;
  const visibleProviders =
    showIdleProviders || activeProviders.length === 0 ? allProviders : activeProviders;

  const todayRequests = data?.today_requests ?? data?.total_requests ?? 0;
  const todayCacheRatio = data?.today_cache_hit_ratio ?? data?.cache_hit_ratio ?? 0;
  const todayTokensDelta =
    data?.today_tokens_delta_pct !== undefined
      ? data.today_tokens_delta_pct
      : (data?.tokens_delta_pct ?? null);
  const todayCostDelta =
    data?.today_cost_delta_pct !== undefined
      ? data.today_cost_delta_pct
      : (data?.cost_delta_pct ?? null);

  return (
    <div className="space-y-4">
      <PageHeader title="今日实时概览" meta={<span>今日实时 · {todayDateStr}</span>}>
        <button
          type="button"
          onClick={() => setActivePage('trends')}
          className="btn-interactive px-3 py-1.5 text-[12px] rounded-lg cursor-pointer whitespace-nowrap"
          style={{
            border: '1px solid var(--border-subtle)',
            color: 'var(--text-secondary)',
          }}
        >
          查看趋势分析 →
        </button>
      </PageHeader>

      {/* Today at a glance: headline tokens with supporting numbers, next to the hourly pulse */}
      <section className="grid grid-cols-1 lg:grid-cols-12 gap-4">
        <div className="lg:col-span-5 xl:col-span-4 surface-card hero-card p-5 flex flex-col justify-between gap-5">
          <div>
            <div className="text-[12.5px]" style={{ color: 'var(--text-secondary)' }}>
              今日 Token 消耗
            </div>
            <div className="mt-2 hero-value">
              <TodayTokens value={data?.today_tokens} />
            </div>
            <div className="mt-1.5 text-[11px] tabular-nums" style={{ color: 'var(--text-muted)' }}>
              {formatExactInt(todayRequests)} 次请求 · <DeltaBadge pct={todayTokensDelta} />
            </div>
          </div>

          <dl className="hero-facts">
            <div>
              <dt>今日 API 等效费用 ({currency})</dt>
              <dd>
                <strong>
                  <TodayCost value={data?.today_cost_micro_usd} currency={currency} rate={usdToCnyRate} />
                </strong>
                <DeltaBadge pct={todayCostDelta} />
              </dd>
            </div>
            <div>
              <dt>今日缓存命中率</dt>
              <dd>
                <strong>
                  {isLoading && !data ? (
                    '…'
                  ) : (
                    <AnimatedNumber value={todayCacheRatio} formatter={percentFormatter} />
                  )}
                </strong>
              </dd>
            </div>
            <div>
              <dt>实时生成速率</dt>
              <dd>
                <LiveSpeedBadge
                  activeSessions={data?.active_sessions}
                  liveModelSpeeds={data?.live_model_speeds}
                  align="right"
                  placement="bottom"
                  className="cursor-default"
                >
                  {(breakdown) => (
                    <strong
                      data-testid="overview-live-tps"
                      style={{
                        color:
                          breakdown.primaryTps !== null ? 'var(--text-primary)' : 'var(--text-muted)',
                      }}
                    >
                      {breakdown.primaryTps !== null ? formatTps(breakdown.primaryTps) : '空闲'}
                    </strong>
                  )}
                </LiveSpeedBadge>
                <span>
                  均值 {formatTps(data?.avg_output_tps ?? 0)} · 峰值{' '}
                  {formatTps(data?.peak_output_tps ?? 0)}
                </span>
              </dd>
            </div>
          </dl>
        </div>

        <div className="lg:col-span-7 xl:col-span-8 surface-card p-5 flex flex-col min-w-0">
          <div className="flex flex-wrap items-center justify-between gap-3 mb-3">
            <div className="flex items-center gap-2">
              <h2 className="section-title">今日 24h 分时活跃度</h2>
              <span
                className="px-1.5 py-0.5 text-[10.5px] rounded-md tabular-nums"
                style={{
                  backgroundColor: 'var(--bg-hover)',
                  color: 'var(--text-muted)',
                }}
              >
                按小时
              </span>
            </div>
            <div className="flex items-center gap-2">
              <div className="seg-group" role="group" aria-label="分时活跃度分类">
                {PULSE_GROUP_OPTIONS.map((opt) => {
                  const active = pulseGroupBy === opt.id;
                  return (
                    <button
                      key={opt.id}
                      type="button"
                      aria-pressed={active}
                      data-active={active}
                      onClick={() => handlePulseGroupByChange(opt.id)}
                      className="seg-pill px-2.5 py-0.5 text-[11px] cursor-pointer whitespace-nowrap"
                      style={{
                        color: active ? 'var(--accent-tonal-text)' : 'var(--text-secondary)',
                        fontWeight: active ? 500 : 400,
                      }}
                    >
                      {opt.label}
                    </button>
                  );
                })}
              </div>
              <button
                type="button"
                onClick={() => setActivePage('trends')}
                className="btn-interactive px-2 py-0.5 rounded-md text-[11px] cursor-pointer whitespace-nowrap"
                style={{ color: 'var(--text-secondary)' }}
              >
                跨日趋势对比 →
              </button>
            </div>
          </div>

          {hasPulseData ? (
            <div className="flex flex-col min-w-0">
              {pulseSeriesDefs.length > 0 && (
                <div
                  data-testid="overview-pulse-legend"
                  className="flex flex-wrap items-center justify-end gap-x-3.5 gap-y-1 mb-1.5"
                >
                  {pulseSeriesDefs.map((entry) => {
                    const hidden = Boolean(hiddenPulseSeries[entry.name]);
                    return (
                      <button
                        key={entry.id}
                        type="button"
                        aria-pressed={!hidden}
                        onClick={() => togglePulseSeries(entry.name)}
                        title={entry.name}
                        className="inline-flex items-center gap-1.5 max-w-full rounded px-1 py-0.5 text-[11.5px] leading-tight transition-opacity cursor-pointer hover:bg-[var(--surface-tonal-hover)]"
                        style={{
                          color: hidden ? 'var(--text-muted)' : 'var(--text-secondary)',
                          opacity: hidden ? 0.5 : 1,
                        }}
                      >
                        <span
                          className="inline-block w-2.5 h-1.5 rounded-[2px] shrink-0"
                          style={{
                            backgroundColor: hidden ? 'var(--text-muted)' : entry.color,
                          }}
                        />
                        <span
                          className={`truncate max-w-[180px] ${hidden ? 'line-through' : ''}`}
                        >
                          {entry.name}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
              <EChartBox option={pulseChartOption} height={230} />
            </div>
          ) : (
            <div
              className="flex-1 min-h-[180px] flex flex-col items-center justify-center text-[12px] gap-2"
              style={{ color: 'var(--text-muted)' }}
            >
              <span>等待今日分时脉冲</span>
              <button
                type="button"
                onClick={() => setActivePage('sources')}
                className="btn-interactive px-2.5 py-1 rounded-lg text-[11.5px] underline cursor-pointer"
                style={{ color: 'var(--text-secondary)' }}
              >
                前往数据源与合规
              </button>
            </div>
          )}
        </div>
      </section>

      {/* Mid 2-Column Live Breakdown: Today Provider/Model Share + 15m Active Sessions */}
      <section className="grid grid-cols-1 lg:grid-cols-12 gap-4">
        {/* Left: Today Token Share Table & Top 3 Models */}
        <div className="lg:col-span-5 surface-card p-5 space-y-4">
          <div className="space-y-2.5">
            <div className="flex items-center justify-between text-[12px]">
              <span className="section-title">今日 Token 占比</span>
              <span className="text-[11px] tabular-nums" style={{ color: 'var(--text-muted)' }}>
                {(data?.provider_shares ?? []).length} 个活跃源
              </span>
            </div>

            {(data?.provider_shares ?? []).length > 0 ? (
              <>
                <div
                  className="progress-fill h-2.5 w-full rounded-full overflow-hidden flex"
                  style={{ backgroundColor: 'var(--bg-hover)' }}
                >
                  {(data?.provider_shares ?? []).map((share) => (
                    <div
                      key={share.key}
                      style={{
                        width: `${Math.max(1.5, share.token_share_percent)}%`,
                        backgroundColor: providerAccentColor(share.key),
                      }}
                      title={`${providerDisplayName(share.key)}: ${share.token_share_percent.toFixed(1)}% · ${formatCost(share.cost_micro_usd, currency, usdToCnyRate)}`}
                    />
                  ))}
                </div>

                <table className="w-full border-collapse text-[11.5px] tabular-nums">
                  <thead>
                    <tr
                      className="text-[10.5px]"
                      style={{
                        color: 'var(--text-muted)',
                        borderBottom: '1px solid var(--border-subtle)',
                      }}
                    >
                      <th className="py-1 text-left font-normal">提供商</th>
                      <th className="py-1 px-2 text-right font-normal">Token 占比</th>
                      <th className="py-1 text-right font-normal">API 等效费用</th>
                    </tr>
                  </thead>
                  <tbody>
                    {(data?.provider_shares ?? []).slice(0, 6).map((share) => (
                      <tr key={share.key}>
                        <td className="py-1 pr-2">
                          <span className="inline-flex items-center gap-1.5 min-w-0">
                            <span
                              className="inline-block w-2 h-2 rounded-full shrink-0"
                              style={{ backgroundColor: providerAccentColor(share.key) }}
                            />
                            <span className="truncate" style={{ color: 'var(--text-secondary)' }}>
                              {providerDisplayName(share.key)}
                            </span>
                          </span>
                        </td>
                        <td className="py-1 px-2 text-right font-medium">
                          {share.token_share_percent.toFixed(1)}%
                        </td>
                        <td
                          className="py-1 text-right"
                          style={{ color: 'var(--text-secondary)' }}
                        >
                          {formatCost(share.cost_micro_usd, currency, usdToCnyRate)}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </>
            ) : (
              <div className="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                等待今日用量写入
              </div>
            )}
          </div>

          <div
            className="pt-3 space-y-2"
            style={{ borderTop: '1px solid var(--border-subtle)' }}
          >
            <div className="flex items-center justify-between text-[11.5px]">
              <span className="font-medium" style={{ color: 'var(--text-secondary)' }}>
                今日主力模型 Top 3
              </span>
              <span className="text-[10.5px]" style={{ color: 'var(--text-muted)' }}>
                Token 占比 · 等效费用
              </span>
            </div>
            {(data?.top_model_shares ?? []).slice(0, 3).map((model) => (
              <div key={model.key} className="space-y-1 text-[11px] tabular-nums">
                <div className="flex items-center justify-between gap-2">
                  <span className="font-mono truncate" style={{ color: 'var(--text-primary)' }} title={model.label}>
                    {model.label}
                  </span>
                  <span className="shrink-0" style={{ color: 'var(--text-muted)' }}>
                    {model.token_share_percent.toFixed(1)}% ·{' '}
                    {formatCost(model.cost_micro_usd, currency, usdToCnyRate)}
                  </span>
                </div>
                <InlineProgressBar
                  percent={model.token_share_percent}
                  accentColor="var(--accent-primary)"
                  heightPx={3}
                />
              </div>
            ))}
            {(data?.top_model_shares ?? []).length === 0 && (
              <div className="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                等待模型调用记录
              </div>
            )}
          </div>
        </div>

        {/* Right: Active & Recent Sessions (15m Window) */}
        <div className="lg:col-span-7 surface-card p-5 flex flex-col min-w-0">
          <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 pb-2.5">
            <div className="flex flex-wrap items-center gap-2 min-w-0">
              {activeCount > 0 && (
                <span
                  className="inline-block w-2 h-2 rounded-full shrink-0 collector-dot-live"
                  style={{ backgroundColor: 'var(--accent-emerald)' }}
                  aria-hidden="true"
                />
              )}
              <span className="section-title whitespace-nowrap shrink-0">活跃与近期会话（15m）</span>
              <span
                className="px-1.5 py-0.5 rounded-md text-[10.5px] tabular-nums whitespace-nowrap shrink-0"
                style={{
                  backgroundColor: 'var(--bg-hover)',
                  color: 'var(--text-secondary)',
                }}
              >
                {activeCount} 活跃
              </span>
              {recentCount > 0 && (
                <span
                  className="px-1.5 py-0.5 rounded-md text-[10.5px] tabular-nums whitespace-nowrap shrink-0"
                  style={{
                    backgroundColor: 'var(--bg-hover)',
                    color: 'var(--text-muted)',
                  }}
                >
                  {recentCount} 近期
                </span>
              )}
            </div>

            <LiveSpeedBadge
              activeSessions={data?.active_sessions}
              liveModelSpeeds={data?.live_model_speeds}
              align="right"
              placement="bottom"
              className="tabular-nums cursor-default whitespace-nowrap shrink-0"
            >
              {(breakdown) => (
                <span
                  className="text-[11.5px] font-medium"
                  style={{ color: 'var(--text-secondary)' }}
                >
                  实时速率{' '}
                  <strong style={{ color: 'var(--text-primary)' }}>
                    {formatTps(breakdown.primaryTps)}
                  </strong>
                  {breakdown.isMultiModel ? ` (${breakdown.items.length} 模型均值)` : ''}
                </span>
              )}
            </LiveSpeedBadge>
          </div>

          {liveSessions.length > 0 ? (
            <div
              className="divide-y max-h-[244px] overflow-y-auto pr-1"
              style={{ borderTop: '1px solid var(--border-subtle)' }}
            >
              {liveSessions.map((session) => {
                const isLive = session.activity_state === 'active';
                return (
                  <div
                    key={`${session.provider_id}-${session.session_key}`}
                    className="py-2 flex items-center justify-between gap-3 text-[12px]"
                    style={{ borderColor: 'var(--border-subtle)' }}
                  >
                    <div className="min-w-0 flex items-start gap-2.5">
                      <span
                        className={`mt-1.5 inline-block w-2 h-2 rounded-full shrink-0 ${isLive ? 'collector-dot-live' : ''}`}
                        style={{
                          backgroundColor: isLive ? 'var(--accent-emerald)' : 'var(--text-muted)',
                        }}
                      />
                      <div className="min-w-0">
                        <div className="flex items-center gap-2 min-w-0">
                          <span className="font-medium truncate" title={formatSessionDisplayName(session)}>
                            {formatSessionDisplayName(session)}
                          </span>
                          <span
                            className="text-[10px] px-1.5 py-0.2 rounded-md shrink-0"
                            style={{
                              backgroundColor: 'var(--bg-hover)',
                              color: isLive
                                ? 'var(--text-secondary)'
                                : 'var(--text-muted)',
                            }}
                          >
                            {isLive ? '活跃中' : '近期'}
                          </span>
                        </div>
                        <div
                          className="text-[11px] flex items-center gap-2 truncate tabular-nums"
                          style={{ color: 'var(--text-muted)' }}
                        >
                          <span className="truncate" title={session.model_id}>
                            {providerDisplayName(session.provider_id)} · {session.model_id}
                          </span>
                          {session.project_label && (
                            <>
                              <span>·</span>
                              <span className="truncate" title={session.project_label}>{session.project_label}</span>
                            </>
                          )}
                          <span>·</span>
                          <span>{session.request_count} 次请求</span>
                        </div>
                      </div>
                    </div>

                    <div className="shrink-0 text-right tabular-nums">
                      <div className="text-[12px] font-medium">
                        {formatTokens(session.total_tokens)}{' '}
                        <span style={{ color: 'var(--text-muted)' }}>
                          ({formatCost(session.estimated_cost_micro_usd, currency, usdToCnyRate)})
                        </span>
                      </div>
                      <div className="text-[10.5px]" style={{ color: 'var(--text-muted)' }}>
                        {formatTps(session.latest_output_tps)} ·{' '}
                        {formatRelativeTime(session.last_active_at_ms)}
                      </div>
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div
              className="py-10 text-center text-[12px]"
              style={{
                borderTop: '1px solid var(--border-subtle)',
                color: 'var(--text-muted)',
              }}
            >
              等待活跃会话
            </div>
          )}
        </div>
      </section>

      {/* Bottom Flat Provider Summary Table */}
      <section className="surface-card p-5">
        <div className="flex items-center justify-between mb-3">
          <h2 className="section-title">模型提供商运行与消耗</h2>
          {idleProviderCount > 0 && (
            <button
              type="button"
              aria-expanded={showIdleProviders}
              onClick={() => setShowIdleProviders((v) => !v)}
              className="btn-interactive px-2.5 py-1 text-[11.5px] rounded-lg cursor-pointer"
              style={{ color: 'var(--text-secondary)' }}
            >
              {showIdleProviders ? '收起本月无用量的提供商' : `显示 ${idleProviderCount} 个本月无用量的提供商`}
            </button>
          )}
        </div>

        <div className="overflow-x-auto">
          <table className="workspace-table w-full border-collapse text-left">
            <thead>
              <tr
                className="text-[11px] font-medium uppercase tracking-wider"
                style={{
                  color: 'var(--text-muted)',
                  borderBottom: '1px solid var(--border-hairline)',
                }}
              >
                <th className="py-2 pr-4">模型提供商</th>
                <th className="py-2 px-3 text-right">今日用量 / 费用</th>
                <th className="py-2 px-3 text-right">本月用量 / 费用</th>
                <th className="py-2 px-3 text-right">缓存命中率</th>
                <th className="py-2 px-3 w-[270px]">配额窗口</th>
                <th className="py-2 pl-3 pr-5 text-right">最近活跃</th>
              </tr>
            </thead>
            <tbody>
              {visibleProviders.map((row) => (
                <tr
                  key={row.provider_id}
                  className="row-interactive"
                  style={{ borderBottom: '1px solid var(--border-hairline)' }}
                >
                  <td className="py-3 pr-4">
                    <div className="flex items-center gap-2">
                      <span
                        className="inline-block w-2 h-2 rounded-full shrink-0"
                        style={{ backgroundColor: providerAccentColor(row.provider_id) }}
                      />
                      <span className="font-medium">{providerDisplayName(row.provider_id)}</span>
                      {!row.enabled && (
                        <span
                          className="px-1.5 py-0.5 text-[10px] rounded-md"
                          style={{
                            backgroundColor: 'var(--bg-hover)',
                            color: 'var(--text-muted)',
                          }}
                        >
                          已停用
                        </span>
                      )}
                      {row.observable_steps > 0 && (
                        <span
                          className="px-1.5 py-0.5 text-[10px] rounded-md tabular-nums"
                          style={{
                            backgroundColor: 'var(--bg-hover)',
                            color: 'var(--text-secondary)',
                          }}
                          title="基于本地公开日志记录的可观测响应步数"
                        >
                          +{row.observable_steps} 步追踪
                        </span>
                      )}
                    </div>
                  </td>
                  <td className="py-3 px-3 text-right tabular-nums">
                    <div>
                      <TodayTokens value={row.today_tokens} />
                    </div>
                    <div className="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                      <TodayCost value={row.today_cost_micro_usd} currency={currency} rate={usdToCnyRate} />
                    </div>
                  </td>
                  <td className="py-3 px-3 text-right tabular-nums">
                    <div>{formatTokens(row.month_tokens)}</div>
                    <div className="text-[11px]" style={{ color: 'var(--text-muted)' }}>
                      {formatCost(row.month_cost_micro_usd, currency, usdToCnyRate)}
                    </div>
                  </td>
                  <td className="py-3 px-3 text-right tabular-nums">
                    {formatPercent(row.cache_hit_ratio, true)}
                  </td>
                  <td className="py-3 px-3">
                    {row.quota_windows.length > 0 ? (
                      <div className="grid grid-cols-[minmax(76px,92px)_minmax(48px,1fr)_minmax(72px,auto)] items-center gap-x-2.5 gap-y-1 whitespace-nowrap text-[11px] tabular-nums">
                        {row.quota_windows.map((win) => {
                          const remaining = remainingPercentFromUsed(win.used_percent);
                          return (
                            <Fragment key={win.label}>
                              <span
                                className="truncate"
                                style={{ color: 'var(--text-secondary)' }}
                                title={win.label}
                              >
                                {quotaLabel(win.label)}
                              </span>
                              <InlineProgressBar
                                percent={remaining}
                                accentColor={quotaSeverityColor(win.used_percent)}
                                heightPx={4}
                              />
                              <span className="text-right">剩余 {remaining.toFixed(1)}%</span>
                            </Fragment>
                          );
                        })}
                      </div>
                    ) : (
                      <span className="text-[11.5px]" style={{ color: 'var(--text-muted)' }}>
                        按实测消耗统计
                      </span>
                    )}
                  </td>
                  <td
                    className="py-3 pl-3 pr-5 text-right text-[12px] tabular-nums"
                    style={{ color: 'var(--text-secondary)' }}
                  >
                    <div>{formatRelativeTime(row.last_sync_at_ms)}</div>
                    {row.last_error && (
                      <div
                        className="text-[10.5px] truncate max-w-[160px]"
                        style={{ color: 'var(--accent-rose)' }}
                        title={row.last_error}
                      >
                        {row.last_error}
                      </div>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>
    </div>
  );
}
