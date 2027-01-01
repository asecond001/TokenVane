import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useShallow } from 'zustand/react/shallow';
import {
  ChevronDown,
  ChevronUp,
  ExternalLink,
  Maximize2,
  Minimize2,
  SlidersHorizontal,
  X,
} from 'lucide-react';
import { InlineProgressBar } from '../components/InlineProgressBar';
import { LiveSpeedBadge } from '../components/LiveSpeedBadge';
import { QuotaList } from '../components/QuotaList';
import { TodayCost, TodayRequests, TodayTokens } from '../components/TodayMetric';
import {
  FLOATING_MODULES,
  computeFloatingDimensions,
  computeFloatingLayout,
  floatingListRows,
  floatingModuleMeta,
  isModuleEnabled,
  moveFloatingModule,
  saveLastFloatingQuotaSize,
  toggleFloatingModule,
  useFloatingConfig,
  type FloatingModuleId,
  type FloatingWindowConfig,
  type QuotaContentSize,
} from '../lib/floatingConfig';
import {
  formatPercent,
  formatSessionDisplayName,
  formatTokens,
  formatTps,
  providerAccentColor,
  providerDisplayName,
  quotaSeverityColor,
  remainingPercentFromUsed,
} from '../lib/format';
import { ipc, isTauriRuntime, onFloatingVisibilityChanged } from '../lib/ipc';
import { quotaGroups, quotaResetText, tightestQuota } from '../lib/quota';
import { TRAY_SUMMARY_QUERY_KEY } from '../lib/queryKeys';
import { hydrateThemeFromBackend, useWorkspaceStore } from '../stores/workspaceStore';
import type { AnalyticsFilter, ThemeMode } from '../types/ipc';
import { LIVE_CLOCK_REFRESH_MS } from '../lib/liveRefresh';

function normalizeThemeMode(raw: string | undefined | null): ThemeMode {
  return raw === 'light' || raw === 'dark' || raw === 'system' ? raw : 'dark';
}

/** Today-overview refresh for the heavier modules (pulse / models / cache). */
const OVERVIEW_REFRESH_MS = 30_000;

function todayFilter(tzOffsetMinutes: number): AnalyticsFilter {
  const now = new Date();
  const start = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  return {
    start_ms: start,
    end_ms: now.getTime(),
    provider_id: null,
    device_id: null,
    tz_offset_minutes: tzOffsetMinutes,
    all_time: false,
  };
}

/**
 * Always-on-top floating monitor. Content is composed from user-ordered
 * modules: metric "stats" in a strip at the top and "panels" in a grid that
 * gains columns and list rows as the window grows. Quotas come first, as in the tray popup.
 */
export function FloatingMonitorPage() {
  const [floatingConfig, updateFloatingConfig] = useFloatingConfig();
  const [customizing, setCustomizing] = useState(false);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const [viewport, setViewport] = useState<{ width: number; height: number }>(() => ({
    width: typeof window !== 'undefined' && window.innerWidth > 0 ? window.innerWidth : 304,
    height: typeof window !== 'undefined' && window.innerHeight > 0 ? window.innerHeight : 248,
  }));

  const {
    tzOffsetMinutes,
    currency: storeCurrency,
    usdToCnyRate: storeRate,
    resolvedTheme,
    setCurrency,
    setUsdToCnyRate,
  } = useWorkspaceStore(
    useShallow((s) => ({
      tzOffsetMinutes: s.tzOffsetMinutes,
      currency: s.currency,
      usdToCnyRate: s.usdToCnyRate,
      resolvedTheme: s.resolvedTheme,
      setCurrency: s.setCurrency,
      setUsdToCnyRate: s.setUsdToCnyRate,
    }))
  );

  useEffect(() => {
    if (typeof document === 'undefined') return;
    document.documentElement.dataset.floatingView = 'true';
    return () => {
      delete document.documentElement.dataset.floatingView;
    };
  }, []);

  // The window is pre-created hidden at startup; only poll while it is on screen.
  // Outside Tauri (browser preview / tests) it is always considered visible.
  const [onScreen, setOnScreen] = useState(() => !isTauriRuntime());
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void onFloatingVisibilityChanged((visible) => setOnScreen(visible)).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    void ipc
      .getFloatingWindowVisible()
      .then((visible) => {
        if (!disposed) setOnScreen(visible);
      })
      .catch(() => {
        if (!disposed) setOnScreen(true);
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (typeof window === 'undefined' || !onScreen) return;
    const syncSize = () => {
      const w = window.innerWidth || rootRef.current?.offsetWidth || 304;
      const h = window.innerHeight || rootRef.current?.offsetHeight || 248;
      setViewport((prev) => (prev.width === w && prev.height === h ? prev : { width: w, height: h }));
    };
    syncSize();
    window.addEventListener('resize', syncSize);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined' && rootRef.current) {
      observer = new ResizeObserver(() => syncSize());
      observer.observe(rootRef.current);
    }
    return () => {
      window.removeEventListener('resize', syncSize);
      observer?.disconnect();
    };
  }, [onScreen]);

  const { data: prefs } = useQuery({
    queryKey: ['preferences'],
    queryFn: () => ipc.getPreferences(),
    enabled: onScreen,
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
    refetchInterval: onScreen ? LIVE_CLOCK_REFRESH_MS : false,
  });

  const currency = prefs?.currency ?? summary?.currency ?? storeCurrency;
  const rate = prefs?.usd_to_cny_rate ?? summary?.usd_to_cny_rate ?? storeRate;
  const quotas = useMemo(() => quotaGroups(summary), [summary]);
  const quotaSignature = useMemo(
    () => `${viewport.width}|${quotas.map((g) => `${g.key}:${g.windows.length}`).join(',')}`,
    [viewport.width, quotas]
  );
  const [measuredQuota, setMeasuredQuota] = useState<{ key: string; height: number } | null>(null);
  const handleQuotaNaturalHeight = useCallback(
    (height: number) => {
      if (!Number.isFinite(height) || height <= 0) return;
      setMeasuredQuota((prev) =>
        prev && prev.key === quotaSignature && Math.abs(prev.height - height) <= 1
          ? prev
          : { key: quotaSignature, height }
      );
    },
    [quotaSignature]
  );
  const quotaSize: QuotaContentSize = useMemo(
    () => ({
      groups: quotas.length,
      windows: quotas.reduce((total, group) => total + group.windows.length, 0),
      naturalHeight: measuredQuota?.key === quotaSignature ? measuredQuota.height : undefined,
    }),
    [quotas, measuredQuota, quotaSignature]
  );

  const lastSavedQuotaSizeRef = useRef<QuotaContentSize | null>(null);
  useEffect(() => {
    if (!summary) return;
    const prev = lastSavedQuotaSizeRef.current;
    if (
      prev &&
      prev.groups === quotaSize.groups &&
      prev.windows === quotaSize.windows &&
      prev.naturalHeight === quotaSize.naturalHeight
    ) {
      return;
    }
    lastSavedQuotaSizeRef.current = quotaSize;
    saveLastFloatingQuotaSize(quotaSize);
  }, [summary, quotaSize]);

  const isCompactViewport = floatingConfig.compact || viewport.height <= 68;

  const expandedLayout = useMemo(
    () => computeFloatingLayout(floatingConfig.modules, viewport.width, viewport.height, quotaSize),
    [floatingConfig.modules, viewport.width, viewport.height, quotaSize]
  );

  // Only poll the heavier today overview when a rendered module actually needs it.
  const needsOverview = useMemo(() => {
    if (isCompactViewport) return false;
    const visibleIds = [
      ...expandedLayout.stats,
      ...expandedLayout.rows.flatMap((row) => row.panels),
    ];
    return visibleIds.some((id) => floatingModuleMeta(id).needsOverview);
  }, [isCompactViewport, expandedLayout]);

  const { data: overview } = useQuery({
    queryKey: ['floating-overview', tzOffsetMinutes],
    queryFn: () => ipc.getOverview(todayFilter(tzOffsetMinutes)),
    enabled: needsOverview && onScreen,
    refetchInterval: onScreen ? OVERVIEW_REFRESH_MS : false,
  });

  const resizeFor = (nextCfg: FloatingWindowConfig) => {
    if (!nextCfg.compact) {
      const dims = computeFloatingDimensions(nextCfg, viewport.width, quotaSize);
      void ipc.setFloatingWindowCompact(false, dims.width, dims.height);
    }
  };

  const handleToggleCompact = () => {
    const nextCompact = !floatingConfig.compact;
    setCustomizing(false);
    const nextCfg = updateFloatingConfig({ compact: nextCompact });
    if (nextCompact) {
      void ipc.setFloatingWindowCompact(true);
    } else {
      resizeFor(nextCfg);
    }
  };

  const handleToggleModule = (id: FloatingModuleId) => {
    resizeFor(updateFloatingConfig({ modules: toggleFloatingModule(floatingConfig.modules, id) }));
  };

  const handleMoveModule = (id: FloatingModuleId, delta: -1 | 1) => {
    updateFloatingConfig({ modules: moveFloatingModule(floatingConfig.modules, id, delta) });
  };

  const handleClose = () => {
    void ipc.toggleFloatingWindow();
  };

  const handleDragStart = (e: React.MouseEvent) => {
    if (e.button !== 0 || !isTauriRuntime()) return;
    void getCurrentWindow().startDragging();
  };

  const handleResizeDragStart = (e: React.MouseEvent) => {
    e.stopPropagation();
    if (e.button !== 0 || !isTauriRuntime()) return;
    const win = getCurrentWindow() as unknown as {
      startResizeDragging?: (direction: string) => Promise<void>;
    };
    if (typeof win.startResizeDragging === 'function') {
      void win.startResizeDragging('SouthEast');
    }
  };

  if (!onScreen) {
    return null;
  }

  const isLight = resolvedTheme === 'light';
  const alpha = floatingConfig.opacity;
  const lowAlpha = Math.max(0.5, alpha - 0.1);
  const surfaceGradient = isLight
    ? `linear-gradient(155deg, rgba(255, 255, 255, ${alpha}) 0%, rgba(242, 245, 252, ${lowAlpha}) 100%)`
    : `linear-gradient(155deg, rgba(26, 30, 44, ${alpha}) 0%, rgba(13, 16, 25, ${lowAlpha}) 100%)`;
  const borderColor = isLight ? 'rgba(15, 23, 42, 0.14)' : 'rgba(255, 255, 255, 0.14)';
  const specularRim = isLight
    ? 'inset 0 1px 0 rgba(255, 255, 255, 0.92), 0 12px 32px -10px rgba(15, 23, 42, 0.22)'
    : 'inset 0 1px 0 rgba(255, 255, 255, 0.18), 0 14px 36px -10px rgba(0, 0, 0, 0.65)';

  if (isCompactViewport) {
    const tightest = isModuleEnabled(floatingConfig, 'quotas') ? tightestQuota(quotas) : null;
    const tightestRemaining = tightest && remainingPercentFromUsed(tightest.win.used_percent).toFixed(0);
    return (
      <div
        ref={rootRef}
        data-theme={resolvedTheme}
        className="h-screen w-screen flex items-center justify-between gap-2 px-3.5 select-none overflow-visible rounded-full"
        style={{
          backgroundImage: surfaceGradient,
          color: 'var(--text-primary)',
          border: `1px solid ${borderColor}`,
          boxShadow: specularRim,
        }}
      >
        <div
          data-tauri-drag-region
          onMouseDown={handleDragStart}
          className="flex items-center gap-2 min-w-0 flex-1 h-full cursor-move"
          title="拖动悬浮窗"
        >
          <span
            className="inline-block w-2 h-2 rounded-full shrink-0 collector-dot-live"
            style={{ backgroundColor: 'var(--accent-emerald)' }}
          />
          {tightest && (
            <span
              className="flex items-baseline gap-1 min-w-0 text-[11.5px] font-semibold tabular-nums"
              title={`${providerDisplayName(tightest.group.providerId)} · ${tightest.win.label} · 剩余 ${tightestRemaining}% · 距重置 ${quotaResetText(tightest.win)}`}
            >
              <span className="truncate">{providerDisplayName(tightest.group.providerId)}</span>
              <span
                className="shrink-0"
                style={{ color: quotaSeverityColor(tightest.win.used_percent, tightest.win.alert_level) }}
              >
                剩 {tightestRemaining}%
              </span>
            </span>
          )}
          {isModuleEnabled(floatingConfig, 'tokens') && (
            <span className="text-[13px] font-semibold tabular-nums shrink-0">
              <TodayTokens value={summary?.today_tokens} />
            </span>
          )}
          {isModuleEnabled(floatingConfig, 'cost') && viewport.width >= (tightest ? 300 : 190) && (
            <span className="text-[11px] tabular-nums shrink-0" style={{ color: 'var(--text-secondary)' }}>
              <TodayCost value={summary?.today_cost_micro_usd} currency={currency} rate={rate} />
            </span>
          )}
          {isModuleEnabled(floatingConfig, 'speed') && viewport.width >= (tightest ? 380 : 235) && (
            <LiveSpeedBadge
              activeSessions={summary?.active_sessions}
              liveModelSpeeds={summary?.live_model_speeds}
              align="left"
              placement="bottom"
              className="shrink-0"
            >
              {(breakdown) => (
                <span className="text-[10.5px] tabular-nums cursor-default" style={{ color: 'var(--accent-sky)' }}>
                  {formatTps(breakdown.primaryTps)}
                </span>
              )}
            </LiveSpeedBadge>
          )}
        </div>
        <div className="flex items-center gap-0.5 shrink-0">
          <IconButton label="展开悬浮窗" onClick={handleToggleCompact}>
            <Maximize2 className="w-3 h-3" />
          </IconButton>
          <IconButton label="关闭悬浮窗" onClick={handleClose}>
            <X className="w-3 h-3" />
          </IconButton>
        </div>
      </div>
    );
  }

  // ---- Expanded, modular layout ----
  const { statsPerRow, stats: statIds, rows: panelRows } = expandedLayout;
  const isNarrow = viewport.width < 255;
  const isShort = viewport.height < 185;
  const heroFont =
    viewport.width >= 470 && viewport.height >= 300
      ? 'text-[24px] leading-[28px]'
      : isNarrow || isShort
        ? 'text-[17px] leading-[21px]'
        : 'text-[20px] leading-[24px]';

  const renderStat = (id: FloatingModuleId): ReactNode => {
    switch (id) {
      case 'tokens':
        return (
          <StatCell key={id} label="今日 Token">
            <div className={`${heroFont} font-semibold tracking-tight tabular-nums whitespace-nowrap truncate`}>
              <TodayTokens value={summary?.today_tokens} />
            </div>
          </StatCell>
        );
      case 'cost':
        return (
          <StatCell key={id} label="今日等效">
            <div className="text-[15px] leading-[22px] font-semibold tabular-nums whitespace-nowrap truncate">
              <TodayCost value={summary?.today_cost_micro_usd} currency={currency} rate={rate} />
            </div>
          </StatCell>
        );
      case 'speed':
        return (
          <LiveSpeedBadge
            key={id}
            activeSessions={summary?.active_sessions}
            liveModelSpeeds={summary?.live_model_speeds}
            align="right"
            placement="bottom"
            className="min-w-0 tabular-nums cursor-default"
          >
            {(breakdown) => (
              <div className="min-w-0">
                <div
                  className="text-[10.5px] leading-[15px] truncate"
                  style={{ color: 'var(--text-muted)' }}
                  title={
                    breakdown.isMultiModel
                      ? `实时生成速率 (${breakdown.items.length} 模型均值)`
                      : '实时生成速率'
                  }
                >
                  {breakdown.isMultiModel ? `实时速率 · ${breakdown.items.length} 模型` : '实时生成速率'}
                </div>
                <div
                  className="text-[15px] leading-[22px] font-semibold whitespace-nowrap truncate"
                  style={{ color: breakdown.primaryTps !== null ? 'var(--accent-sky)' : 'var(--text-muted)' }}
                >
                  {breakdown.primaryTps !== null ? formatTps(breakdown.primaryTps) : '空闲'}
                </div>
              </div>
            )}
          </LiveSpeedBadge>
        );
      case 'requests':
        return (
          <StatCell key={id} label="今日请求">
            <div className="text-[15px] leading-[22px] font-semibold tabular-nums whitespace-nowrap truncate">
              <TodayRequests value={summary?.today_requests} />
            </div>
          </StatCell>
        );
      case 'cache':
        return (
          <StatCell key={id} label="缓存命中">
            <div
              className="text-[15px] leading-[22px] font-semibold tabular-nums whitespace-nowrap truncate"
              style={{ color: 'var(--accent-emerald)' }}
            >
              {overview?.today_cache_hit_ratio !== undefined
                ? formatPercent(overview.today_cache_hit_ratio, true)
                : '—'}
            </div>
          </StatCell>
        );
      default:
        return null;
    }
  };

  const renderPanel = (id: FloatingModuleId, height: number): ReactNode => {
    const listRows = floatingListRows(id, height);
    switch (id) {
      case 'sessions': {
        const sessions = (summary?.active_sessions ?? []).slice(0, listRows);
        return (
          <Panel key={id} title="活跃会话">
            {sessions.length > 0 ? (
              sessions.map((sess) => (
                <button
                  key={`${sess.provider_id}-${sess.session_key}`}
                  type="button"
                  onClick={() => void ipc.openMainWorkspace('overview', sess.provider_id)}
                  className="row-interactive w-full text-left px-1 py-0.5 rounded-lg flex items-center justify-between gap-2 cursor-pointer shrink-0"
                >
                  <div className="min-w-0 flex-1">
                    <div className="text-[11px] leading-[15px] font-medium truncate" title={formatSessionDisplayName(sess)}>
                      {formatSessionDisplayName(sess)}
                    </div>
                    {!isShort && (
                      <div
                        className="text-[10px] leading-[14px] truncate"
                        style={{ color: 'var(--text-muted)' }}
                        title={`${providerDisplayName(sess.provider_id)} · ${sess.model_id}`}
                      >
                        {providerDisplayName(sess.provider_id)} · {sess.model_id}
                      </div>
                    )}
                  </div>
                  <span className="text-[10.5px] leading-[15px] tabular-nums shrink-0" style={{ color: 'var(--text-secondary)' }}>
                    {formatTokens(sess.total_tokens)}
                  </span>
                </button>
              ))
            ) : (
              <PanelHint>暂无活跃会话</PanelHint>
            )}
          </Panel>
        );
      }
      case 'quotas':
        return (
          <div
            key={id}
            className="flex flex-col min-h-0 overflow-hidden"
            style={{ borderTop: '1px solid var(--border-hairline)' }}
          >
            <QuotaList
              groups={quotas}
              emptyText={summary ? '等待官方配额同步' : isError ? '摘要加载失败' : '正在加载配额…'}
              floating
              width={viewport.width}
              onNaturalHeightChange={handleQuotaNaturalHeight}
            />
          </div>
        );
      case 'pulse': {
        const points = overview?.today_hourly_pulse ?? [];
        const values = points.map(
          (p) => p.input_tokens + p.output_tokens + p.cache_read_tokens + p.cache_write_tokens + p.reasoning_tokens
        );
        const max = Math.max(1, ...values);
        const nowHour = new Date().getHours();
        return (
          <Panel key={id} title="今日脉搏">
            {values.some((v) => v > 0) ? (
              <div
                data-testid="floating-pulse"
                className="flex-1 min-h-[18px] max-h-[120px] flex items-end gap-[2px]"
              >
                {values.map((v, idx) => {
                  const hour = new Date(points[idx].bucket_start_ms).getHours();
                  return (
                    <div
                      key={points[idx].bucket_start_ms}
                      title={`${String(hour).padStart(2, '0')}:00 · ${formatTokens(v)}`}
                      className="flex-1 rounded-[2px]"
                      style={{
                        height: `${Math.max(v > 0 ? 6 : 2, (v / max) * 100)}%`,
                        backgroundColor: hour === nowHour ? 'var(--accent-emerald)' : 'var(--accent-sky)',
                        opacity: v > 0 ? 0.85 : 0.25,
                      }}
                    />
                  );
                })}
              </div>
            ) : (
              <PanelHint>等待今日首个请求</PanelHint>
            )}
          </Panel>
        );
      }
      case 'providers': {
        const shares = (summary?.provider_shares ?? []).filter((s) => s.tokens > 0).slice(0, listRows);
        return (
          <Panel key={id} title="提供商占比">
            {shares.length > 0 ? (
              shares.map((s) => (
                <ShareRow
                  key={s.key}
                  label={providerDisplayName(s.key)}
                  value={formatTokens(s.tokens)}
                  percent={s.token_share_percent}
                  color={providerAccentColor(s.key)}
                />
              ))
            ) : (
              <PanelHint>等待今日用量</PanelHint>
            )}
          </Panel>
        );
      }
      case 'models': {
        const shares = (overview?.top_model_shares ?? []).filter((s) => s.tokens > 0).slice(0, listRows);
        return (
          <Panel key={id} title="主力模型">
            {shares.length > 0 ? (
              shares.map((s) => (
                <ShareRow
                  key={s.key}
                  label={s.label || s.key}
                  value={formatTokens(s.tokens)}
                  percent={s.token_share_percent}
                  color="var(--accent-sky)"
                  mono
                />
              ))
            ) : (
              <PanelHint>等待今日用量</PanelHint>
            )}
          </Panel>
        );
      }
      default:
        return null;
    }
  };

  return (
    <div
      ref={rootRef}
      data-theme={resolvedTheme}
      className={`relative h-screen w-screen flex flex-col ${isShort || isNarrow ? 'p-2.5' : 'p-3'} select-none overflow-hidden rounded-2xl`}
      style={{
        backgroundImage: surfaceGradient,
        color: 'var(--text-primary)',
        border: `1px solid ${borderColor}`,
        boxShadow: specularRim,
      }}
    >
      {/* Top Drag Header */}
      <div className="flex items-center justify-between pb-1.5 shrink-0" style={{ borderBottom: '1px solid var(--border-hairline)' }}>
        <div
          data-tauri-drag-region
          onMouseDown={handleDragStart}
          className="flex items-center gap-1.5 flex-1 min-w-0 cursor-move"
          title="拖动悬浮窗"
        >
          <span
            className="inline-block w-2 h-2 rounded-full shrink-0 collector-dot-live"
            style={{ backgroundColor: 'var(--accent-emerald)' }}
          />
          <span className="text-[11.5px] font-semibold tracking-tight truncate">TokenVane</span>
        </div>
        <div className="flex items-center gap-0.5 shrink-0">
          <IconButton
            label="自定义悬浮窗"
            title="自定义悬浮窗模块"
            active={customizing}
            onClick={() => setCustomizing((prev) => !prev)}
          >
            <SlidersHorizontal className="w-3 h-3" />
          </IconButton>
          <IconButton label="切换精简胶囊模式" onClick={handleToggleCompact}>
            <Minimize2 className="w-3 h-3" />
          </IconButton>
          <IconButton label="打开工作台" title="打开主工作台" onClick={() => void ipc.openMainWorkspace('overview')}>
            <ExternalLink className="w-3 h-3" />
          </IconButton>
          <IconButton label="关闭悬浮窗" onClick={handleClose}>
            <X className="w-3 h-3" />
          </IconButton>
        </div>
      </div>

      {customizing ? (
        <div className="flex-1 py-2 space-y-2.5 overflow-y-auto text-[11px]" data-testid="floating-customize">
          <div className="space-y-1">
            <div style={{ color: 'var(--text-muted)' }}>模块</div>
            <ul className="space-y-0.5">
              {[
                ...floatingConfig.modules.map((id) => floatingModuleMeta(id)),
                ...FLOATING_MODULES.filter((m) => !floatingConfig.modules.includes(m.id)),
              ].map((meta) => {
                const enabled = floatingConfig.modules.includes(meta.id);
                const idx = floatingConfig.modules.indexOf(meta.id);
                return (
                  <li key={meta.id} className="flex items-center justify-between gap-2">
                    <label className="flex items-center gap-1.5 cursor-pointer min-w-0">
                      <input
                        type="checkbox"
                        checked={enabled}
                        onChange={() => handleToggleModule(meta.id)}
                        className="accent-[var(--accent-primary)]"
                      />
                      <span className="truncate" style={{ color: enabled ? 'var(--text-primary)' : 'var(--text-muted)' }}>
                        {meta.label}
                      </span>
                    </label>
                    {enabled && (
                      <span className="flex items-center gap-0.5 shrink-0">
                        <IconButton
                          label={`上移 ${meta.label}`}
                          disabled={idx <= 0}
                          onClick={() => handleMoveModule(meta.id, -1)}
                        >
                          <ChevronUp className="w-3 h-3" />
                        </IconButton>
                        <IconButton
                          label={`下移 ${meta.label}`}
                          disabled={idx >= floatingConfig.modules.length - 1}
                          onClick={() => handleMoveModule(meta.id, 1)}
                        >
                          <ChevronDown className="w-3 h-3" />
                        </IconButton>
                      </span>
                    )}
                  </li>
                );
              })}
            </ul>
          </div>

          <label className="block space-y-1">
            <div className="flex items-center justify-between">
              <span style={{ color: 'var(--text-muted)' }}>背景不透明度</span>
              <span className="tabular-nums">{Math.round(floatingConfig.opacity * 100)}%</span>
            </div>
            <input
              type="range"
              aria-label="悬浮窗不透明度"
              min={0.55}
              max={1}
              step={0.01}
              value={floatingConfig.opacity}
              onChange={(e) => {
                const val = Number.parseFloat(e.target.value);
                if (Number.isFinite(val)) {
                  updateFloatingConfig({ opacity: val });
                }
              }}
              className="w-full cursor-pointer accent-[var(--accent-primary)]"
            />
          </label>
        </div>
      ) : (
        <div className="flex-1 flex flex-col min-h-0">
          {statIds.length > 0 && (
            <div
              data-testid="floating-stats"
              className="grid gap-x-3 gap-y-1.5 py-1.5 shrink-0"
              style={{ gridTemplateColumns: `repeat(${statsPerRow}, minmax(0, 1fr))` }}
            >
              {statIds.map(renderStat)}
            </div>
          )}
          {panelRows.map(({ panels, height }) => {
            const isQuotaRow = panels.includes('quotas');
            const onlyQuotas = isQuotaRow && panelRows.length === 1;
            const flexValue = onlyQuotas
              ? '1 1 0px'
              : isQuotaRow
                ? `0 1 ${Math.ceil(height)}px`
                : `${Math.max(1, Math.round(height))} 1 0px`;
            return (
              <div
                key={panels[0]}
                data-testid="floating-panels"
                className="grid gap-x-3 min-h-0"
                style={{
                  flex: flexValue,
                  gridTemplateColumns: `repeat(${panels.length}, minmax(0, 1fr))`,
                  gridTemplateRows: 'minmax(0, 1fr)',
                }}
              >
                {panels.map((id) => renderPanel(id, height))}
              </div>
            );
          })}
        </div>
      )}

      {/* Corner Resize Grip */}
      <div
        onMouseDown={handleResizeDragStart}
        aria-label="调整悬浮窗大小"
        title="拖拽调整悬浮窗大小"
        className="absolute right-0.5 bottom-0.5 w-3 h-3 cursor-se-resize opacity-45 hover:opacity-90"
        style={{
          borderRight: '2px solid var(--text-muted)',
          borderBottom: '2px solid var(--text-muted)',
        }}
      />
    </div>
  );
}

function IconButton({
  label,
  title,
  active = false,
  disabled = false,
  onClick,
  children,
}: {
  label: string;
  title?: string;
  active?: boolean;
  disabled?: boolean;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={title ?? label}
      data-active={active ? 'true' : undefined}
      disabled={disabled}
      onClick={onClick}
      className="btn-interactive p-1 rounded-lg cursor-pointer disabled:opacity-30 disabled:cursor-default"
      style={{ color: active ? 'var(--accent-primary)' : 'var(--text-secondary)' }}
    >
      {children}
    </button>
  );
}

function StatCell({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <div className="text-[10.5px] leading-[15px] truncate" style={{ color: 'var(--text-muted)' }}>
        {label}
      </div>
      {children}
    </div>
  );
}

function Panel({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section
      className="flex flex-col min-h-0 overflow-hidden pt-1.5 pb-1 gap-1"
      style={{ borderTop: '1px solid var(--border-hairline)' }}
    >
      <div
        className="text-[10px] leading-[14px] font-medium uppercase tracking-wider shrink-0"
        style={{ color: 'var(--text-muted)' }}
      >
        {title}
      </div>
      {children}
    </section>
  );
}

function PanelHint({ children }: { children: ReactNode }) {
  return (
    <div className="text-[10.5px]" style={{ color: 'var(--text-muted)' }}>
      {children}
    </div>
  );
}

function ShareRow({
  label,
  value,
  percent,
  color,
  mono = false,
}: {
  label: string;
  value: string;
  percent: number;
  color: string;
  mono?: boolean;
}) {
  return (
    <div className="space-y-0.5 shrink-0">
      <div className="flex items-center justify-between gap-2 text-[10.5px] leading-[15px] tabular-nums">
        <span
          className={`truncate ${mono ? 'font-mono' : ''}`}
          style={{ color: 'var(--text-secondary)' }}
          title={label}
        >
          {label}
        </span>
        <span className="shrink-0" style={{ color: 'var(--text-primary)' }}>
          {percent.toFixed(0)}% · {value}
        </span>
      </div>
      <InlineProgressBar percent={percent} accentColor={color} heightPx={3} />
    </div>
  );
}
