import { useMemo, useState } from 'react';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useShallow } from 'zustand/react/shallow';
import type { EChartsOption } from 'echarts';
import { BarChart2, LineChart } from 'lucide-react';
import { EChartBox } from '../components/EChartBox';
import { PageHeader, Stat, StatStrip } from '../components/PageLayout';
import { TimeRangeControl } from '../components/TimeRangeControl';
import { useChartTheme } from '../lib/chartTheme';
import {
  MODEL_FALLBACK_PALETTE,
  TOKEN_TYPE_COLORS,
  buildModelSeriesColorMap,
  formatBucketInTz,
  formatCost,
  formatExactInt,
  formatPercent,
  formatTokens,
  providerAccentColor,
  resolveModelProviderId,
} from '../lib/format';
import { ipc } from '../lib/ipc';
import {
  buildCustomRangeKey,
  computeTimeRange,
  formatResolvedDateSpan,
  selectCustomRange,
  type TimePreset,
  useWorkspaceStore,
} from '../stores/workspaceStore';
import type { AnalyticsFilter, StackDimension, TrendGranularity } from '../types/ipc';
import { CLOCK_REFRESH_MS } from '../lib/liveRefresh';

type TrendMetric = 'tokens' | 'cost' | 'cache_hit' | 'requests';
type TrendChartStyle = 'bar' | 'line';

const GRANULARITIES: Array<{ id: TrendGranularity; label: string }> = [
  { id: 'auto', label: '自动' },
  { id: 'fifteen_minutes', label: '15m' },
  { id: 'hourly', label: '小时' },
  { id: 'daily', label: '天' },
  { id: 'weekly', label: '周' },
];

const GRANULARITY_LABELS: Record<TrendGranularity, string> = {
  auto: '自动',
  fifteen_minutes: '15 分钟',
  hourly: '小时',
  daily: '天',
  weekly: '周',
};

const DIMENSIONS: Array<{ id: StackDimension; label: string }> = [
  { id: 'provider', label: '按模型提供商' },
  { id: 'model', label: '按模型' },
  { id: 'token_type', label: '按 Token 类型' },
];

const METRICS: Array<{ id: TrendMetric; label: string }> = [
  { id: 'tokens', label: 'Token 消耗' },
  { id: 'cost', label: 'API 等效费用' },
  { id: 'cache_hit', label: '缓存命中率' },
  { id: 'requests', label: '请求频次' },
];

function resolveSeriesColor(
  dimension: StackDimension,
  key: string,
  index: number,
  providerId?: string | null
): string {
  if (dimension === 'provider') {
    return providerAccentColor(key);
  }
  if (dimension === 'token_type') {
    return TOKEN_TYPE_COLORS[key] ?? MODEL_FALLBACK_PALETTE[index % MODEL_FALLBACK_PALETTE.length];
  }
  const resolvedProvider = resolveModelProviderId(key, providerId);
  if (resolvedProvider) {
    return providerAccentColor(resolvedProvider);
  }
  return MODEL_FALLBACK_PALETTE[index % MODEL_FALLBACK_PALETTE.length];
}

/** Percent change, `null` when there is no baseline to compare against. */
export function percentChange(current: number, previous: number): number | null {
  if (!Number.isFinite(previous) || previous <= 0) return null;
  return ((current - previous) / previous) * 100;
}

/** Calendar-aligned previous comparison window for presets with an intuitive baseline. */
export function previousPeriodRange(
  preset: TimePreset,
  startMs: number,
  endMs: number,
  nowMs: number
): { start_ms: number; end_ms: number } | null {
  if (preset === 'all' || preset === 'custom') return null;

  const effectiveEnd = Math.max(startMs, Math.min(endMs, nowMs));
  const startDate = new Date(startMs);
  const endDate = new Date(effectiveEnd);

  if (preset === 'today' || preset === '7d' || preset === '30d') {
    const shiftDays = preset === 'today' ? 1 : preset === '7d' ? 7 : 30;
    const prevStart = new Date(
      startDate.getFullYear(),
      startDate.getMonth(),
      startDate.getDate() - shiftDays,
      startDate.getHours(),
      startDate.getMinutes(),
      startDate.getSeconds(),
      startDate.getMilliseconds()
    ).getTime();
    const rawEnd = new Date(
      endDate.getFullYear(),
      endDate.getMonth(),
      endDate.getDate() - shiftDays,
      endDate.getHours(),
      endDate.getMinutes(),
      endDate.getSeconds(),
      endDate.getMilliseconds()
    ).getTime();
    return {
      start_ms: prevStart,
      end_ms: Math.min(startMs - 1, Math.max(prevStart, rawEnd)),
    };
  }

  // preset === 'month': compare against the same month-to-date span in the previous calendar month.
  const prevYear = startDate.getMonth() === 0 ? startDate.getFullYear() - 1 : startDate.getFullYear();
  const prevMonth = startDate.getMonth() === 0 ? 11 : startDate.getMonth() - 1;
  const prevStart = new Date(prevYear, prevMonth, 1, 0, 0, 0, 0).getTime();
  const daysInPrevMonth = new Date(prevYear, prevMonth + 1, 0).getDate();
  if (endDate.getDate() > daysInPrevMonth) {
    return { start_ms: prevStart, end_ms: Math.max(prevStart, startMs - 1) };
  }
  const rawEnd = new Date(
    prevYear,
    prevMonth,
    endDate.getDate(),
    endDate.getHours(),
    endDate.getMinutes(),
    endDate.getSeconds(),
    endDate.getMilliseconds()
  ).getTime();
  return {
    start_ms: prevStart,
    end_ms: Math.min(startMs - 1, Math.max(prevStart, rawEnd)),
  };
}

export interface TrendComparisonLabels {
  vsLabel: string;
  shortLabel: string;
  dateSpan: string;
  legendLabel: string;
  toggleLabel: string;
}

export function formatComparisonLabels(
  preset: TimePreset,
  prevRange: { start_ms: number; end_ms: number } | null
): TrendComparisonLabels | null {
  if (!prevRange || preset === 'all' || preset === 'custom') return null;
  const s = new Date(prevRange.start_ms);
  const e = new Date(prevRange.end_ms);
  const sLabel = `${s.getMonth() + 1}/${s.getDate()}`;
  const eLabel = `${e.getMonth() + 1}/${e.getDate()}`;
  const dateSpan = sLabel === eLabel ? sLabel : `${sLabel}–${eLabel}`;

  switch (preset) {
    case 'today':
      return {
        vsLabel: '较昨日同期',
        shortLabel: '昨日同期',
        dateSpan,
        legendLabel: `昨日同期 · ${dateSpan}`,
        toggleLabel: '对比昨日同期',
      };
    case '7d':
      return {
        vsLabel: '较前 7 日',
        shortLabel: '前 7 日',
        dateSpan,
        legendLabel: `前 7 日 · ${dateSpan}`,
        toggleLabel: '对比前 7 日',
      };
    case '30d':
      return {
        vsLabel: '较前 30 日',
        shortLabel: '前 30 日',
        dateSpan,
        legendLabel: `前 30 日 · ${dateSpan}`,
        toggleLabel: '对比前 30 日',
      };
    case 'month':
      return {
        vsLabel: '较上月同期',
        shortLabel: '上月同期',
        dateSpan,
        legendLabel: `上月同期 · ${dateSpan}`,
        toggleLabel: '对比上月同期',
      };
  }
}

function DeltaCell({ pct }: { pct: number | null | undefined }) {
  if (pct === null || pct === undefined || !Number.isFinite(pct)) {
    return <span style={{ color: 'var(--text-muted)' }}>—</span>;
  }
  return (
    <span
      style={{
        color: pct >= 0 ? 'var(--accent-emerald)' : 'var(--accent-rose)',
      }}
    >
      {pct >= 0 ? '+' : ''}
      {pct.toFixed(1)}%
    </span>
  );
}

export function TrendsPage() {
  const {
    timePreset,
    customStartDate,
    customEndDate,
    customPrecise,
    customStartMs,
    customEndMs,
    providerFilter,
    deviceFilter,
    currency,
    usdToCnyRate,
    tzOffsetMinutes,
    windowVisible,
  } = useWorkspaceStore(
    useShallow((s) => ({
      timePreset: s.timePreset,
      customStartDate: s.customStartDate,
      customEndDate: s.customEndDate,
      customPrecise: s.customPrecise,
      customStartMs: s.customStartMs,
      customEndMs: s.customEndMs,
      providerFilter: s.providerFilter,
      deviceFilter: s.deviceFilter,
      currency: s.currency,
      usdToCnyRate: s.usdToCnyRate,
      tzOffsetMinutes: s.tzOffsetMinutes,
      windowVisible: s.windowVisible,
    }))
  );
  const rangeFields = { customStartDate, customEndDate, customPrecise, customStartMs, customEndMs };
  const customRange = selectCustomRange(rangeFields);
  const customRangeKey = buildCustomRangeKey(rangeFields);
  const chartTheme = useChartTheme();
  const [granularity, setGranularity] = useState<TrendGranularity>('auto');
  const [dimension, setDimension] = useState<StackDimension>('provider');
  const [metric, setMetric] = useState<TrendMetric>('tokens');
  const [chartStyle, setChartStyle] = useState<TrendChartStyle>('line');
  const [comparePrevious, setComparePrevious] = useState(true);
  const [focusedKey, setFocusedKey] = useState<string | null>(null);

  const resolvedSpanLabel = formatResolvedDateSpan(timePreset, customRange);

  const { data, isLoading, isPlaceholderData } = useQuery({
    queryKey: [
      'trends',
      timePreset,
      customRangeKey,
      providerFilter,
      deviceFilter,
      tzOffsetMinutes,
      granularity,
      dimension,
    ],
    queryFn: () => {
      const range = computeTimeRange(timePreset, customRange);
      const filter: AnalyticsFilter = {
        start_ms: range.start_ms,
        end_ms: range.end_ms,
        provider_id: providerFilter === 'all' ? null : providerFilter,
        device_id: deviceFilter === 'all' ? null : deviceFilter,
        tz_offset_minutes: tzOffsetMinutes,
        all_time: range.all_time,
      };
      return ipc.getTrends({ filter, granularity, dimension });
    },
    placeholderData: keepPreviousData,
    refetchInterval: windowVisible ? CLOCK_REFRESH_MS : false,
  });

  const isAllTime = timePreset === 'all';
  const supportsComparison = timePreset !== 'all' && timePreset !== 'custom';
  const previousOverlayEnabled = comparePrevious && supportsComparison && metric !== 'cache_hit';
  const effectiveGranularity: TrendGranularity = data?.effective_granularity ?? granularity;
  const previousGranularity: TrendGranularity =
    granularity === 'auto' ? effectiveGranularity : granularity;

  const prevRange = useMemo(() => {
    if (!supportsComparison) return null;
    const range = computeTimeRange(timePreset, customRange);
    return previousPeriodRange(timePreset, range.start_ms, range.end_ms, Date.now());
  }, [supportsComparison, timePreset, customRangeKey, data]);

  const comparisonLabels = useMemo(
    () => formatComparisonLabels(timePreset, prevRange),
    [timePreset, prevRange]
  );

  // Calendar-aligned previous window queried at the current report's resolved granularity,
  // driving both the dashed overlay and the comparison deltas.
  const { data: previousData } = useQuery({
    queryKey: [
      'trends-previous',
      timePreset,
      customRangeKey,
      providerFilter,
      deviceFilter,
      tzOffsetMinutes,
      previousGranularity,
      dimension,
    ],
    queryFn: () => {
      const range = computeTimeRange(timePreset, customRange);
      const prev = previousPeriodRange(timePreset, range.start_ms, range.end_ms, Date.now());
      if (!prev) return null;
      const filter: AnalyticsFilter = {
        start_ms: prev.start_ms,
        end_ms: prev.end_ms,
        provider_id: providerFilter === 'all' ? null : providerFilter,
        device_id: deviceFilter === 'all' ? null : deviceFilter,
        tz_offset_minutes: tzOffsetMinutes,
        all_time: false,
      };
      return ipc.getTrends({ filter, granularity: previousGranularity, dimension });
    },
    enabled: supportsComparison && (granularity !== 'auto' || (!isPlaceholderData && Boolean(data))),
    placeholderData: keepPreviousData,
    refetchInterval: windowVisible ? CLOCK_REFRESH_MS : false,
  });

  const nonZeroSeries = useMemo(
    () =>
      (data?.series ?? []).filter(
        (s) => s.total_tokens > 0 || s.total_cost_micro_usd > 0 || s.points.some((p) => p.requests > 0)
      ),
    [data]
  );

  const seriesColorMap = useMemo(() => {
    if (dimension === 'model') {
      return buildModelSeriesColorMap(nonZeroSeries);
    }
    const map = new Map<string, string>();
    nonZeroSeries.forEach((s, idx) => {
      map.set(s.key, resolveSeriesColor(dimension, s.key, idx, s.provider_id));
    });
    return map;
  }, [nonZeroSeries, dimension]);

  const activeFocusedKey = useMemo(() => {
    if (!focusedKey) return null;
    return nonZeroSeries.some((s) => s.key === focusedKey) ? focusedKey : null;
  }, [nonZeroSeries, focusedKey]);

  const visibleSeries = useMemo(() => {
    if (!activeFocusedKey) return nonZeroSeries;
    return nonZeroSeries.filter((s) => s.key === activeFocusedKey);
  }, [nonZeroSeries, activeFocusedKey]);

  const periodSummary = useMemo(() => {
    const allSeries = data?.series ?? [];
    const totalTokens = allSeries.reduce((acc, s) => acc + s.total_tokens, 0);
    const totalCostMicro = allSeries.reduce((acc, s) => acc + s.total_cost_micro_usd, 0);
    const buckets = data?.buckets ?? [];

    let dayCount = 1;
    if (isAllTime) {
      const dayKeys = new Set(
        buckets.map((ts) => formatBucketInTz(ts, 'daily', tzOffsetMinutes))
      );
      dayCount = Math.max(1, dayKeys.size);
    } else {
      const range = computeTimeRange(timePreset, customRange);
      dayCount = Math.max(1, Math.round((range.end_ms - range.start_ms + 1) / 86_400_000));
    }

    let peakBucketLabel = '—';
    let peakBucketTokens = 0;
    buckets.forEach((ts, idx) => {
      let sum = 0;
      for (const s of allSeries) {
        sum += s.points[idx]?.tokens ?? 0;
      }
      if (sum > peakBucketTokens) {
        peakBucketTokens = sum;
        peakBucketLabel = formatBucketInTz(ts, effectiveGranularity, tzOffsetMinutes);
      }
    });

    const prevRows = previousData?.comparisons ?? [];
    const prevTokens = previousData
      ? prevRows.reduce((acc, r) => acc + r.current_tokens, 0)
      : 0;
    const prevCost = previousData
      ? prevRows.reduce((acc, r) => acc + r.current_cost_micro_usd, 0)
      : 0;

    return {
      totalTokens,
      totalCostMicro,
      tokensDeltaPct:
        supportsComparison && previousData ? percentChange(totalTokens, prevTokens) : null,
      costDeltaPct:
        supportsComparison && previousData ? percentChange(totalCostMicro, prevCost) : null,
      avgDailyTokens: Math.round(totalTokens / dayCount),
      avgDailyCostMicro: Math.round(totalCostMicro / dayCount),
      peakBucketLabel,
      peakBucketTokens,
    };
  }, [
    data,
    previousData,
    isAllTime,
    supportsComparison,
    timePreset,
    customRangeKey,
    effectiveGranularity,
    tzOffsetMinutes,
  ]);

  const tableRows = useMemo(() => {
    const prevByKey = new Map<string, { tokens: number; cost: number }>();
    for (const row of previousData?.comparisons ?? []) {
      prevByKey.set(row.key, {
        tokens: row.current_tokens,
        cost: row.current_cost_micro_usd,
      });
    }
    return (data?.comparisons ?? []).map((row) => {
      if (!supportsComparison || !previousData) {
        return {
          ...row,
          previous_tokens: 0,
          delta_pct: null,
          previous_cost_micro_usd: 0,
          cost_delta_pct: null,
        };
      }
      const prev = prevByKey.get(row.key) ?? { tokens: 0, cost: 0 };
      return {
        ...row,
        previous_tokens: prev.tokens,
        delta_pct: percentChange(row.current_tokens, prev.tokens),
        previous_cost_micro_usd: prev.cost,
        cost_delta_pct: percentChange(row.current_cost_micro_usd, prev.cost),
      };
    });
  }, [data, previousData, supportsComparison]);

  const previousOverlay = useMemo(() => {
    if (!previousOverlayEnabled || !previousData) return null;
    const bucketCount = data?.buckets.length ?? 0;
    const prevBucketCount = previousData.buckets.length;
    if (bucketCount === 0 || prevBucketCount === 0) return null;
    const source = activeFocusedKey
      ? previousData.series.filter((s) => s.key === activeFocusedKey)
      : previousData.series;
    const values = Array.from({ length: bucketCount }, (_, idx) => {
      if (idx >= prevBucketCount) return null;
      return source.reduce((acc, s) => {
        const p = s.points[idx];
        if (!p) return acc;
        if (metric === 'cost') return acc + p.cost_micro_usd;
        if (metric === 'requests') return acc + p.requests;
        return acc + p.tokens;
      }, 0);
    });
    if (values.every((v) => v === null || v === 0)) return null;
    return {
      id: `previous-${metric}`,
      name: comparisonLabels?.legendLabel ?? '上期',
      type: 'line' as const,
      smooth: 0.25,
      showSymbol: false,
      z: 1,
      universalTransition: true,
      lineStyle: {
        width: 1.5,
        type: 'dashed' as const,
        color: chartTheme.dashedTrendColor,
        opacity: chartTheme.isLight ? 0.95 : 0.75,
      },
      itemStyle: { color: chartTheme.dashedTrendColor },
      data: values,
    };
  }, [previousOverlayEnabled, previousData, metric, data, activeFocusedKey, chartTheme, comparisonLabels]);

  const chartOption = useMemo<EChartsOption>(() => {
    const buckets = data?.buckets ?? [];
    const xLabels = buckets.map((ts) =>
      formatBucketInTz(ts, effectiveGranularity, tzOffsetMinutes)
    );
    const isLine = chartStyle === 'line';
    const isCacheHit = metric === 'cache_hit';

    return {
      backgroundColor: 'transparent',
      animationDuration: 280,
      animationDurationUpdate: 260,
      tooltip: {
        trigger: 'axis',
        axisPointer: { type: isLine ? 'line' : 'shadow' },
        backgroundColor: chartTheme.tooltipBg,
        borderColor: chartTheme.tooltipBorder,
        textStyle: { color: chartTheme.tooltipText, fontSize: 12 },
        valueFormatter: (value) => {
          const num = typeof value === 'number' ? value : Number(value ?? 0);
          if (metric === 'cost') {
            return formatCost(num, currency, usdToCnyRate);
          }
          if (metric === 'cache_hit') {
            return `${num.toFixed(1)}%`;
          }
          if (metric === 'requests') {
            return `${formatExactInt(num)} 次`;
          }
          return formatTokens(num);
        },
      },
      grid: { top: 20, right: 16, bottom: 26, left: 12, containLabel: true },
      xAxis: {
        type: 'category',
        data: xLabels,
        axisLine: { lineStyle: { color: chartTheme.axisLineColor } },
        axisLabel: { color: chartTheme.textMuted, fontSize: 11 },
        axisTick: { show: false },
      },
      yAxis: {
        type: 'value',
        min: isCacheHit ? 0 : undefined,
        max: isCacheHit ? 100 : undefined,
        splitLine: { lineStyle: { color: chartTheme.splitLineColor, type: 'dashed' } },
        axisLabel: {
          color: chartTheme.textMuted,
          fontSize: 11,
          formatter: (v: number) => {
            if (metric === 'cost') {
              return formatCost(v, currency, usdToCnyRate);
            }
            if (metric === 'cache_hit') {
              return `${v.toFixed(0)}%`;
            }
            if (metric === 'requests') {
              return formatExactInt(v);
            }
            return formatTokens(v);
          },
        },
      },
      series: [
        ...visibleSeries.map((s, idx) => {
        const color = seriesColorMap.get(s.key) ?? resolveSeriesColor(dimension, s.key, idx);
        const values = s.points.map((p) => {
          if (metric === 'cost') {
            return p.cost_micro_usd;
          }
          if (metric === 'cache_hit') {
            return Number(((p.cache_hit_ratio ?? 0) * 100).toFixed(2));
          }
          if (metric === 'requests') {
            return p.requests;
          }
          return p.tokens;
        });

        if (isLine) {
          return {
            id: `${dimension}-${metric}-${s.key}`,
            name: s.label,
            type: 'line' as const,
            smooth: 0.25,
            showSymbol: buckets.length <= 16,
            symbolSize: 5,
            universalTransition: true,
            emphasis: { focus: 'series' as const },
            lineStyle: { width: 2, color },
            itemStyle: { color },
            data: values,
          };
        }

        return {
          id: `${dimension}-${metric}-${s.key}`,
          name: s.label,
          type: 'bar' as const,
          stack: isCacheHit ? undefined : 'total',
          barMaxWidth: isCacheHit ? 18 : 28,
          universalTransition: true,
          emphasis: { focus: 'series' as const },
          itemStyle: { color },
          data: values,
        };
      }),
        ...(previousOverlay ? [previousOverlay] : []),
      ],
    };
  }, [
    previousOverlay,
    data,
    effectiveGranularity,
    tzOffsetMinutes,
    chartStyle,
    metric,
    visibleSeries,
    chartTheme,
    dimension,
    seriesColorMap,
    currency,
    usdToCnyRate,
  ]);

  const handleMetricChange = (nextMetric: TrendMetric) => {
    setMetric(nextMetric);
    if (nextMetric === 'cache_hit' && dimension === 'token_type') {
      setDimension('provider');
      setFocusedKey(null);
    }
  };

  const handleDimensionChange = (nextDimension: StackDimension) => {
    setDimension(nextDimension);
    setFocusedKey(null);
    if (nextDimension === 'token_type' && metric === 'cache_hit') {
      setMetric('tokens');
    }
  };

  return (
    <div className="space-y-4">
      <PageHeader
        title="趋势分析"
        meta={
          <>
            <span data-testid="trends-date-span">{resolvedSpanLabel}</span>
            {data?.effective_granularity && (
              <>
                <span aria-hidden="true">·</span>
                <span>
                  {granularity === 'auto'
                    ? `自动: ${GRANULARITY_LABELS[effectiveGranularity]}`
                    : GRANULARITY_LABELS[effectiveGranularity]}
                </span>
              </>
            )}
          </>
        }
      >
        <TimeRangeControl />
      </PageHeader>

      <StatStrip>
        <Stat
          label="区间总 Token"
          value={formatTokens(periodSummary.totalTokens)}
          hint={
            periodSummary.tokensDeltaPct !== null && comparisonLabels && (
              <span data-testid="trends-tokens-delta">
                {comparisonLabels.vsLabel} <DeltaCell pct={periodSummary.tokensDeltaPct} />
              </span>
            )
          }
        />
        <Stat
          label={`区间等效费用 (${currency})`}
          value={formatCost(periodSummary.totalCostMicro, currency, usdToCnyRate)}
          hint={
            periodSummary.costDeltaPct !== null && comparisonLabels && (
              <span data-testid="trends-cost-delta">
                {comparisonLabels.vsLabel} <DeltaCell pct={periodSummary.costDeltaPct} />
              </span>
            )
          }
        />
        <Stat
          label="日均 Token / 费用"
          value={formatTokens(periodSummary.avgDailyTokens)}
          hint={formatCost(periodSummary.avgDailyCostMicro, currency, usdToCnyRate)}
        />
        <Stat
          label="峰值时段"
          value={periodSummary.peakBucketLabel}
          hint={
            periodSummary.peakBucketTokens > 0 && formatTokens(periodSummary.peakBucketTokens)
          }
        />
      </StatStrip>

      {/* Layer 2: Unified Chart Card (Toolbar + Interactive Legend + ECharts) */}
      <section className="surface-card p-5 space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          {/* Core Metric Segmented Switch */}
          <div className="seg-group">
            {METRICS.map((m) => {
              const active = metric === m.id;
              return (
                <button
                  key={m.id}
                  type="button"
                  data-active={active}
                  onClick={() => handleMetricChange(m.id)}
                  className="seg-pill px-2.5 py-1 text-[11.5px] cursor-pointer whitespace-nowrap"
                  style={{
                    color: active ? 'var(--accent-tonal-text)' : 'var(--text-secondary)',
                    fontWeight: active ? 500 : 400,
                  }}
                >
                  {m.label}
                </button>
              );
            })}
          </div>

          {/* Compact Selectors & Icon Toggles */}
          <div className="flex flex-wrap items-center gap-2">
            <select
              aria-label="时间粒度"
              value={granularity}
              onChange={(e) => setGranularity(e.target.value as TrendGranularity)}
              className="px-2 py-1 text-[11.5px] rounded-lg outline-none cursor-pointer"
              style={{
                backgroundColor: 'var(--bg-input)',
                border: '1px solid var(--border-subtle)',
                color: 'var(--text-primary)',
              }}
            >
              {GRANULARITIES.map((g) => (
                <option key={g.id} value={g.id}>
                  粒度: {g.label}
                </option>
              ))}
            </select>

            <select
              aria-label="分组维度"
              value={dimension}
              onChange={(e) => handleDimensionChange(e.target.value as StackDimension)}
              className="px-2 py-1 text-[11.5px] rounded-lg outline-none cursor-pointer"
              style={{
                backgroundColor: 'var(--bg-input)',
                border: '1px solid var(--border-subtle)',
                color: 'var(--text-primary)',
              }}
            >
              {DIMENSIONS.map((d) => (
                <option
                  key={d.id}
                  value={d.id}
                  disabled={metric === 'cache_hit' && d.id === 'token_type'}
                >
                  {d.label}
                </option>
              ))}
            </select>

            <div className="seg-group" aria-label="图表样式">
              {(
                [
                  { id: 'line', label: '折线', Icon: LineChart },
                  { id: 'bar', label: '柱状', Icon: BarChart2 },
                ] as const
              ).map(({ id, label, Icon }) => {
                const active = chartStyle === id;
                return (
                  <button
                    key={id}
                    type="button"
                    aria-label={label}
                    title={label}
                    data-active={active}
                    onClick={() => setChartStyle(id)}
                    className="seg-pill inline-flex items-center gap-1 px-2 py-1 text-[11.5px] cursor-pointer whitespace-nowrap"
                    style={{
                      color: active ? 'var(--accent-tonal-text)' : 'var(--text-secondary)',
                      fontWeight: active ? 500 : 400,
                    }}
                  >
                    <Icon className="w-3.5 h-3.5" aria-hidden="true" />
                    <span>{label}</span>
                  </button>
                );
              })}
            </div>

            {supportsComparison && comparisonLabels && (
              <button
                type="button"
                aria-pressed={comparePrevious}
                onClick={() => setComparePrevious((v) => !v)}
                className="btn-interactive inline-flex items-center gap-1.5 px-2.5 py-1 text-[11.5px] rounded-lg cursor-pointer whitespace-nowrap"
                style={{
                  border: comparePrevious ? '1px solid var(--accent-primary)' : '1px solid var(--border-subtle)',
                  backgroundColor: comparePrevious ? 'var(--accent-primary)' : 'transparent',
                  color: comparePrevious ? 'var(--accent-primary-fg)' : 'var(--text-secondary)',
                }}
              >
                <span
                  aria-hidden="true"
                  className="inline-block w-3.5 border-t border-dashed"
                  style={{ borderColor: comparePrevious ? 'var(--accent-primary-fg)' : 'var(--text-muted)' }}
                />
                {comparisonLabels.toggleLabel}
              </button>
            )}
          </div>
        </div>

        {/* Interactive Legend Bar */}
        {nonZeroSeries.length > 0 && (
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={() => setFocusedKey(null)}
              className="btn-interactive px-2 py-0.5 text-[11.5px] rounded-lg cursor-pointer"
              style={{
                backgroundColor: activeFocusedKey === null ? 'var(--accent-primary)' : 'transparent',
                border: activeFocusedKey === null ? '1px solid var(--accent-primary)' : '1px solid var(--border-hairline)',
                color: activeFocusedKey === null ? 'var(--accent-primary-fg)' : 'var(--text-secondary)',
              }}
            >
              显示全部
            </button>
            {nonZeroSeries.map((s, idx) => {
              const active = activeFocusedKey === s.key;
              const color =
                seriesColorMap.get(s.key) ?? resolveSeriesColor(dimension, s.key, idx);
              return (
                <button
                  key={s.key}
                  type="button"
                  onClick={() => setFocusedKey(active ? null : s.key)}
                  className="btn-interactive inline-flex items-center gap-1.5 px-2 py-0.5 text-[11.5px] rounded-lg cursor-pointer tabular-nums"
                  style={{
                    backgroundColor: active ? 'var(--accent-tonal-bg)' : 'transparent',
                    border: active ? '1px solid var(--accent-primary)' : '1px solid var(--border-hairline)',
                    color:
                      active
                        ? 'var(--accent-tonal-text)'
                        : activeFocusedKey === null
                          ? 'var(--text-primary)'
                          : 'var(--text-muted)',
                  }}
                >
                  <span
                    className="inline-block w-2 h-2 rounded-full shrink-0"
                    style={{ backgroundColor: color }}
                  />
                  <span className="truncate max-w-[200px]" title={s.label}>
                    {s.label}
                  </span>
                  <span className="shrink-0" style={{ color: 'var(--text-muted)' }}>
                    {metric === 'cost'
                      ? formatCost(s.total_cost_micro_usd, currency, usdToCnyRate)
                      : formatTokens(s.total_tokens)}
                  </span>
                </button>
              );
            })}
          </div>
        )}

        {/* Full-Width Chart */}
        {isLoading && !data ? (
          <div className="h-[280px] flex items-center justify-center" style={{ color: 'var(--text-muted)' }}>
            加载趋势数据…
          </div>
        ) : (data?.buckets.length ?? 0) === 0 ? (
          <div className="h-[260px] flex items-center justify-center" style={{ color: 'var(--text-muted)' }}>
            当前区间等待事件数据
          </div>
        ) : (
          <EChartBox option={chartOption} height={300} />
        )}
      </section>

      {/* Period Delta / Summary Table */}
      <section className="surface-card p-5">
        <div className="flex items-center justify-between mb-3">
          <h2 className="section-title">
            {isAllTime
              ? '全周期累计分布汇总'
              : supportsComparison
                ? '区间增量变化对比'
                : '区间累计分布汇总'}
          </h2>
          {supportsComparison && comparisonLabels && (
            <span className="text-[12px] tabular-nums" style={{ color: 'var(--text-muted)' }}>
              对比基准：{comparisonLabels.legendLabel}
            </span>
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
                <th className="py-2 pr-4">维度项</th>
                <th className="py-2 px-3 text-right">
                  {supportsComparison ? '当前周期 Token' : '累计 Token'}
                </th>
                {supportsComparison && (
                  <th className="py-2 px-3 text-right">
                    {comparisonLabels?.shortLabel ?? '上期'} Token
                  </th>
                )}
                {supportsComparison && <th className="py-2 px-3 text-right">Token 环比</th>}
                <th className="py-2 px-3 text-right">
                  {supportsComparison ? `当前折算费用 (${currency})` : `累计折算费用 (${currency})`}
                </th>
                {supportsComparison && <th className="py-2 px-3 text-right">费用环比</th>}
                <th className="py-2 px-3 text-right">缓存命中率</th>
                <th className="py-2 pl-3 pr-5 text-right">请求 / 步数</th>
              </tr>
            </thead>
            <tbody>
              {tableRows.map((row, idx) => {
                const isSelected = activeFocusedKey === row.key;
                const dotColor =
                  seriesColorMap.get(row.key) ?? resolveSeriesColor(dimension, row.key, idx);
                return (
                  <tr
                    key={row.key}
                    data-selected={isSelected ? 'true' : undefined}
                    onClick={() => setFocusedKey(isSelected ? null : row.key)}
                    className="row-interactive cursor-pointer"
                    style={{
                      borderBottom: '1px solid var(--border-hairline)',
                    }}
                  >
                    <td className="py-2.5 pr-4 font-medium">
                      <div className="flex items-center gap-2">
                        <span
                          className="inline-block w-2 h-2 rounded-full shrink-0"
                          style={{ backgroundColor: dotColor }}
                        />
                        <span>{row.label}</span>
                      </div>
                    </td>
                    <td className="py-2.5 px-3 text-right tabular-nums">
                      {formatTokens(row.current_tokens)}
                    </td>
                    {supportsComparison && (
                      <td
                        className="py-2.5 px-3 text-right tabular-nums"
                        style={{ color: 'var(--text-secondary)' }}
                      >
                        {formatTokens(row.previous_tokens)}
                      </td>
                    )}
                    {supportsComparison && (
                      <td className="py-2.5 px-3 text-right tabular-nums">
                        <DeltaCell pct={row.delta_pct} />
                      </td>
                    )}
                    <td className="py-2.5 px-3 text-right tabular-nums">
                      {formatCost(row.current_cost_micro_usd, currency, usdToCnyRate)}
                    </td>
                    {supportsComparison && (
                      <td className="py-2.5 px-3 text-right tabular-nums">
                        <DeltaCell pct={row.cost_delta_pct} />
                      </td>
                    )}
                    <td className="py-2.5 px-3 text-right tabular-nums">
                      {row.cache_hit_ratio !== undefined
                        ? formatPercent(row.cache_hit_ratio, true)
                        : '—'}
                    </td>
                    <td
                      className="py-2.5 pl-3 pr-5 text-right tabular-nums"
                      style={{ color: 'var(--text-secondary)' }}
                    >
                      {formatExactInt(row.requests)}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </section>
    </div>
  );
}
