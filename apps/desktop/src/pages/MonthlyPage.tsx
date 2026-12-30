import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ActionMenu } from '../components/ActionMenu';
import { PageHeader, Stat, StatStrip } from '../components/PageLayout';
import { ActionNotice } from '../components/ActionNotice';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useShallow } from 'zustand/react/shallow';
import { TimeRangeControl } from '../components/TimeRangeControl';

const ShareReceiptDialog = lazy(() =>
  import('../components/ShareReceiptDialog').then((m) => ({ default: m.ShareReceiptDialog }))
);
import { CLOCK_REFRESH_MS } from '../lib/liveRefresh';
import {
  createColumnHelper,
  flexRender,
  getCoreRowModel,
  getSortedRowModel,
  useReactTable,
  type SortingState,
} from '@tanstack/react-table';
import { save } from '@tauri-apps/plugin-dialog';
import type { EChartsOption } from 'echarts';
import { ChevronDown, ChevronRight, Download, ReceiptText } from 'lucide-react';
import { AnimatedNumber } from '../components/AnimatedNumber';
import { EChartBox } from '../components/EChartBox';
import { HeatmapRangeOutline } from '../components/HeatmapRangeOutline';
import { InlineProgressBar } from '../components/InlineProgressBar';
import { useChartTheme } from '../lib/chartTheme';
import {
  formatCost,
  formatExactInt,
  formatTokens,
  providerAccentColor,
  providerDisplayName,
} from '../lib/format';
import { parseYmdUtcMs, resolveHeatmapSpan } from '../lib/heatmapRange';
import { ipc, isTauriRuntime } from '../lib/ipc';
import {
  buildCustomRangeKey,
  computeTimeRange,
  formatResolvedDateSpan,
  selectCustomRange,
  useWorkspaceStore,
} from '../stores/workspaceStore';
import type { HeatmapDayCell, MonthlyDailyLedgerRow, MonthlyQuery } from '../types/ipc';

const colHelper = createColumnHelper<MonthlyDailyLedgerRow>();
const EMPTY_DAILY_LEDGER: MonthlyDailyLedgerRow[] = [];

export function computeHeatmapIntensityLevels(cells: HeatmapDayCell[]): Map<string, number> {
  const levels = new Map<string, number>();
  const positiveTokens = cells
    .filter((c) => c.total_tokens > 0)
    .map((c) => c.total_tokens)
    .sort((a, b) => a - b);

  const pickQuantile = (p: number): number => {
    if (positiveTokens.length === 0) return 0;
    const idx = Math.min(
      positiveTokens.length - 1,
      Math.max(0, Math.floor((positiveTokens.length - 1) * p))
    );
    return positiveTokens[idx];
  };

  const p30 = pickQuantile(0.3);
  const p65 = pickQuantile(0.65);
  const p90 = pickQuantile(0.9);
  const uniformPositive =
    positiveTokens.length > 0 && positiveTokens[positiveTokens.length - 1] <= positiveTokens[0];

  for (const c of cells) {
    if (c.total_tokens <= 0) {
      levels.set(c.date, c.requests > 0 ? 1 : 0);
      continue;
    }
    if (uniformPositive) {
      levels.set(c.date, 3);
      continue;
    }
    if (c.total_tokens <= p30) {
      levels.set(c.date, 1);
    } else if (c.total_tokens <= p65) {
      levels.set(c.date, 2);
    } else if (c.total_tokens <= p90) {
      levels.set(c.date, 3);
    } else {
      levels.set(c.date, 4);
    }
  }

  return levels;
}

function escapeHtml(text: string): string {
  return text
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

const DAY_MS = 86_400_000;

export const HEATMAP_TOP = 24;
export const HEATMAP_BOTTOM = 8;
export const HEATMAP_LEFT = 28;
export const HEATMAP_RIGHT = 12;
export const HEATMAP_DAYS_IN_WEEK = 7;
export const HEATMAP_DEFAULT_CELL_SIZE = 13;
export const HEATMAP_MIN_CELL_SIZE = 8;
export const HEATMAP_MAX_CELL_SIZE = 20;

export interface HeatmapLayoutMetrics {
  cellSize: number;
  calendarLeft: number;
  height: number;
  minWidth: number;
}

export function countCalendarWeeks(startDay: string, endDay: string, firstDayOfWeek = 1): number {
  let startMs = parseYmdUtcMs(startDay);
  let endMs = parseYmdUtcMs(endDay);
  if (startMs === null || endMs === null) return 53;
  if (startMs > endMs) {
    [startMs, endMs] = [endMs, startMs];
  }
  const allDays = Math.round((endMs - startMs) / DAY_MS) + 1;
  const startWeekday = new Date(startMs).getUTCDay();
  const fweek = Math.abs((startWeekday + 7 - firstDayOfWeek) % 7);
  return Math.max(1, Math.floor((allDays + fweek + 6) / 7));
}

export function computeHeatmapLayout(containerWidth: number, weeks: number): HeatmapLayoutMetrics {
  const safeWeeks = Math.max(1, weeks);
  const minWidth = HEATMAP_LEFT + HEATMAP_RIGHT + safeWeeks * HEATMAP_MIN_CELL_SIZE;
  const validWidth = Number.isFinite(containerWidth) && containerWidth > 0 ? containerWidth : 0;
  const cellSize =
    validWidth > 0
      ? Math.min(
          HEATMAP_MAX_CELL_SIZE,
          Math.max(
            HEATMAP_MIN_CELL_SIZE,
            Math.floor((validWidth - HEATMAP_LEFT - HEATMAP_RIGHT) / safeWeeks)
          )
        )
      : HEATMAP_DEFAULT_CELL_SIZE;
  const gridWidth = cellSize * safeWeeks;
  const slack = validWidth - HEATMAP_LEFT - HEATMAP_RIGHT - gridWidth;
  const calendarLeft = slack > 0 ? HEATMAP_LEFT + Math.floor(slack / 2) : HEATMAP_LEFT;
  const height = HEATMAP_TOP + HEATMAP_BOTTOM + cellSize * HEATMAP_DAYS_IN_WEEK;

  return { cellSize, calendarLeft, height, minWidth };
}

function localYmd(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

/** 统计 page: every figure follows the shared time-range control. */
export function MonthlyPage() {
  const now = new Date();
  const [sorting, setSorting] = useState<SortingState>([{ id: 'date', desc: true }]);
  const [exportNotice, setExportNotice] = useState<string | null>(null);
  const clearExportNotice = useCallback(() => setExportNotice(null), []);
  const [roiExpanded, setRoiExpanded] = useState(true);
  const [shareOpen, setShareOpen] = useState(false);
  const closeShare = useCallback(() => setShareOpen(false), []);
  const heatmapContainerRef = useRef<HTMLDivElement | null>(null);
  const [heatmapWidth, setHeatmapWidth] = useState(0);

  useEffect(() => {
    const el = heatmapContainerRef.current;
    if (!el) return;

    const updateWidth = (rawWidth: number) => {
      const nextWidth = Math.floor(rawWidth);
      if (nextWidth > 0) {
        setHeatmapWidth((prev) => (prev === nextWidth ? prev : nextWidth));
      }
    };

    updateWidth(el.clientWidth);

    if (typeof ResizeObserver !== 'undefined') {
      const ro = new ResizeObserver((entries) => {
        const entry = entries[0];
        if (!entry) return;
        updateWidth(entry.contentRect.width);
      });
      ro.observe(el);
      return () => ro.disconnect();
    }

    const onResize = () => updateWidth(el.clientWidth);
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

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
  const spanLabel = formatResolvedDateSpan(timePreset, customRange);

  const buildQuery = useCallback((): MonthlyQuery => {
    const range = computeTimeRange(timePreset, customRange);
    const anchor = new Date(Math.min(range.end_ms, Date.now()));
    return {
      year: anchor.getFullYear(),
      month: anchor.getMonth() + 1,
      provider_id: providerFilter === 'all' ? null : providerFilter,
      device_id: deviceFilter === 'all' ? null : deviceFilter,
      tz_offset_minutes: tzOffsetMinutes,
      start_ms: range.start_ms,
      end_ms: range.end_ms,
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [timePreset, customRangeKey, providerFilter, deviceFilter, tzOffsetMinutes]);

  const { data, isLoading } = useQuery({
    queryKey: ['monthly', timePreset, customRangeKey, providerFilter, deviceFilter, tzOffsetMinutes],
    queryFn: () => ipc.getMonthly(buildQuery()),
    placeholderData: keepPreviousData,
    refetchInterval: windowVisible ? CLOCK_REFRESH_MS : false,
  });

  const costFormatter = useCallback(
    (value: number) => formatCost(value, currency, usdToCnyRate),
    [currency, usdToCnyRate]
  );

  const handleExport = async (format: 'csv' | 'json') => {
    setExportNotice(null);
    const query = buildQuery();
    const range = computeTimeRange(timePreset, customRange);
    const startLabel = range.all_time
      ? (data?.daily_ledger[0]?.date ?? localYmd(Date.now()))
      : localYmd(range.start_ms);
    const endLabel = localYmd(Math.min(range.end_ms, Date.now()));
    const defaultName =
      startLabel === endLabel
        ? `tokenvane-${startLabel}.${format}`
        : `tokenvane-${startLabel}_${endLabel}.${format}`;
    let savePath: string | null = null;
    if (isTauriRuntime()) {
      savePath = await save({
        defaultPath: defaultName,
        filters: [{ name: format.toUpperCase(), extensions: [format] }],
      });
      if (!savePath) return;
    }

    const res = await ipc.exportMonthlyReport(query, format, savePath);
    if (!isTauriRuntime()) {
      const blob = new Blob([res.content], {
        type: format === 'csv' ? 'text/csv;charset=utf-8' : 'application/json;charset=utf-8',
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = defaultName;
      a.click();
      URL.revokeObjectURL(url);
      setExportNotice(`已生成 ${defaultName} (${res.bytes} bytes)`);
    } else {
      setExportNotice(`已导出至 ${res.path} (${res.bytes} bytes)`);
    }
  };

  const heatmapRange = useMemo(() => {
    const endDay = data?.heatmap_end_date || localYmd(data?.range_end_ms ?? Date.now());
    const endDateObj = new Date(`${endDay}T00:00:00`);
    const startDay = localYmd(
      new Date(endDateObj.getFullYear(), endDateObj.getMonth(), endDateObj.getDate() - 364).getTime()
    );
    return {
      startDay,
      endDay,
      weeks: countCalendarWeeks(startDay, endDay, 1),
    };
  }, [data?.heatmap_end_date, data?.range_end_ms]);

  const heatmapLayout = useMemo(
    () => computeHeatmapLayout(heatmapWidth, heatmapRange.weeks),
    [heatmapWidth, heatmapRange.weeks]
  );

  // Follows the control right away instead of waiting for the new report.
  const selectedRange = computeTimeRange(timePreset, customRange, now);
  const selectedStartDay = selectedRange.all_time ? heatmapRange.startDay : localYmd(selectedRange.start_ms);
  const selectedEndDay = localYmd(selectedRange.end_ms);
  const heatmapSpan = useMemo(
    () => resolveHeatmapSpan(selectedStartDay, selectedEndDay, heatmapRange.startDay, heatmapRange.endDay),
    [selectedStartDay, selectedEndDay, heatmapRange]
  );

  const heatmapSeriesData = useMemo(() => {
    const cells = data?.heatmap_365d ?? [];
    const intensityLevels = computeHeatmapIntensityLevels(cells);
    return cells.map((c) => [
      c.date,
      intensityLevels.get(c.date) ?? 0,
      c.total_tokens,
      c.cost_micro_usd,
      c.top_model ?? '—',
      c.requests,
    ]);
  }, [data?.heatmap_365d]);

  const heatmapOption = useMemo<EChartsOption>(() => {
    return {
      backgroundColor: 'transparent',
      animationDuration: 280,
      animationDurationUpdate: 260,
      tooltip: {
        appendTo: 'body',
        position: 'top',
        backgroundColor: chartTheme.tooltipBg,
        borderColor: chartTheme.tooltipBorder,
        textStyle: { color: chartTheme.tooltipText, fontSize: 12 },
        formatter: (params: unknown) => {
          const p = params as {
            value?: [string, number, number, number, string, number];
          };
          if (!p.value) return '';
          const [date, , tok, costMicro, topModel, reqs] = p.value;
          const tokenText =
            tok === 0 && reqs > 0 ? '0 (仅可观测步数)' : formatTokens(tok);
          return `${escapeHtml(date)}<br/>Token: <b>${tokenText}</b> (${formatExactInt(reqs)} 次)<br/>折算费用: <b>${formatCost(costMicro, currency, usdToCnyRate)}</b><br/>主用模型: ${escapeHtml(topModel)}`;
        },
      },
      visualMap: {
        type: 'piecewise',
        dimension: 1,
        show: false,
        pieces: [
          { value: 0, color: chartTheme.heatmapEmptyColor },
          { value: 1, color: chartTheme.heatmapRamp[0] },
          { value: 2, color: chartTheme.heatmapRamp[1] },
          { value: 3, color: chartTheme.heatmapRamp[2] },
          { value: 4, color: chartTheme.heatmapRamp[3] },
        ],
      },
      calendar: {
        top: HEATMAP_TOP,
        left: heatmapLayout.calendarLeft,
        cellSize: [heatmapLayout.cellSize, heatmapLayout.cellSize],
        range: [heatmapRange.startDay, heatmapRange.endDay],
        splitLine: { show: false },
        itemStyle: {
          color: chartTheme.heatmapEmptyColor,
          borderWidth: 2,
          borderColor: chartTheme.heatmapBorderColor,
        },
        yearLabel: { show: false },
        monthLabel: { color: chartTheme.textMuted, fontSize: 10 },
        dayLabel: { color: chartTheme.textMuted, fontSize: 10, firstDay: 1 },
      },
      series: [
        {
          id: 'monthly-heatmap-365d',
          type: 'heatmap',
          coordinateSystem: 'calendar',
          itemStyle: {
            borderRadius: 2,
          },
          emphasis: {
            itemStyle: {
              borderColor: chartTheme.textPrimary,
              borderWidth: 1.5,
            },
          },
          data: heatmapSeriesData,
        },
      ],
    };
  }, [heatmapSeriesData, currency, usdToCnyRate, chartTheme, heatmapLayout, heatmapRange]);

  const columns = useMemo(
    () => [
      colHelper.accessor('date', {
        header: '日期',
        cell: (info) => <span className="font-medium tabular-nums">{info.getValue()}</span>,
      }),
      colHelper.accessor('requests', {
        header: '请求/步数',
        cell: (info) => (
          <span className="tabular-nums">
            {formatExactInt(info.getValue())}
            {info.row.original.observable_steps > 0
              ? ` (${info.row.original.observable_steps} 步)`
              : ''}
          </span>
        ),
      }),
      colHelper.accessor('input_tokens', {
        header: 'Input',
        cell: (info) => <span className="tabular-nums">{formatTokens(info.getValue())}</span>,
      }),
      colHelper.accessor('output_tokens', {
        header: 'Output',
        cell: (info) => (
          <span className="tabular-nums">
            {formatTokens(info.getValue() + info.row.original.reasoning_tokens)}
          </span>
        ),
      }),
      colHelper.accessor('cache_read_tokens', {
        header: 'Cache Read',
        cell: (info) => <span className="tabular-nums">{formatTokens(info.getValue())}</span>,
      }),
      colHelper.accessor('total_tokens', {
        header: '总 Token',
        cell: (info) => (
          <span className="font-semibold tabular-nums">{formatTokens(info.getValue())}</span>
        ),
      }),
      colHelper.accessor('top_model', {
        header: '主用模型',
        cell: (info) => (
          <span className="text-[12px]" style={{ color: 'var(--text-secondary)' }}>
            {info.getValue() ?? '—'}
          </span>
        ),
      }),
      colHelper.accessor('cache_saved_micro_usd', {
        header: `缓存节省 (${currency})`,
        cell: (info) => (
          <span className="tabular-nums" style={{ color: 'var(--accent-emerald)' }}>
            {formatCost(info.getValue(), currency, usdToCnyRate)}
          </span>
        ),
      }),
      colHelper.accessor('cost_micro_usd', {
        header: `折算费用 (${currency})`,
        cell: (info) => (
          <span className="tabular-nums">
            {formatCost(info.getValue(), currency, usdToCnyRate)}
          </span>
        ),
      }),
    ],
    [currency, usdToCnyRate]
  );

  const table = useReactTable({
    data: data?.daily_ledger ?? EMPTY_DAILY_LEDGER,
    columns,
    state: { sorting },
    onSortingChange: setSorting,
    getCoreRowModel: getCoreRowModel(),
    getSortedRowModel: getSortedRowModel(),
  });

  const apiVal = data?.api_equivalent_cost_micro_usd ?? 0;
  const subFee =
    data?.subscription_period_fee_micro_usd ?? data?.subscription_monthly_fee_micro_usd ?? 0;
  const hasUserSubscriptionFee = subFee > 0;
  const maxVal = Math.max(1, apiVal, subFee);
  const apiBarWidth = (apiVal / maxVal) * 100;
  const feeBarWidth = (subFee / maxVal) * 100;

  const resolvedRange = computeTimeRange(timePreset, customRange, now);
  const firstLedgerMs = data?.daily_ledger[0]
    ? new Date(`${data.daily_ledger[0].date}T00:00:00`).getTime()
    : now.getTime();
  const effectiveStartMs = resolvedRange.all_time
    ? Math.min(firstLedgerMs, now.getTime())
    : resolvedRange.start_ms;
  const effectiveEndMs = Math.min(resolvedRange.end_ms, now.getTime());
  const elapsedDays = Math.max(1, Math.ceil((effectiveEndMs - effectiveStartMs + 1) / DAY_MS));
  const dailyAvgCostMicro = Math.round(apiVal / elapsedDays);
  const isOngoingCurrentMonth = timePreset === 'month';
  const daysInCurrentMonth = new Date(now.getFullYear(), now.getMonth() + 1, 0).getDate();
  const projectedMonthCostMicro = isOngoingCurrentMonth
    ? Math.round((apiVal / elapsedDays) * daysInCurrentMonth)
    : apiVal;
  const dailyAvgTokens = Math.round((data?.month_total_tokens ?? 0) / elapsedDays);
  const monthCacheSaved = data?.month_cache_saved_micro_usd ?? 0;
  const cacheSaveRatio =
    apiVal + monthCacheSaved > 0
      ? (monthCacheSaved / (apiVal + monthCacheSaved)) * 100
      : 0;

  const sortedProviderShares = useMemo(
    () =>
      [...(data?.provider_shares ?? [])].sort(
        (a, b) => b.cost_micro_usd - a.cost_micro_usd || b.tokens - a.tokens
      ),
    [data]
  );
  const sortedModelShares = useMemo(
    () =>
      [...(data?.model_shares ?? [])]
        .sort((a, b) => b.cost_micro_usd - a.cost_micro_usd || b.tokens - a.tokens)
        .slice(0, 5),
    [data]
  );

  return (
    <div className="space-y-4">
      {/* Header + Month Picker + Export */}
      <PageHeader title="统计" meta={<span data-testid="stats-date-span">{spanLabel}</span>}>
        <TimeRangeControl />

        <button
          type="button"
          onClick={() => setShareOpen(true)}
          disabled={!data}
          className="btn-interactive inline-flex items-center gap-1.5 px-2.5 py-1.5 text-[12px] rounded-lg cursor-pointer disabled:opacity-50"
          style={{
            backgroundColor: 'var(--bg-surface)',
            border: '1px solid var(--border-subtle)',
            color: 'var(--text-primary)',
          }}
        >
          <ReceiptText className="w-3.5 h-3.5" />
          分享账单
        </button>

        <ActionMenu
          label="导出"
          icon={<Download className="w-3.5 h-3.5" />}
          items={[
            {
              id: 'export-csv',
              label: '导出 CSV',
              onSelect: () => void handleExport('csv'),
            },
            {
              id: 'export-json',
              label: '导出 JSON',
              onSelect: () => void handleExport('json'),
            },
          ]}
        />
      </PageHeader>

      <ActionNotice text={exportNotice} kind="success" onClose={clearExportNotice} />
      {shareOpen && data && (
        <Suspense fallback={null}>
          <ShareReceiptDialog
            report={data}
            currency={currency}
            usdToCnyRate={usdToCnyRate}
            periodLabel={spanLabel}
            onClose={closeShare}
          />
        </Suspense>
      )}

      <StatStrip>
        <Stat
          label="总 Token"
          value={
            isLoading && !data ? (
              '…'
            ) : (
              <AnimatedNumber value={data?.month_total_tokens ?? 0} formatter={formatTokens} />
            )
          }
          hint={<>日均 {formatTokens(dailyAvgTokens)}</>}
        />
        <Stat
          label={`API 等效价值 (${currency})`}
          value={isLoading && !data ? '…' : <AnimatedNumber value={apiVal} formatter={costFormatter} />}
          hint={
            <>
              <span className="whitespace-nowrap">
                日均 {formatCost(dailyAvgCostMicro, currency, usdToCnyRate)}
              </span>
              {isOngoingCurrentMonth && (
                <>
                  {' · '}
                  <span className="whitespace-nowrap">
                    月末预计 {formatCost(projectedMonthCostMicro, currency, usdToCnyRate)}
                  </span>
                </>
              )}
            </>
          }
        />
        <Stat
          label={`缓存节省金额 (${currency})`}
          value={
            isLoading && !data ? (
              '…'
            ) : (
              <AnimatedNumber value={monthCacheSaved} formatter={costFormatter} />
            )
          }
          hint={<>缓存减免比例 {cacheSaveRatio.toFixed(1)}%</>}
          hintStyle={{ color: 'var(--accent-emerald)' }}
        />
        <Stat
          label="有效请求数"
          value={
            isLoading && !data ? (
              '…'
            ) : (
              <AnimatedNumber value={data?.month_total_requests ?? 0} formatter={formatExactInt} />
            )
          }
          hint={<>{data?.daily_ledger.length ?? 0} 个活跃日</>}
        />
      </StatStrip>

      {/* Monthly Cost Composition: Provider & Top 5 Models */}
      <section className="surface-card p-5">
        <div className="flex items-center justify-between mb-3">
          <h2 className="section-title">账单构成</h2>
          <span className="text-[11px] tabular-nums" style={{ color: 'var(--text-muted)' }}>
            按 {currency} API 等效费用占比排序
          </span>
        </div>

        <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
          {/* Provider Cost Share */}
          <div className="space-y-2.5">
            <div className="text-[11.5px] font-medium" style={{ color: 'var(--text-secondary)' }}>
              提供商账单占比
            </div>
            {sortedProviderShares.length > 0 ? (
              <div className="space-y-2">
                {sortedProviderShares.map((share) => {
                  const pct =
                    apiVal > 0
                      ? (share.cost_micro_usd / apiVal) * 100
                      : share.token_share_percent;
                  return (
                    <div key={share.key} className="space-y-1 text-[11.5px] tabular-nums">
                      <div className="flex items-center justify-between gap-2">
                        <span className="inline-flex items-center gap-1.5 min-w-0">
                          <span
                            className="inline-block w-2 h-2 rounded-full shrink-0"
                            style={{ backgroundColor: providerAccentColor(share.key) }}
                          />
                          <span className="truncate font-medium">
                            {providerDisplayName(share.key)}
                          </span>
                        </span>
                        <span className="shrink-0" style={{ color: 'var(--text-secondary)' }}>
                          {pct.toFixed(1)}% ·{' '}
                          <strong style={{ color: 'var(--text-primary)' }}>
                            {formatCost(share.cost_micro_usd, currency, usdToCnyRate)}
                          </strong>
                        </span>
                      </div>
                      <InlineProgressBar
                        percent={pct}
                        accentColor={providerAccentColor(share.key)}
                        heightPx={4}
                      />
                    </div>
                  );
                })}
              </div>
            ) : (
              <div className="text-[11.5px]" style={{ color: 'var(--text-muted)' }}>
                等待提供商账单数据
              </div>
            )}
          </div>

          {/* Model Top 5 Cost Share */}
          <div
            className="space-y-2.5 lg:pl-6 lg:border-l"
            style={{ borderColor: 'var(--border-hairline)' }}
          >
            <div className="text-[11.5px] font-medium" style={{ color: 'var(--text-secondary)' }}>
              主力模型账单 Top 5
            </div>
            {sortedModelShares.length > 0 ? (
              <div className="space-y-2">
                {sortedModelShares.map((share) => {
                  const pct =
                    apiVal > 0
                      ? (share.cost_micro_usd / apiVal) * 100
                      : share.token_share_percent;
                  return (
                    <div key={share.key} className="space-y-1 text-[11.5px] tabular-nums">
                      <div className="flex items-center justify-between gap-2">
                        <span className="font-mono truncate" style={{ color: 'var(--text-primary)' }} title={share.label}>
                          {share.label}
                        </span>
                        <span className="shrink-0" style={{ color: 'var(--text-secondary)' }}>
                          {pct.toFixed(1)}% ·{' '}
                          <strong style={{ color: 'var(--text-primary)' }}>
                            {formatCost(share.cost_micro_usd, currency, usdToCnyRate)}
                          </strong>
                        </span>
                      </div>
                      <InlineProgressBar
                        percent={pct}
                        accentColor="var(--accent-primary)"
                        heightPx={4}
                      />
                    </div>
                  );
                })}
              </div>
            ) : (
              <div className="text-[11.5px]" style={{ color: 'var(--text-muted)' }}>
                等待模型账单数据
              </div>
            )}
          </div>
        </div>
      </section>

      {/* 365-Day Calendar Activity Heatmap */}
      <section className="surface-card p-5">
        <div className="flex flex-wrap items-center justify-between gap-2 mb-2">
          <div className="flex items-center gap-3">
            <h2 className="section-title">365 天活跃度热力图</h2>
            <div
              data-testid="heatmap-legend"
              className="inline-flex items-center gap-1 text-[10.5px]"
              style={{ color: 'var(--text-muted)' }}
              aria-label="热力图活跃等级图例"
            >
              <span>少</span>
              {(
                [
                  [chartTheme.heatmapEmptyColor, '空闲'],
                  [chartTheme.heatmapRamp[0], '低活跃'],
                  [chartTheme.heatmapRamp[1], '中活跃'],
                  [chartTheme.heatmapRamp[2], '高用量'],
                  [chartTheme.heatmapRamp[3], '极高用量 (Top 10%)'],
                ] as const
              ).map(([color, label], idx) => (
                <span
                  key={idx}
                  title={label}
                  className="inline-block w-2.5 h-2.5 rounded-[2px]"
                  style={{
                    backgroundColor: color,
                    border: '1px solid var(--border-hairline)',
                  }}
                />
              ))}
              <span>多</span>
            </div>
            <div
              data-testid="heatmap-range-legend"
              className="inline-flex items-center gap-1 text-[10.5px]"
              style={{ color: 'var(--text-muted)' }}
              title={spanLabel}
            >
              {heatmapSpan && (
                <span
                  className="inline-block w-2.5 h-2.5 rounded-[3px]"
                  style={{ border: '1.5px solid var(--text-primary)' }}
                />
              )}
              <span>{heatmapSpan ? '所选区间' : '所选区间不在图中'}</span>
            </div>
          </div>
          <span className="text-[11.5px] tabular-nums" style={{ color: 'var(--text-muted)' }}>
            区间累计 {formatTokens(data?.month_total_tokens ?? 0)} ·{' '}
            {formatExactInt(data?.month_total_requests ?? 0)} 次请求
          </span>
        </div>
        <div
          ref={heatmapContainerRef}
          data-testid="heatmap-container"
          className="w-full overflow-x-auto"
        >
          <div className="relative" style={{ minWidth: `${heatmapLayout.minWidth}px` }}>
            <EChartBox option={heatmapOption} height={heatmapLayout.height} />
            <HeatmapRangeOutline
              span={heatmapSpan}
              originDay={heatmapRange.startDay}
              left={heatmapLayout.calendarLeft}
              top={HEATMAP_TOP}
              cellSize={heatmapLayout.cellSize}
            />
          </div>
        </div>
      </section>

      {/* Daily Ledger TanStack Table */}
      <section className="surface-card p-5">
        <h2 className="section-title mb-3">按日账单明细</h2>
        {(data?.daily_ledger.length ?? 0) === 0 ? (
          <div className="py-10 text-center text-[12.5px]" style={{ color: 'var(--text-muted)' }}>
            {spanLabel} 等待用量记录
          </div>
        ) : (
          <div className="overflow-x-auto">
            <table className="workspace-table w-full border-collapse text-left">
              <thead>
                {table.getHeaderGroups().map((hg) => (
                  <tr
                    key={hg.id}
                    className="text-[11px] font-medium uppercase tracking-wider"
                    style={{
                      color: 'var(--text-muted)',
                      borderBottom: '1px solid var(--border-hairline)',
                    }}
                  >
                    {hg.headers.map((header) => (
                      <th
                        key={header.id}
                        onClick={header.column.getToggleSortingHandler()}
                        className={`py-2 px-2 cursor-pointer select-none ${
                          header.id === 'date' || header.id === 'top_model'
                            ? 'text-left'
                            : 'text-right'
                        }`}
                      >
                        {flexRender(header.column.columnDef.header, header.getContext())}
                        {header.column.getIsSorted() === 'asc'
                          ? ' ↑'
                          : header.column.getIsSorted() === 'desc'
                            ? ' ↓'
                            : ''}
                      </th>
                    ))}
                  </tr>
                ))}
              </thead>
              <tbody>
                {table.getRowModel().rows.map((row) => (
                  <tr
                    key={row.id}
                    className="row-interactive cv-table-row"
                    style={{ borderBottom: '1px solid var(--border-hairline)' }}
                  >
                    {row.getVisibleCells().map((cell) => (
                      <td
                        key={cell.id}
                        className={`py-2.5 px-2 ${
                          cell.column.id === 'date' || cell.column.id === 'top_model'
                            ? 'text-left'
                            : 'text-right'
                        }`}
                      >
                        {flexRender(cell.column.columnDef.cell, cell.getContext())}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {/* Secondary Collapsible Subscription ROI Reference (Only When User Configured Monthly Fee > 0) */}
      {hasUserSubscriptionFee && (
        <section className="surface-card p-5">
          <button
            type="button"
            onClick={() => setRoiExpanded((prev) => !prev)}
            className="row-interactive w-full flex items-center justify-between py-2 px-1 rounded-lg cursor-pointer text-left"
          >
            <div className="flex items-center gap-2">
              {roiExpanded ? (
                <ChevronDown className="w-3.5 h-3.5" style={{ color: 'var(--text-muted)' }} />
              ) : (
                <ChevronRight className="w-3.5 h-3.5" style={{ color: 'var(--text-muted)' }} />
              )}
              <span className="text-[12.5px] font-medium" style={{ color: 'var(--text-secondary)' }}>
                订阅回本参考
              </span>
            </div>

            <div className="flex items-center gap-4 text-[12px] tabular-nums">
              <span style={{ color: 'var(--text-muted)' }}>
                区间订阅费 {formatCost(subFee, currency, usdToCnyRate)}
              </span>
              {data?.roi_multiplier !== null && data?.roi_multiplier !== undefined && (
                <span className="font-medium" style={{ color: 'var(--accent-emerald)' }}>
                  等效产出 {data.roi_multiplier.toFixed(2)}x
                </span>
              )}
            </div>
          </button>

          {roiExpanded && (
            <div className="mt-3 pl-6 pr-1 space-y-2.5">
              <div className="flex items-center gap-3">
                <span className="w-28 text-[11.5px]" style={{ color: 'var(--text-secondary)' }}>
                  API 等效产出
                </span>
                <div
                  className="flex-1 h-1.5 rounded-full overflow-hidden"
                  style={{ backgroundColor: 'var(--border-hairline)' }}
                >
                  <div
                    className="h-full w-full rounded-full"
                    style={{
                      transform: `scaleX(${Math.max(0, Math.min(1, apiBarWidth / 100))})`,
                      transformOrigin: 'left center',
                      backgroundColor: 'var(--accent-emerald)',
                      transition: 'transform 280ms cubic-bezier(0.16, 1, 0.3, 1)',
                    }}
                  />
                </div>
                <span
                  className="w-24 text-right text-[11.5px] tabular-nums"
                  style={{ color: 'var(--text-primary)' }}
                >
                  {formatCost(apiVal, currency, usdToCnyRate)}
                </span>
              </div>

              <div className="flex items-center gap-3">
                <span className="w-28 text-[11.5px]" style={{ color: 'var(--text-secondary)' }}>
                  订阅费基准
                </span>
                <div
                  className="flex-1 h-1.5 rounded-full overflow-hidden"
                  style={{ backgroundColor: 'var(--border-hairline)' }}
                >
                  <div
                    className="h-full w-full rounded-full"
                    style={{
                      transform: `scaleX(${Math.max(0, Math.min(1, feeBarWidth / 100))})`,
                      transformOrigin: 'left center',
                      backgroundColor: 'var(--accent-primary)',
                      transition: 'transform 280ms cubic-bezier(0.16, 1, 0.3, 1)',
                    }}
                  />
                </div>
                <span
                  className="w-24 text-right text-[11.5px] tabular-nums"
                  style={{ color: 'var(--text-secondary)' }}
                >
                  {formatCost(subFee, currency, usdToCnyRate)}
                </span>
              </div>
            </div>
          )}
        </section>
      )}
    </div>
  );
}
