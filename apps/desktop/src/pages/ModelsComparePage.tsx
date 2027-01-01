import { Suspense, lazy, useMemo, useState, type ReactNode } from 'react';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { useShallow } from 'zustand/react/shallow';
import { InfoTooltip } from '../components/InfoTooltip';
import { InlineProgressBar } from '../components/InlineProgressBar';
import { PageHeader, Stat, StatStrip } from '../components/PageLayout';
import { TimeRangeControl } from '../components/TimeRangeControl';
import {
  formatCost,
  formatDurationMs,
  formatPercent,
  formatTokens,
  formatTps,
  providerAccentColor,
  providerDisplayName,
} from '../lib/format';
import { ipc } from '../lib/ipc';
import { CLOCK_REFRESH_MS } from '../lib/liveRefresh';
import {
  applyPriceBasis,
  buildModelComparison,
  buildProviderComparison,
  PRICE_BASIS_OPTIONS,
  sortComparisonRows,
  type ComparisonSortKey,
  type PriceBasis,
} from '../lib/modelComparison';
import {
  buildCustomRangeKey,
  computeTimeRange,
  formatResolvedDateSpan,
  selectCustomRange,
  useWorkspaceStore,
} from '../stores/workspaceStore';
import type { AnalyticsFilter } from '../types/ipc';

const ModelsPricingPage = lazy(() =>
  import('./ModelsPricingPage').then((m) => ({ default: m.ModelsPricingPage }))
);
const SpeedLatencyPage = lazy(() =>
  import('./SpeedLatencyPage').then((m) => ({ default: m.SpeedLatencyPage }))
);

type CompareView = 'compare' | 'cost' | 'speed' | 'catalog';

const VIEWS: Array<{ id: CompareView; label: string }> = [
  { id: 'compare', label: '综合对比' },
  { id: 'cost', label: '开销' },
  { id: 'speed', label: '速度' },
  { id: 'catalog', label: '单价目录' },
];

const TABLE_CLASS = 'w-full min-w-[752px] table-fixed border-collapse text-left text-[12px] [&_tr>*]:px-1.5 [&_th]:whitespace-nowrap [&_td]:[overflow-wrap:anywhere]';
const PRICE_LABEL = '均价 / M';
const PRICE_HINT = '每百万 Token 均价';
const COST_HINT = '等效费用始终按 API 实付计算。';

interface SortColumn {
  id: ComparisonSortKey;
  label: string;
  hint?: string;
}

const PROVIDER_COLUMNS: SortColumn[] = [
  { id: 'total_tokens', label: 'Token 占比' },
  { id: 'cost_micro_usd', label: '等效费用', hint: COST_HINT },
  { id: 'cost_per_m_micro_usd', label: PRICE_LABEL, hint: PRICE_HINT },
  { id: 'cache_hit_ratio', label: '缓存命中' },
  { id: 'mean_tps', label: '平均速率' },
  { id: 'p95_tps', label: 'P95 速率' },
  { id: 'avg_ttft_ms', label: '首字延迟' },
];

const MODEL_COLUMNS: SortColumn[] = [
  { id: 'total_tokens', label: 'Token' },
  { id: 'cost_micro_usd', label: '等效费用', hint: COST_HINT },
  { id: 'cost_per_m_micro_usd', label: PRICE_LABEL, hint: PRICE_HINT },
  { id: 'cache_hit_ratio', label: '缓存命中' },
  { id: 'mean_tps', label: '平均速率' },
  { id: 'avg_ttft_ms', label: '首字延迟' },
];

/** Sort column and direction of one comparison table; clicking the active column reverses it. */
function useComparisonSort() {
  const [key, setKey] = useState<ComparisonSortKey>('total_tokens');
  const [desc, setDesc] = useState(true);
  const toggle = (next: ComparisonSortKey) => {
    if (next === key) {
      setDesc((d) => !d);
    } else {
      setKey(next);
      // Lower is better for unit price and latency.
      setDesc(next !== 'cost_per_m_micro_usd' && next !== 'avg_ttft_ms');
    }
  };
  return { key, desc, toggle };
}

function SortHeaders({
  columns,
  sort,
  basisTag,
}: {
  columns: SortColumn[];
  sort: ReturnType<typeof useComparisonSort>;
  basisTag: ReactNode;
}) {
  return columns.map((col) => {
    const active = sort.key === col.id;
    return (
      <th
        key={col.id}
        title={col.hint}
        tabIndex={0}
        onClick={() => sort.toggle(col.id)}
        onKeyDown={(event) => {
          if (event.key !== 'Enter' && event.key !== ' ') return;
          event.preventDefault();
          sort.toggle(col.id);
        }}
        aria-sort={active ? (sort.desc ? 'descending' : 'ascending') : 'none'}
        className="py-2 text-right cursor-pointer select-none hover:text-[var(--text-primary)]"
      >
        {col.label}
        {active ? (sort.desc ? ' ↓' : ' ↑') : ''}
        {col.id === 'cost_per_m_micro_usd' && basisTag}
      </th>
    );
  });
}

/** Merged 模型对比 page: price, usage and speed comparison across models and providers. */
export function ModelsComparePage() {
  const [view, setView] = useState<CompareView>('compare');

  return (
    <div className="space-y-4">
      <PageHeader title="模型对比">
        {view !== 'catalog' && <TimeRangeControl />}
      </PageHeader>

      <div className="seg-group" role="tablist">
        {VIEWS.map((v) => {
          const active = view === v.id;
          return (
            <button
              key={v.id}
              type="button"
              role="tab"
              aria-selected={active}
              data-active={active}
              onClick={() => setView(v.id)}
              className="seg-pill px-4 py-1 text-[12.5px] cursor-pointer whitespace-nowrap"
              style={{
                color: active ? 'var(--accent-tonal-text)' : 'var(--text-secondary)',
                fontWeight: active ? 500 : 400,
              }}
            >
              {v.label}
            </button>
          );
        })}
      </div>

      {view === 'compare' && <ComparisonView />}
      {view !== 'compare' && (
        <Suspense fallback={null}>
          {view === 'cost' && <ModelsPricingPage embedded view="efficiency" />}
          {view === 'speed' && <SpeedLatencyPage embedded />}
          {view === 'catalog' && <ModelsPricingPage embedded view="catalog" />}
        </Suspense>
      )}
    </div>
  );
}

function ComparisonView() {
  const {
    timePreset,
    customStartDate,
    customEndDate,
    customPrecise,
    customStartMs,
    customEndMs,
    providerFilter,
    deviceFilter,
    tzOffsetMinutes,
    currency,
    usdToCnyRate,
    windowVisible,
    getFilter,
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
      tzOffsetMinutes: s.tzOffsetMinutes,
      currency: s.currency,
      usdToCnyRate: s.usdToCnyRate,
      windowVisible: s.windowVisible,
      getFilter: s.getFilter,
    }))
  );
  const rangeFields = { customStartDate, customEndDate, customPrecise, customStartMs, customEndMs };
  const customRange = selectCustomRange(rangeFields);
  const customRangeKey = buildCustomRangeKey(rangeFields);
  const providerSort = useComparisonSort();
  const modelSort = useComparisonSort();
  const [priceBasis, setPriceBasis] = useState<PriceBasis>('actual');

  // Same primitive query keys as the 开销 / 速度 views so switching views reuses the cache.
  const { data: models, isLoading: modelsLoading } = useQuery({
    queryKey: ['models_pricing', timePreset, customRangeKey, providerFilter, deviceFilter, tzOffsetMinutes],
    queryFn: () => ipc.getModelsPricing(getFilter()),
    placeholderData: keepPreviousData,
  });
  const { data: speed, isLoading: speedLoading } = useQuery({
    queryKey: ['speed_latency', timePreset, customRangeKey, providerFilter, deviceFilter, tzOffsetMinutes],
    queryFn: () => {
      const range = computeTimeRange(timePreset, customRange);
      const f: AnalyticsFilter = {
        start_ms: range.start_ms,
        end_ms: range.end_ms,
        provider_id: providerFilter === 'all' ? null : providerFilter,
        device_id: deviceFilter === 'all' ? null : deviceFilter,
        tz_offset_minutes: tzOffsetMinutes,
        all_time: range.all_time,
      };
      return ipc.getSpeedLatency(f);
    },
    placeholderData: keepPreviousData,
    refetchInterval: windowVisible ? CLOCK_REFRESH_MS : false,
  });

  const modelRows = useMemo(() => buildModelComparison(models, speed), [models, speed]);
  const basisOption =
    PRICE_BASIS_OPTIONS.find((o) => o.id === priceBasis) ?? PRICE_BASIS_OPTIONS[0];
  const providerRows = useMemo(
    () => applyPriceBasis(buildProviderComparison(modelRows, speed, models), priceBasis),
    [modelRows, speed, models, priceBasis]
  );
  // Per-1M price under the selected basis; providers without a paid plan fall back to API 实付.
  const basisRows = useMemo(() => applyPriceBasis(modelRows, priceBasis), [modelRows, priceBasis]);
  const sortedModels = useMemo(
    () => sortComparisonRows(basisRows, modelSort.key, modelSort.desc),
    [basisRows, modelSort.key, modelSort.desc]
  );
  const sortedProviders = useMemo(
    () => sortComparisonRows(providerRows, providerSort.key, providerSort.desc),
    [providerRows, providerSort.key, providerSort.desc]
  );

  const bestValue = useMemo(() => {
    // A fallback price is on another basis, so it cannot be the cheapest on this one.
    const priced = basisRows.filter((r) => r.cost_per_m_micro_usd !== null && !r.price_fallback);
    const cheapest = sortComparisonRows(priced, 'cost_per_m_micro_usd', false)[0] ?? null;
    const fastest = sortComparisonRows(modelRows, 'mean_tps', true)[0] ?? null;
    const snappiest = sortComparisonRows(modelRows, 'avg_ttft_ms', false)[0] ?? null;
    const top = modelRows[0] ?? null;
    return { cheapest, fastest, snappiest, top };
  }, [modelRows, basisRows]);

  const providerExtremes = useMemo(() => {
    if (providerRows.length <= 1) {
      return { fastestId: null as string | null, cheapestId: null as string | null };
    }
    const fastest = [...providerRows]
      .filter((p) => p.mean_tps !== null && p.mean_tps > 0)
      .sort((a, b) => (b.mean_tps ?? 0) - (a.mean_tps ?? 0))[0];
    const cheapest = [...providerRows]
      .filter((p) => p.cost_per_m_micro_usd !== null && !p.price_fallback)
      .sort((a, b) => (a.cost_per_m_micro_usd ?? 0) - (b.cost_per_m_micro_usd ?? 0))[0];
    return {
      fastestId: fastest?.provider_id ?? null,
      cheapestId: cheapest?.provider_id ?? null,
    };
  }, [providerRows]);

  const loading = (modelsLoading && !models) || (speedLoading && !speed);
  const fmtPrice = (v: number | null) => (v === null ? '—' : formatCost(v, currency, usdToCnyRate));
  /** A blended price under the selected basis. */
  const fmtPerM = (v: number | null) =>
    v === null ? '—' : formatCost(v, currency, usdToCnyRate, basisOption.decimals);
  const basisTag = (
    <span className="block text-[10px] font-normal" style={{ color: 'var(--text-muted)' }}>
      {basisOption.label}
    </span>
  );

  if (loading) {
    return (
      <div className="py-12 text-center" style={{ color: 'var(--text-muted)' }}>
        汇总模型数据…
      </div>
    );
  }
  if (modelRows.length === 0) {
    return (
      <div className="py-12 text-center text-[12.5px]" style={{ color: 'var(--text-muted)' }}>
        {formatResolvedDateSpan(timePreset, customRange)} 等待模型调用数据
      </div>
    );
  }

  return (
    <div className="space-y-4" data-testid="models-compare-view">
      {/* One price basis for the headline and both tables */}
      <div className="flex items-center gap-1.5">
        <div
          className="seg-group"
          role="radiogroup"
          aria-label="价格口径"
        >
          {PRICE_BASIS_OPTIONS.map((o) => {
            const active = priceBasis === o.id;
            return (
              <button
                key={o.id}
                type="button"
                role="radio"
                aria-checked={active}
                data-active={active}
                onClick={() => setPriceBasis(o.id)}
                className="seg-pill px-2.5 py-0.5 text-[11.5px] cursor-pointer whitespace-nowrap"
                style={{
                  color: active ? 'var(--accent-tonal-text)' : 'var(--text-secondary)',
                  fontWeight: active ? 500 : 400,
                }}
              >
                {o.label}
              </button>
            );
          })}
        </div>
        <InfoTooltip label="价格口径说明">
          <p data-testid="price-basis-hint">{basisOption.hint}</p>
          <p className="text-[var(--text-secondary)]">{COST_HINT}</p>
        </InfoTooltip>
      </div>
      <StatStrip>
        {(
          [
            { label: '主力模型', row: bestValue.top, value: bestValue.top ? formatTokens(bestValue.top.total_tokens) : '—' },
            { label: `均价最低（${basisOption.label}）`, row: bestValue.cheapest, value: bestValue.cheapest ? `${fmtPerM(bestValue.cheapest.cost_per_m_micro_usd)} / M` : '—' },
            { label: '速率最快', row: bestValue.fastest, value: formatTps(bestValue.fastest?.mean_tps) },
            { label: '首字最快', row: bestValue.snappiest, value: formatDurationMs(bestValue.snappiest?.avg_ttft_ms) },
          ] as const
        ).map((item) => (
          <Stat
            key={item.label}
            label={item.label}
            value={item.value}
            hint={<span className="font-mono">{item.row ? item.row.model_id : '—'}</span>}
            hintTitle={item.row?.model_id}
          />
        ))}
      </StatStrip>

      {/* Provider comparison */}
      <section className="surface-card p-5">
        <h2 className="section-title mb-3">提供商对比</h2>
        <div className="overflow-x-auto">
          <table className={TABLE_CLASS} data-testid="provider-compare-table">
            <colgroup>
              <col style={{ width: '156px' }} />
              {PROVIDER_COLUMNS.map((col) => (
                <col key={col.id} />
              ))}
            </colgroup>
            <thead>
              <tr
                className="text-[11px] font-medium uppercase tracking-wider"
                style={{ color: 'var(--text-muted)', borderBottom: '1px solid var(--border-hairline)' }}
              >
                <th className="py-2">提供商</th>
                <SortHeaders columns={PROVIDER_COLUMNS} sort={providerSort} basisTag={basisTag} />
              </tr>
            </thead>
            <tbody>
              {sortedProviders.map((p) => {
                const isFastestProvider = providerExtremes.fastestId === p.provider_id;
                const isCheapestProvider = providerExtremes.cheapestId === p.provider_id;
                return (
                <tr key={p.provider_id} className="row-interactive" style={{ borderBottom: '1px solid var(--border-hairline)' }}>
                  <td className="py-2.5 font-medium">
                    <div className="flex items-center gap-1.5">
                      <span className="w-2 h-2 rounded-full shrink-0" style={{ backgroundColor: providerAccentColor(p.provider_id) }} />
                      <span className="truncate" title={providerDisplayName(p.provider_id)}>{providerDisplayName(p.provider_id)}</span>
                    </div>
                    <span className="block pl-3.5 text-[11px] font-normal" style={{ color: 'var(--text-muted)' }}>
                      {p.model_count} 模型
                    </span>
                  </td>
                  <td className="py-2.5 text-right tabular-nums">
                    <span className="block mb-1">{formatTokens(p.total_tokens)}</span>
                    <InlineProgressBar percent={p.token_share * 100} accentColor={providerAccentColor(p.provider_id)} heightPx={4} />
                  </td>
                  <td className="py-2.5 text-right tabular-nums">{formatCost(p.cost_micro_usd, currency, usdToCnyRate)}</td>
                  <td
                    className="py-2.5 text-right tabular-nums"
                    style={p.price_fallback ? { color: 'var(--text-muted)' } : undefined}
                    title={
                      [p.price_fallback && 'API 实付', p.price_partial && '不含没有单价的模型']
                        .filter(Boolean)
                        .join('，') || undefined
                    }
                  >
                    {isCheapestProvider ? (
                      <span
                        className="inline-block px-1.5 py-0.5 rounded font-semibold"
                        style={{ backgroundColor: 'var(--status-live-soft)', color: 'var(--accent-emerald)' }}
                        title="均价最低"
                      >
                        {fmtPerM(p.cost_per_m_micro_usd)}
                      </span>
                    ) : (
                      fmtPerM(p.cost_per_m_micro_usd)
                    )}
                    {p.price_partial && '*'}
                  </td>
                  <td className="py-2.5 text-right tabular-nums">{p.cache_hit_ratio === null ? '—' : formatPercent(p.cache_hit_ratio, true)}</td>
                  <td className="py-2.5 text-right tabular-nums" style={{ color: 'var(--text-primary)' }}>
                    {isFastestProvider ? (
                      <span
                        className="inline-block px-1.5 py-0.5 rounded font-semibold"
                        style={{ backgroundColor: 'var(--accent-tonal-bg)', color: 'var(--accent-tonal-text)' }}
                        title="最快速率"
                      >
                        {formatTps(p.mean_tps)}
                      </span>
                    ) : (
                      formatTps(p.mean_tps)
                    )}
                  </td>
                  <td className="py-2.5 text-right tabular-nums">{formatTps(p.p95_tps)}</td>
                  <td className="py-2.5 text-right tabular-nums">{formatDurationMs(p.avg_ttft_ms)}</td>
                </tr>
                );
              })}
            </tbody>
          </table>
        </div>
        {providerRows.some((p) => p.price_partial) && (
          <p className="mt-2 text-[11px]" style={{ color: 'var(--text-muted)' }}>
            * 部分模型没有单价，均价未计入它们的用量。
          </p>
        )}
      </section>

      {/* Model comparison */}
      <section className="surface-card p-5">
        <h2 className="section-title mb-3">模型对比</h2>
        <div className="overflow-x-auto">
          <table className={TABLE_CLASS} data-testid="model-compare-table">
            <colgroup>
              <col style={{ width: '196px' }} />
              {MODEL_COLUMNS.map((col) => (
                <col key={col.id} />
              ))}
              <col />
            </colgroup>
            <thead>
              <tr
                className="text-[11px] font-medium uppercase tracking-wider"
                style={{ color: 'var(--text-muted)', borderBottom: '1px solid var(--border-hairline)' }}
              >
                <th className="py-2">模型</th>
                <SortHeaders columns={MODEL_COLUMNS} sort={modelSort} basisTag={basisTag} />
                <th className="py-2 text-right">输出标价 / M</th>
              </tr>
            </thead>
            <tbody>
              {sortedModels.map((r) => {
                const isFastest = sortedModels.length > 1 && r.key === bestValue.fastest?.key;
                const isCheapest = sortedModels.length > 1 && r.key === bestValue.cheapest?.key;
                return (
                <tr key={r.key} className="row-interactive" style={{ borderBottom: '1px solid var(--border-hairline)' }}>
                  <td className="py-2.5">
                    <span className="font-mono line-clamp-2" title={r.model_id}>
                      {r.model_id}
                    </span>
                    <div className="flex items-center gap-1.5 text-[11px]" style={{ color: 'var(--text-muted)' }}>
                      <span className="w-2 h-2 rounded-full shrink-0" style={{ backgroundColor: providerAccentColor(r.provider_id) }} />
                      <span className="truncate" title={providerDisplayName(r.provider_id)}>
                        {providerDisplayName(r.provider_id)}
                      </span>
                    </div>
                  </td>
                  <td className="py-2.5 text-right tabular-nums font-medium">{formatTokens(r.total_tokens)}</td>
                  <td className="py-2.5 text-right tabular-nums">{formatCost(r.cost_micro_usd, currency, usdToCnyRate)}</td>
                  <td
                    className="py-2.5 text-right tabular-nums"
                    style={r.price_fallback ? { color: 'var(--text-muted)' } : undefined}
                    title={r.price_fallback ? 'API 实付' : undefined}
                  >
                    {isCheapest ? (
                      <span
                        className="inline-block px-1.5 py-0.5 rounded font-semibold"
                        style={{ backgroundColor: 'var(--status-live-soft)', color: 'var(--accent-emerald)' }}
                        title="均价最低"
                      >
                        {fmtPerM(r.cost_per_m_micro_usd)}
                      </span>
                    ) : (
                      fmtPerM(r.cost_per_m_micro_usd)
                    )}
                  </td>
                  <td className="py-2.5 text-right tabular-nums">{r.cache_hit_ratio === null ? '—' : formatPercent(r.cache_hit_ratio, true)}</td>
                  <td className="py-2.5 text-right tabular-nums" style={{ color: 'var(--text-primary)' }}>
                    {isFastest ? (
                      <span
                        className="inline-block px-1.5 py-0.5 rounded font-semibold"
                        style={{ backgroundColor: 'var(--accent-tonal-bg)', color: 'var(--accent-tonal-text)' }}
                        title="最快速率"
                      >
                        {formatTps(r.mean_tps)}
                      </span>
                    ) : (
                      formatTps(r.mean_tps)
                    )}
                  </td>
                  <td className="py-2.5 text-right tabular-nums">{formatDurationMs(r.avg_ttft_ms)}</td>
                  <td className="py-2.5 text-right tabular-nums" style={{ color: 'var(--text-secondary)' }}>{fmtPrice(r.output_price_per_m_micro_usd)}</td>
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
