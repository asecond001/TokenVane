import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { TitleBar } from '../components/TitleBar';
import { WorkspaceBackdrop } from '../components/WorkspaceBackdrop';
import { getChartTheme } from '../lib/chartTheme';
import { TOKEN_TYPE_COLORS, providerAccentColor } from '../lib/format';
import { ipc } from '../lib/ipc';
import { DEFAULT_THEME_ACCENT_HEX, THEME_ACCENT_STORAGE_KEY } from '../lib/themeAccent';
import indexCssRaw from '../styles/index.css?raw';
import { ModelsPricingPage } from '../pages/ModelsPricingPage';
import {
  HEATMAP_BOTTOM,
  HEATMAP_DAYS_IN_WEEK,
  HEATMAP_DEFAULT_CELL_SIZE,
  HEATMAP_LEFT,
  HEATMAP_MAX_CELL_SIZE,
  HEATMAP_MIN_CELL_SIZE,
  HEATMAP_RIGHT,
  HEATMAP_TOP,
  MonthlyPage,
  computeHeatmapIntensityLevels,
  computeHeatmapLayout,
  countCalendarWeeks,
} from '../pages/MonthlyPage';
import { OverviewPage } from '../pages/OverviewPage';
import { PreferencesPage } from '../pages/PreferencesPage';
import { TrayPopupPage } from '../pages/TrayPopupPage';
import { TrendsPage } from '../pages/TrendsPage';
import {
  THEME_MODE_STORAGE_KEY,
  hydrateThemeFromBackend,
  loadStoredThemeMode,
  useWorkspaceStore,
} from '../stores/workspaceStore';
import type { CatalogSyncResult, ModelStatsReport } from '../types/ipc';
import {
  originalMatchMedia,
  installMatchMediaStub,
  renderWithQuery,
  makePreferences,
  makeBootstrap,
  makeTraySummary,
  makeOverviewReport,
  makeTrendsReport,
  makeMonthlyReport,
  resetWorkspaceState,
  type EChartMockOption,
} from './testUtils';

describe('Workspace store & UI shell navigation', () => {
  beforeEach(() => {
    resetWorkspaceState();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    Object.defineProperty(window, 'matchMedia', {
      writable: true,
      value: originalMatchMedia,
    });
  });

  it('computes AnalyticsFilter correctly across time presets and providers', () => {
    useWorkspaceStore.getState().setProviderFilter('codex');
    useWorkspaceStore.getState().setTimePreset('30d');
    const filter = useWorkspaceStore.getState().getFilter();
    expect(filter.provider_id).toBe('codex');
    expect(filter.all_time).toBe(false);
    expect(filter.end_ms - filter.start_ms).toBeGreaterThanOrEqual(29 * 86_400_000);

    useWorkspaceStore.getState().setTimePreset('all');
    const allFilter = useWorkspaceStore.getState().getFilter();
    expect(allFilter.all_time).toBe(true);
    expect(allFilter.start_ms).toBe(0);
  });

  it('renders Linear-style flat workspace and navigates to DataSources and Preferences', async () => {
    const { container } = renderWithQuery(<App />);

    expect(screen.getByText('TokenVane')).toBeInTheDocument();
    expect(screen.queryByText('TT')).not.toBeInTheDocument();
    const titleIcon = container.querySelector('header img');
    expect(titleIcon).not.toBeNull();
    expect(titleIcon?.getAttribute('src')).toBeTruthy();
    expect(await screen.findByText(/今日 API 等效费用/)).toBeInTheDocument();
    expect(screen.getByText('今日 24h 分时活跃度')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '数据源与合规' }));
    expect(await screen.findByRole('heading', { name: '数据源与合规' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '偏好设置' }));
    expect(await screen.findByRole('heading', { name: '偏好设置' })).toBeInTheDocument();
    expect(await screen.findByText('后台 CLI 配额轮询')).toBeInTheDocument();
    expect(screen.queryByText(/默认开启静默轮询/)).not.toBeInTheDocument();
  });

  it('renders TrayPopupPage compact summary without errors', async () => {
    renderWithQuery(<TrayPopupPage />);
    expect(await screen.findByText('TokenVane 实时摘要')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '打开工作台' })).toBeInTheDocument();
  });
});

describe('Theme switching & TrayPopup hydration', () => {
  beforeEach(() => {
    resetWorkspaceState();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    Object.defineProperty(window, 'matchMedia', {
      writable: true,
      value: originalMatchMedia,
    });
  });

  it('immediately updates dataset.theme when cycling theme from TitleBar and clicking Preferences theme buttons', async () => {
    installMatchMediaStub(true);

    const persistThemeSpy = vi.fn();
    render(
      <TitleBar
        collectorWatching={true}
        isScanning={false}
        onScanNow={() => {}}
        onPersistTheme={(next) => {
          useWorkspaceStore.getState().setTheme(next);
          persistThemeSpy(next);
        }}
      />
    );

    const cycleBtn = screen.getByRole('button', { name: '切换主题' });
    // dark -> light
    fireEvent.click(cycleBtn);
    expect(document.documentElement.dataset.theme).toBe('light');
    expect(useWorkspaceStore.getState().resolvedTheme).toBe('light');
    expect(persistThemeSpy).toHaveBeenLastCalledWith('light');

    // light -> system (matchMedia lightMatches=true resolves to 'light')
    fireEvent.click(cycleBtn);
    expect(useWorkspaceStore.getState().theme).toBe('system');
    expect(document.documentElement.dataset.theme).toBe('light');
    expect(persistThemeSpy).toHaveBeenLastCalledWith('system');

    // Now test PreferencesPage direct buttons with OS dark preference
    cleanup();
    resetWorkspaceState();
    installMatchMediaStub(false);

    const basePrefs = makePreferences({ theme: 'dark' });
    vi.spyOn(ipc, 'getBootstrapState').mockResolvedValue(makeBootstrap(basePrefs));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(basePrefs);
    const updatePrefsSpy = vi
      .spyOn(ipc, 'updatePreferences')
      .mockImplementation(async (next) => next);

    renderWithQuery(<PreferencesPage />);

    const lightBtn = await screen.findByRole('button', { name: '浅色 (Light)' });
    fireEvent.click(lightBtn);

    await waitFor(() => {
      expect(updatePrefsSpy).toHaveBeenCalledWith(expect.objectContaining({ theme: 'light' }));
    });
    expect(document.documentElement.dataset.theme).toBe('light');
    expect(useWorkspaceStore.getState().theme).toBe('light');
    expect(useWorkspaceStore.getState().resolvedTheme).toBe('light');

    // Switch to '跟随系统' when prefers-color-scheme: light is false -> resolves back to 'dark'
    fireEvent.click(screen.getByRole('button', { name: '跟随系统' }));
    await waitFor(() => {
      expect(updatePrefsSpy).toHaveBeenLastCalledWith(
        expect.objectContaining({ theme: 'system' })
      );
    });
    expect(useWorkspaceStore.getState().theme).toBe('system');
    expect(useWorkspaceStore.getState().resolvedTheme).toBe('dark');
    expect(document.documentElement.dataset.theme).toBe('dark');
  });

  it('hydrates TrayPopupPage theme and currency from getPreferences on mount', async () => {
    installMatchMediaStub(false);
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(
      makePreferences({ theme: 'light', currency: 'CNY', usd_to_cny_rate: '7.10' })
    );
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(
      makeTraySummary({ today_cost_micro_usd: 1_000_000, currency: 'CNY', usd_to_cny_rate: '7.10' })
    );

    renderWithQuery(<TrayPopupPage />);

    expect(await screen.findByText('TokenVane 实时摘要')).toBeInTheDocument();
    await waitFor(() => {
      expect(document.documentElement.dataset.theme).toBe('light');
      expect(useWorkspaceStore.getState().currency).toBe('CNY');
    });
    expect(await screen.findByText('¥7.10')).toBeInTheDocument();
  });

  it('persists light/dark overrides, clears storage on system, and reveals main window after bootstrap hydration', async () => {
    installMatchMediaStub(true);
    let meta = document.querySelector('meta[name="color-scheme"]');
    let createdMeta = false;
    if (!meta) {
      meta = document.createElement('meta');
      meta.setAttribute('name', 'color-scheme');
      meta.setAttribute('content', 'light dark');
      document.head.appendChild(meta);
      createdMeta = true;
    }

    try {
      hydrateThemeFromBackend('light');
      expect(window.localStorage.getItem(THEME_MODE_STORAGE_KEY)).toBe('light');
      expect(loadStoredThemeMode()).toBe('light');
      expect(document.documentElement.dataset.theme).toBe('light');
      expect(meta.getAttribute('content')).toBe('light');

      hydrateThemeFromBackend('system');
      expect(window.localStorage.getItem(THEME_MODE_STORAGE_KEY)).toBeNull();
      expect(loadStoredThemeMode()).toBeNull();
      expect(document.documentElement.dataset.theme).toBe('light');
      expect(meta.getAttribute('content')).toBe('light dark');

      const lightPrefs = makePreferences({ theme: 'light' });
      vi.spyOn(ipc, 'getBootstrapState').mockResolvedValue(makeBootstrap(lightPrefs));
      vi.spyOn(ipc, 'getPreferences').mockResolvedValue(lightPrefs);
      vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
      vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());
      const revealSpy = vi.spyOn(ipc, 'revealMainWindow').mockResolvedValue(undefined);

      renderWithQuery(<App />);

      await waitFor(() => {
        expect(document.documentElement.dataset.theme).toBe('light');
        expect(revealSpy).toHaveBeenCalledTimes(1);
      });
      expect(meta.getAttribute('content')).toBe('light');
    } finally {
      if (createdMeta) {
        meta.remove();
      }
    }
  });
});

describe('Custom Background controls & <WorkspaceBackdrop />', () => {
  beforeEach(() => {
    resetWorkspaceState();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('renders WorkspaceBackdrop across none, gradient, and image Data URL modes', async () => {
    const dataUrlSpy = vi
      .spyOn(ipc, 'getBackgroundImageDataUrl')
      .mockResolvedValue('data:image/png;base64,iVBORw0KGgo=');

    const { container, rerender } = renderWithQuery(
      <WorkspaceBackdrop preferences={makePreferences({ bg_mode: 'none' })} />
    );
    expect(container.firstChild).toBeNull();
    expect(dataUrlSpy).not.toHaveBeenCalled();

    rerender(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkspaceBackdrop
          preferences={makePreferences({
            bg_mode: 'gradient',
            bg_preset_id: 'nordic_frost',
            bg_opacity: 0.35,
            bg_blur_px: 20,
          })}
        />
      </QueryClientProvider>
    );
    const gradientLayer = screen.getByTestId('workspace-backdrop-gradient');
    const innerGlow = gradientLayer.firstElementChild as HTMLElement;
    expect(innerGlow.style.opacity).toBe('0.35');
    expect(innerGlow.style.filter).toBe('blur(20px)');
    expect(dataUrlSpy).not.toHaveBeenCalled();

    rerender(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkspaceBackdrop
          preferences={makePreferences({
            bg_mode: 'image',
            bg_image_path: 'wallpaper_1770000000.png',
            bg_opacity: 0.25,
            bg_blur_px: 12,
          })}
        />
      </QueryClientProvider>
    );

    const imageBackdrop = await screen.findByTestId('workspace-backdrop-image');
    const img = imageBackdrop.querySelector('img') as HTMLImageElement;
    expect(img).not.toBeNull();
    expect(img.getAttribute('src')).toBe('data:image/png;base64,iVBORw0KGgo=');
    expect(img.style.filter).toBe('blur(12px)');
    const veil = imageBackdrop.lastElementChild as HTMLElement;
    expect(veil.style.opacity).toBe('0.75');
    expect(dataUrlSpy).toHaveBeenCalledTimes(1);
  });

  it('updates theme accent presets, custom spectrum picker, CSS tokens, and heatmap ramp in PreferencesPage', async () => {
    const initialPrefs = makePreferences();
    vi.spyOn(ipc, 'getBootstrapState').mockResolvedValue(makeBootstrap(initialPrefs));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(initialPrefs);

    renderWithQuery(<PreferencesPage />);

    expect(await screen.findByText('主题色')).toBeInTheDocument();
    expect(document.documentElement.style.getPropertyValue('--accent-primary')).toBe(
      DEFAULT_THEME_ACCENT_HEX
    );

    // Select 翡翠绿 (#1DA678)
    const greenSwatch = screen.getByRole('button', { name: '翡翠绿' });
    fireEvent.click(greenSwatch);

    expect(useWorkspaceStore.getState().themeAccentHex).toBe('#1DA678');
    expect(window.localStorage.getItem(THEME_ACCENT_STORAGE_KEY)).toBe('#1DA678');
    expect(document.documentElement.style.getPropertyValue('--accent-primary')).toBe('#1DA678');
    expect(greenSwatch.getAttribute('aria-pressed')).toBe('true');

    // Verify heatmap ramp adapts dynamically to the selected theme accent
    const darkGreenChart = getChartTheme('dark', '#1DA678');
    const lightGreenChart = getChartTheme('light', '#1DA678');
    const darkBlueChart = getChartTheme('dark', DEFAULT_THEME_ACCENT_HEX);
    expect(darkGreenChart.accentColor).toBe('#1DA678');
    expect(darkGreenChart.heatmapRamp).not.toEqual(darkBlueChart.heatmapRamp);
    expect(lightGreenChart.heatmapRamp[2]).not.toBe(lightGreenChart.heatmapRamp[3]);

    // Select a custom color from the spectrum picker
    const colorInput = screen.getByLabelText('自定义主题色') as HTMLInputElement;
    fireEvent.change(colorInput, { target: { value: '#ff6b35' } });
    expect(useWorkspaceStore.getState().themeAccentHex).toBe('#FF6B35');
    expect(document.documentElement.style.getPropertyValue('--accent-primary')).toBe('#FF6B35');

    // Reset to default accent
    fireEvent.click(screen.getByRole('button', { name: '恢复默认' }));
    expect(useWorkspaceStore.getState().themeAccentHex).toBe(DEFAULT_THEME_ACCENT_HEX);
    expect(document.documentElement.style.getPropertyValue('--accent-primary')).toBe(
      DEFAULT_THEME_ACCENT_HEX
    );
    expect(screen.queryByRole('button', { name: '恢复默认' })).not.toBeInTheDocument();
  });
});

describe('v0.1.2 Interaction consolidation, chart fixes & catalog auto sync', () => {
  beforeEach(() => {
    resetWorkspaceState();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    Object.defineProperty(window, 'matchMedia', {
      writable: true,
      value: originalMatchMedia,
    });
  });

  it('removes time presets from TitleBar and mounts <TimeRangeControl /> only in the 4 time-filtered views', async () => {
    render(
      <TitleBar
        collectorWatching={true}
        isScanning={false}
        onScanNow={() => {}}
      />
    );
    expect(screen.queryByTestId('time-range-control')).not.toBeInTheDocument();
    for (const label of ['今天', '7 天', '30 天', '本月', '全部', '自定义']) {
      expect(screen.queryByRole('button', { name: label })).not.toBeInTheDocument();
    }
    cleanup();

    const prefs = makePreferences();
    vi.spyOn(ipc, 'getBootstrapState').mockResolvedValue(makeBootstrap(prefs));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(prefs);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());
    vi.spyOn(ipc, 'getTrends').mockResolvedValue(makeTrendsReport());
    vi.spyOn(ipc, 'getMonthly').mockResolvedValue(makeMonthlyReport());
    vi.spyOn(ipc, 'getModelsPricing').mockResolvedValue({
      rows: [],
      total_cost_micro_usd: 0,
      total_cache_saved_micro_usd: 0,
      subscription_allocations: [],
      catalog: [],
    });
    vi.spyOn(ipc, 'getSubscriptions').mockResolvedValue([]);
    vi.spyOn(ipc, 'getObservedRateLimits').mockResolvedValue([]);
    vi.spyOn(ipc, 'getSubscriptionTemplates').mockResolvedValue([]);
    vi.spyOn(ipc, 'getSpeedLatency').mockResolvedValue({ providers: [], models: [] });

    renderWithQuery(<App />);

    // Overview (default active page): Today-only live pulse, no TimeRangeControl
    expect(await screen.findByText('今日实时概览')).toBeInTheDocument();
    expect(screen.queryByTestId('time-range-control')).not.toBeInTheDocument();

    // Trends: visible
    fireEvent.click(screen.getByRole('button', { name: '趋势分析' }));
    expect(await screen.findByTestId('time-range-control')).toBeInTheDocument();
    fireEvent.click(within(screen.getByTestId('time-range-control')).getByRole('button', { name: '30 天' }));
    expect(useWorkspaceStore.getState().timePreset).toBe('30d');

    // 模型对比 (merged models & speed): visible; the 速度 view keeps it on empty state
    fireEvent.click(screen.getByRole('button', { name: '模型对比' }));
    expect(await screen.findByRole('heading', { name: '模型对比' })).toBeInTheDocument();
    expect(screen.getByTestId('time-range-control')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('tab', { name: '速度' }));
    expect(
      await screen.findByText(/当前时间窗等待有效耗时样本/)
    ).toBeInTheDocument();
    expect(screen.getByTestId('time-range-control')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '速度监测' })).not.toBeInTheDocument();

    // 统计: every figure follows the shared range control
    fireEvent.click(screen.getByRole('button', { name: '统计' }));
    expect(await screen.findByRole('heading', { name: '统计' })).toBeInTheDocument();
    expect(screen.getByTestId('time-range-control')).toBeInTheDocument();

    // Usage, DataSources, Preferences: absent

    fireEvent.click(screen.getByRole('button', { name: '用量' }));
    expect(
      await screen.findByText('添加账户以同步配额与余额')
    ).toBeInTheDocument();
    expect(screen.queryByTestId('time-range-control')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '数据源与合规' }));
    expect(await screen.findByRole('heading', { name: '数据源与合规' })).toBeInTheDocument();
    expect(screen.queryByTestId('time-range-control')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '偏好设置' }));
    expect(await screen.findByRole('heading', { name: '偏好设置' })).toBeInTheDocument();
    expect(screen.queryByTestId('time-range-control')).not.toBeInTheDocument();
  });

  it('renders MonthlyPage 365-day heatmap with piecewise dimension=1, skew-aware P30/P65/P90 levels, and high-contrast L3/L4 ramps', async () => {
    const levels = computeHeatmapIntensityLevels([
      { date: '2026-11-10', total_tokens: 0, cost_micro_usd: 0, requests: 0, top_model: null },
      { date: '2026-11-11', total_tokens: 0, cost_micro_usd: 0, requests: 3, top_model: null },
      { date: '2026-11-12', total_tokens: 1_000, cost_micro_usd: 100, requests: 1, top_model: 'm' },
      { date: '2026-11-13', total_tokens: 5_000, cost_micro_usd: 500, requests: 2, top_model: 'm' },
      { date: '2026-11-14', total_tokens: 20_000, cost_micro_usd: 2_000, requests: 4, top_model: 'm' },
      { date: '2026-11-15', total_tokens: 100_000, cost_micro_usd: 9_000, requests: 10, top_model: 'm' },
    ]);
    expect(levels.get('2026-11-10')).toBe(0);
    expect(levels.get('2026-11-11')).toBe(1); // observable_only positive color
    expect(levels.get('2026-11-12')).toBe(1);
    expect(levels.get('2026-11-15')).toBe(4);

    // 10-day right-skewed series: only top-10% (> P90) enters level 4; upper-tier days enter level 3
    const skewed10 = computeHeatmapIntensityLevels(
      [100, 200, 300, 500, 800, 1_200, 2_000, 3_500, 10_000, 25_000].map((tok, i) => ({
        date: `2026-11-${String(i + 1).padStart(2, '0')}`,
        total_tokens: tok,
        cost_micro_usd: tok * 10,
        requests: i + 1,
        top_model: 'm',
      }))
    );
    expect(skewed10.get('2026-11-08')).toBe(3);
    expect(skewed10.get('2026-11-09')).toBe(3);
    expect(skewed10.get('2026-11-10')).toBe(4);

    // 2 distinct positive days must split into [1, 4], whereas equal positive days stay uniform [3, 3]
    const twoDistinct = computeHeatmapIntensityLevels([
      { date: '2026-11-01', total_tokens: 1_000, cost_micro_usd: 100, requests: 1, top_model: 'm' },
      { date: '2026-11-02', total_tokens: 100_000, cost_micro_usd: 1_000, requests: 2, top_model: 'm' },
    ]);
    expect(twoDistinct.get('2026-11-01')).toBe(1);
    expect(twoDistinct.get('2026-11-02')).toBe(4);

    const twoUniform = computeHeatmapIntensityLevels([
      { date: '2026-11-01', total_tokens: 5_000, cost_micro_usd: 100, requests: 1, top_model: 'm' },
      { date: '2026-11-02', total_tokens: 5_000, cost_micro_usd: 100, requests: 1, top_model: 'm' },
    ]);
    expect(twoUniform.get('2026-11-01')).toBe(3);
    expect(twoUniform.get('2026-11-02')).toBe(3);

    // Both dark and light themes use distinct level 3 vs level 4 hues
    const darkTheme = getChartTheme('dark');
    const lightTheme = getChartTheme('light');
    expect(darkTheme.heatmapRamp[2]).not.toBe(darkTheme.heatmapRamp[3]);
    expect(lightTheme.heatmapRamp[2]).not.toBe(lightTheme.heatmapRamp[3]);

    vi.spyOn(ipc, 'getMonthly').mockResolvedValue(
      makeMonthlyReport({
        heatmap_365d: [
          {
            date: '2026-11-11',
            total_tokens: 0,
            cost_micro_usd: 0,
            requests: 2,
            top_model: null,
          },
          {
            date: '2026-11-15',
            total_tokens: 492_000,
            cost_micro_usd: 8_200_000,
            requests: 32,
            top_model: 'claude-opus-4-6',
          },
        ],
      })
    );

    renderWithQuery(<MonthlyPage />);
    expect(await screen.findByTestId('heatmap-legend')).toBeInTheDocument();

    await waitFor(() => {
      const chart = screen.getByTestId('echart-stub');
      const parsed = JSON.parse(chart.getAttribute('data-option-json') || '{}') as EChartMockOption;
      expect(parsed.visualMap?.type).toBe('piecewise');
      expect(parsed.visualMap?.dimension).toBe(1);
      expect(parsed.visualMap?.pieces?.map((p) => p.value)).toEqual([0, 1, 2, 3, 4]);
      expect(parsed.visualMap?.pieces?.map((p) => p.color)).toEqual([
        darkTheme.heatmapEmptyColor,
        ...darkTheme.heatmapRamp,
      ]);
      const seriesData = parsed.series?.[0]?.data as
        | Array<[string, number, number, number, string, number]>
        | undefined;
      expect(seriesData).toHaveLength(2);
      expect(seriesData?.[0][1]).toBe(1);
      expect(seriesData?.[1][1]).toBeGreaterThanOrEqual(1);
      // Square cells even before ResizeObserver measures container width
      expect(parsed.tooltip?.appendTo).toBe('body');
      expect(parsed.calendar?.cellSize).toEqual([
        HEATMAP_DEFAULT_CELL_SIZE,
        HEATMAP_DEFAULT_CELL_SIZE,
      ]);
      expect(parsed.calendar?.width).toBeUndefined();
      expect(parsed.calendar?.height).toBeUndefined();
      expect(parsed.calendar?.right).toBeUndefined();
      expect(parsed.calendar?.bottom).toBeUndefined();
    });
  });

  it('keeps MonthlyPage 365-day heatmap cells strictly square across narrow, default, and ultrawide containers', async () => {
    // DST-safe calendar week calculation matching ECharts firstDay=1
    expect(countCalendarWeeks('2025-12-21', '2026-12-20', 1)).toBe(53);
    expect(countCalendarWeeks('2025-12-22', '2026-12-21', 1)).toBe(53);
    expect(countCalendarWeeks('2024-01-01', '2024-12-31', 1)).toBe(53);
    expect(countCalendarWeeks('2023-01-01', '2024-01-01', 1)).toBe(54);
    expect(countCalendarWeeks('2026-12-20', '2025-12-21', 1)).toBe(53);
    expect(countCalendarWeeks('2026-02-31', '2026-12-20', 1)).toBe(53);

    // Unmeasured / invalid width keeps square default cells
    expect(computeHeatmapLayout(0, 53)).toEqual({
      cellSize: HEATMAP_DEFAULT_CELL_SIZE,
      calendarLeft: HEATMAP_LEFT,
      height: HEATMAP_TOP + HEATMAP_BOTTOM + HEATMAP_DEFAULT_CELL_SIZE * HEATMAP_DAYS_IN_WEEK,
      minWidth: HEATMAP_LEFT + HEATMAP_RIGHT + 53 * HEATMAP_MIN_CELL_SIZE,
    });
    expect(computeHeatmapLayout(Number.NaN, 53).cellSize).toBe(HEATMAP_DEFAULT_CELL_SIZE);

    // Narrow width clamps at minimum square size and anchors left without clipping
    const narrow = computeHeatmapLayout(320, 53);
    expect(narrow.cellSize).toBe(HEATMAP_MIN_CELL_SIZE);
    expect(narrow.calendarLeft).toBe(HEATMAP_LEFT);
    expect(narrow.height).toBe(
      HEATMAP_TOP + HEATMAP_BOTTOM + HEATMAP_MIN_CELL_SIZE * HEATMAP_DAYS_IN_WEEK
    );

    // Default desktop width (1320px window -> ~1016px card inner width)
    const medium = computeHeatmapLayout(1016, 53);
    expect(medium.cellSize).toBe(18);
    expect(medium.calendarLeft).toBe(HEATMAP_LEFT + Math.floor((1016 - 40 - 53 * 18) / 2));
    expect(medium.height).toBe(HEATMAP_TOP + HEATMAP_BOTTOM + 18 * HEATMAP_DAYS_IN_WEEK);

    // Ultrawide clamps at maximum square size and centers horizontally
    const ultrawide = computeHeatmapLayout(2256, 53);
    expect(ultrawide.cellSize).toBe(HEATMAP_MAX_CELL_SIZE);
    expect(ultrawide.calendarLeft).toBe(
      HEATMAP_LEFT + Math.floor((2256 - 40 - 53 * HEATMAP_MAX_CELL_SIZE) / 2)
    );
    expect(ultrawide.height).toBe(
      HEATMAP_TOP + HEATMAP_BOTTOM + HEATMAP_MAX_CELL_SIZE * HEATMAP_DAYS_IN_WEEK
    );

    // Verify ResizeObserver updates calendar cellSize, left offset, and EChartBox height together
    const origRO = globalThis.ResizeObserver;
    const observers: Array<{
      cb: ResizeObserverCallback;
      targets: Element[];
    }> = [];
    globalThis.ResizeObserver = class {
      private record: { cb: ResizeObserverCallback; targets: Element[] };
      constructor(cb: ResizeObserverCallback) {
        this.record = { cb, targets: [] };
        observers.push(this.record);
      }
      observe(target: Element) {
        this.record.targets.push(target);
      }
      unobserve() {}
      disconnect() {}
    } as unknown as typeof ResizeObserver;

    try {
      vi.spyOn(ipc, 'getMonthly').mockResolvedValue(makeMonthlyReport());
      renderWithQuery(<MonthlyPage />);
      const container = await screen.findByTestId('heatmap-container');
      expect(container.className).toContain('overflow-x-auto');
      const innerWrapper = container.firstElementChild as HTMLElement;
      expect(innerWrapper.style.minWidth).toBe(`${narrow.minWidth}px`);
      const emitResize = (width: number) => {
        act(() => {
          for (const o of observers) {
            if (o.targets.includes(container)) {
              o.cb(
                [
                  {
                    target: container,
                    contentRect: { width, height: 155 } as DOMRectReadOnly,
                  } as unknown as ResizeObserverEntry,
                ],
                {} as ResizeObserver
              );
            }
          }
        });
      };

      const readCalendar = () => {
        const chart = screen.getByTestId('echart-stub');
        return {
          height: chart.style.height,
          calendar: (JSON.parse(chart.getAttribute('data-option-json') || '{}') as EChartMockOption)
            .calendar,
        };
      };

      emitResize(1016);
      expect(readCalendar()).toMatchObject({
        height: `${medium.height}px`,
        calendar: {
          left: medium.calendarLeft,
          cellSize: [18, 18],
        },
      });

      emitResize(1920);
      const wide = computeHeatmapLayout(1920, 53);
      expect(readCalendar()).toMatchObject({
        height: `${wide.height}px`,
        calendar: {
          left: wide.calendarLeft,
          cellSize: [HEATMAP_MAX_CELL_SIZE, HEATMAP_MAX_CELL_SIZE],
        },
      });

      // Zero-width resize (e.g. hidden tab) preserves last measured square layout
      emitResize(0);
      expect(readCalendar()).toMatchObject({
        height: `${wide.height}px`,
        calendar: {
          left: wide.calendarLeft,
          cellSize: [HEATMAP_MAX_CELL_SIZE, HEATMAP_MAX_CELL_SIZE],
        },
      });

      emitResize(320);
      expect(readCalendar()).toMatchObject({
        height: `${narrow.height}px`,
        calendar: {
          left: HEATMAP_LEFT,
          cellSize: [HEATMAP_MIN_CELL_SIZE, HEATMAP_MIN_CELL_SIZE],
        },
      });
    } finally {
      globalThis.ResizeObserver = origRO;
    }
  });

  it('filters zero-token series and decouples TokenType colors & bar/line modes in TrendsPage & OverviewPage pulse', async () => {
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());
    renderWithQuery(<OverviewPage />);
    const pulseChart = await screen.findByTestId('echart-stub');
    const pulseOption = JSON.parse(
      pulseChart.getAttribute('data-option-json') || '{}'
    ) as EChartMockOption;
    expect(pulseOption.series?.[0]?.itemStyle?.color).toBe('#4F6BF0');
    fireEvent.click(screen.getByRole('button', { name: '按提供商' }));
    const providerPulseOption = JSON.parse(
      screen.getByTestId('echart-stub').getAttribute('data-option-json') || '{}'
    ) as EChartMockOption;
    expect(providerPulseOption.series?.[0]?.itemStyle?.color).toBe(
      providerAccentColor('claude_code')
    );
    expect(TOKEN_TYPE_COLORS.input).toBe('#4F6BF0');
    cleanup();

    vi.spyOn(ipc, 'getTrends').mockResolvedValue(
      makeTrendsReport({
        series: [
          ...makeTrendsReport().series,
          {
            key: 'codex',
            label: 'Codex',
            total_tokens: 0,
            total_cost_micro_usd: 0,
            points: [
              { bucket_start_ms: 1_769_904_000_000, tokens: 0, cost_micro_usd: 0, requests: 0 },
              { bucket_start_ms: 1_769_990_400_000, tokens: 0, cost_micro_usd: 0, requests: 0 },
            ],
          },
        ],
      })
    );

    renderWithQuery(<TrendsPage />);
    const chart = await screen.findByTestId('echart-stub');
    // Line is the default; the dashed previous-period overlay follows the real series.
    await waitFor(() =>
      expect(screen.getByTestId('echart-stub')).toHaveAttribute(
        'data-series-names',
        'Claude Code,Antigravity,上一周期'
      )
    );
    expect(chart).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '对比上一周期' }));
    expect(screen.getByTestId('echart-stub')).toHaveAttribute(
      'data-series-names',
      'Claude Code,Antigravity'
    );

    fireEvent.click(screen.getByRole('button', { name: '柱状' }));
    const barOption = JSON.parse(
      screen.getByTestId('echart-stub').getAttribute('data-option-json') || '{}'
    ) as EChartMockOption;
    for (const s of barOption.series ?? []) {
      expect(s.type).toBe('bar');
      expect(s.stack).toBe('total');
    }

    fireEvent.click(screen.getByRole('button', { name: '折线' }));
    const lineOption = JSON.parse(
      screen.getByTestId('echart-stub').getAttribute('data-option-json') || '{}'
    ) as EChartMockOption;
    expect(lineOption.series?.[0]?.type).toBe('line');
    expect(lineOption.series?.[0]?.stack).toBeUndefined();
    expect(lineOption.series?.[0]?.lineStyle?.width).toBe(2);
  });

  it('supports manual catalog/rate sync and exchange_rate_auto toggling across ModelsPricingPage and PreferencesPage', async () => {
    const initialPrefs = makePreferences({
      usd_to_cny_rate: '7.25',
      auto_sync_pricing: true,
      exchange_rate_auto: true,
      last_pricing_sync_at_ms: Date.now() - 120_000,
    });
    const catalogReport: ModelStatsReport = {
      rows: [],
      total_cost_micro_usd: 0,
      total_cache_saved_micro_usd: 0,
      subscription_allocations: [],
      catalog: [
        {
          model_pattern: 'claude-sonnet-4-5',
          provider_id: 'claude_code',
          input_per_m_micro_usd: 3_000_000,
          output_per_m_micro_usd: 15_000_000,
          cache_read_per_m_micro_usd: 300_000,
          cache_write_per_m_micro_usd: 3_750_000,
          reasoning_per_m_micro_usd: 15_000_000,
          is_user_override: false,
          effective_from: '2026-11-16',
        },
      ],
    };
    const syncResult: CatalogSyncResult = {
      rate_updated: true,
      usd_to_cny_rate: '7.185',
      pricing_updated: true,
      synced_models_count: 42,
      recomputed_events_count: 15,
      subscriptions_updated: true,
      synced_plans_count: 40,
      synced_at_ms: Date.now(),
      rate_source: 'frankfurter',
      pricing_source: 'models.dev',
      subscription_source: 'pages',
      warning: null,
    };

    vi.spyOn(ipc, 'getBootstrapState').mockResolvedValue(makeBootstrap(initialPrefs));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(initialPrefs);
    vi.spyOn(ipc, 'getModelsPricing').mockResolvedValue(catalogReport);
    const updatePrefsSpy = vi
      .spyOn(ipc, 'updatePreferences')
      .mockImplementation(async (next) => next);
    const syncSpy = vi.spyOn(ipc, 'syncPricingAndRate').mockResolvedValue(syncResult);

    renderWithQuery(<ModelsPricingPage />);
    expect(
      await screen.findByText(/自动汇率 1 USD = 7\.25 CNY · 已同步公开模型单价 1 款/)
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '立即同步' }));
    await waitFor(() => {
      expect(syncSpy).toHaveBeenCalledWith(true);
    });
    expect(await screen.findByText(/汇率已同步 \(1 USD = 7\.185 CNY/)).toBeInTheDocument();

    // Open drawer & lock exchange rate
    fireEvent.click(screen.getByRole('button', { name: '汇率与定价抽屉' }));
    fireEvent.click(screen.getByRole('button', { name: '锁定此汇率' }));
    await waitFor(() => {
      expect(updatePrefsSpy).toHaveBeenCalledWith(
        expect.objectContaining({ exchange_rate_auto: false })
      );
    });

    // Now verify PreferencesPage controls & version badge
    cleanup();
    resetWorkspaceState();
    renderWithQuery(<PreferencesPage />);

    expect(await screen.findByText(/^v0\.\d+\.\d+$/)).toBeInTheDocument();
    const rateInput = screen.getByLabelText('USD 对 CNY 汇率') as HTMLInputElement;
    expect(rateInput.readOnly).toBe(true);

    fireEvent.click(screen.getByRole('button', { name: '手动锁定' }));
    await waitFor(() => {
      expect(updatePrefsSpy).toHaveBeenCalledWith(
        expect.objectContaining({ exchange_rate_auto: false })
      );
    });
    expect((screen.getByLabelText('USD 对 CNY 汇率') as HTMLInputElement).readOnly).toBe(false);

    fireEvent.click(
      screen.getByLabelText(/自动联网更新模型价格、汇率与 AI 订阅目录/)
    );
    await waitFor(() => {
      expect(updatePrefsSpy).toHaveBeenCalledWith(
        expect.objectContaining({ auto_sync_pricing: false })
      );
    });

    fireEvent.click(screen.getByRole('button', { name: '刷新目录与汇率' }));
    await waitFor(() => {
      expect(syncSpy).toHaveBeenLastCalledWith(true);
    });
  });

  it('persists device rename on tab switch without clicking 保存设置', async () => {
    let persistedPrefs = makePreferences({ device_display_name: 'win-workstation' });
    let persistedDevices = [
      {
        device_id: 'dev-test-1',
        device_name: 'win-workstation',
        platform: 'windows',
        created_at_ms: 1_700_000_000_000,
      },
      {
        device_id: 'dev-test-2',
        device_name: 'MacBookPro',
        platform: 'macos',
        created_at_ms: 1_700_000_100_000,
      },
    ];

    vi.spyOn(ipc, 'getBootstrapState').mockImplementation(async () => ({
      ...makeBootstrap(persistedPrefs),
      device: persistedDevices[0],
    }));
    vi.spyOn(ipc, 'getPreferences').mockImplementation(async () => persistedPrefs);
    vi.spyOn(ipc, 'listDevices').mockImplementation(async () => persistedDevices);
    vi.spyOn(ipc, 'getSyncStatus').mockResolvedValue({
      enabled: false,
      worker_url: null,
      e2ee_enabled: false,
      e2ee_kdf_salt_hex: null,
      has_bearer_token: false,
      has_e2ee_passphrase: false,
      has_cf_api_token: false,
      sse_connected: false,
      last_push_watermark_ms: 0,
      last_pull_watermark_ms: 0,
      last_sync_at_ms: null,
      last_sync_error: null,
      updated_at_ms: 1_700_000_000_000,
    });
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());
    const updatePrefsSpy = vi.spyOn(ipc, 'updatePreferences').mockImplementation(async (next) => {
      persistedPrefs = { ...next };
      persistedDevices = persistedDevices.map((d, idx) =>
        idx === 0 ? { ...d, device_name: next.device_display_name } : d
      );
      return persistedPrefs;
    });

    renderWithQuery(<App />);

    // Open 偏好设置 tab
    fireEvent.click(await screen.findByRole('button', { name: '偏好设置' }));
    const nameInput = (await screen.findByLabelText('设备显示名')) as HTMLInputElement;
    expect(nameInput.value).toBe('win-workstation');

    // Type new name and immediately switch to 概览 without blurring or clicking 保存设置
    fireEvent.change(nameInput, { target: { value: 'Office-Workstation-X' } });
    fireEvent.click(screen.getByRole('button', { name: '概览' }));

    await waitFor(() => {
      expect(updatePrefsSpy).toHaveBeenCalledWith(
        expect.objectContaining({ device_display_name: 'Office-Workstation-X' })
      );
    });

    // Switch back to 偏好设置 and verify the renamed device persists
    fireEvent.click(screen.getByRole('button', { name: '偏好设置' }));
    const reloadedInput = (await screen.findByLabelText('设备显示名')) as HTMLInputElement;
    expect(reloadedInput.value).toBe('Office-Workstation-X');
  });

  it('shows in-app Antigravity auth failure banner with re-login modal and submits auth code', async () => {
    const now = Date.now();
    const baseBootstrap = makeBootstrap();
    let authPausedReason: string | null = 'Antigravity CLI 登录已失效，请在应用内重新登录并完成授权';

    vi.spyOn(ipc, 'getBootstrapState').mockImplementation(async () => ({
      ...baseBootstrap,
      providers: [
        {
          provider_id: 'antigravity',
          enabled: true,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: false,
          last_sync_at_ms: now - 60_000,
          last_error: null,
          cli_auth_paused_reason: authPausedReason,
          updated_at_ms: now,
        },
        {
          provider_id: 'codex',
          enabled: false,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: false,
          last_sync_at_ms: null,
          last_error: null,
          cli_auth_paused_reason: 'Codex CLI 登录已失效（已停用提供商不应显示）',
          updated_at_ms: now,
        },
      ],
    }));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(baseBootstrap.preferences);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());

    const startLoginSpy = vi.spyOn(ipc, 'startProviderCliLogin').mockResolvedValue({
      provider_id: 'antigravity',
      session_id: 'agy-session-42',
      state: 'awaiting_code',
      auth_url: 'https://accounts.google.com/o/oauth2/auth?state=xyz',
      supports_code_input: true,
      expires_at_ms: now + 55_000,
      message: '已在浏览器打开 Google 登录页，完成授权后请粘贴授权码',
      error: null,
    });
    const submitCodeSpy = vi
      .spyOn(ipc, 'submitProviderCliLoginCode')
      .mockImplementation(async () => {
        authPausedReason = null;
        return {
          provider_id: 'antigravity',
          session_id: 'agy-session-42',
          state: 'succeeded',
          auth_url: null,
          supports_code_input: false,
          expires_at_ms: null,
          message: 'Antigravity 登录成功',
          error: null,
        };
      });
    const cancelSpy = vi.spyOn(ipc, 'cancelProviderCliLogin').mockResolvedValue(undefined);

    renderWithQuery(<App />);

    expect(await screen.findByText('Antigravity CLI 登录已失效')).toBeInTheDocument();
    // Disabled provider with stale pause reason must not show banner
    expect(screen.queryByText('Codex CLI 登录已失效')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '重新登录' }));
    await waitFor(() => {
      expect(startLoginSpy).toHaveBeenCalledWith('antigravity');
    });

    const dialog = await screen.findByRole('dialog', { name: 'Antigravity 登录' });
    const codeInput = within(dialog).getByLabelText('授权码') as HTMLInputElement;
    fireEvent.change(codeInput, { target: { value: '4/0A-sample-auth-code' } });
    fireEvent.click(within(dialog).getByRole('button', { name: '提交授权码' }));

    await waitFor(() => {
      expect(submitCodeSpy).toHaveBeenCalledWith(
        'antigravity',
        'agy-session-42',
        '4/0A-sample-auth-code'
      );
    });

    expect(await within(dialog).findByText('Antigravity 登录成功')).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole('button', { name: '完成' }));

    await waitFor(() => {
      expect(screen.queryByText('Antigravity CLI 登录已失效')).not.toBeInTheDocument();
      expect(screen.queryByRole('dialog', { name: 'Antigravity 登录' })).not.toBeInTheDocument();
    });

    // Re-opening and cancelling must invoke cancelProviderCliLogin
    useWorkspaceStore.getState().openAuthModal('antigravity');
    const reopened = await screen.findByRole('dialog', { name: 'Antigravity 登录' });
    fireEvent.click(within(reopened).getByRole('button', { name: '取消' }));
    await waitFor(() => {
      expect(cancelSpy).toHaveBeenCalledWith('antigravity');
    });
  });

  it('polls Claude Code / Codex browser callbacks and supports Claude code fallback + API key verification recovery', async () => {
    const now = Date.now();
    const baseBootstrap = makeBootstrap();
    let claudePaused: string | null = 'Claude Code OAuth 已过期';
    let kimiPaused: string | null = 'kimi_code 官方接口返回 HTTP 401: invalid key';

    vi.spyOn(ipc, 'getBootstrapState').mockImplementation(async () => ({
      ...baseBootstrap,
      providers: [
        {
          provider_id: 'claude_code',
          enabled: true,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: false,
          last_sync_at_ms: now - 30_000,
          last_error: null,
          cli_auth_paused_reason: claudePaused,
          updated_at_ms: now,
        },
        {
          provider_id: 'kimi_code',
          enabled: true,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: true,
          last_sync_at_ms: now - 30_000,
          last_error: null,
          cli_auth_paused_reason: kimiPaused,
          updated_at_ms: now,
        },
      ],
    }));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(baseBootstrap.preferences);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());

    const startCliSpy = vi.spyOn(ipc, 'startProviderCliLogin').mockImplementation(async (pid) => ({
      provider_id: pid,
      session_id: `${pid}-sess-1`,
      state: 'awaiting_browser',
      auth_url:
        pid === 'claude_code'
          ? 'https://claude.ai/oauth/authorize?state=1'
          : 'https://auth.openai.com/oauth/authorize?state=2',
      supports_code_input: pid === 'claude_code',
      expires_at_ms: now + 60_000,
      message:
        pid === 'claude_code'
          ? '已在浏览器打开 Claude 登录页，完成授权后将自动恢复同步'
          : '已在浏览器打开 OpenAI 登录页，完成授权后将自动恢复同步',
      error: null,
    }));
    const pollCliSpy = vi.spyOn(ipc, 'pollProviderCliLogin').mockImplementation(async (pid, sid) => {
      claudePaused = null;
      return {
        provider_id: pid,
        session_id: sid,
        state: 'succeeded',
        auth_url: null,
        supports_code_input: false,
        expires_at_ms: null,
        message: `${pid === 'claude_code' ? 'Claude Code' : 'Codex'} 登录成功`,
        error: null,
      };
    });
    const setKeySpy = vi
      .spyOn(ipc, 'setProviderApiKey')
      .mockRejectedValueOnce(new Error('kimi_code 官方接口返回 HTTP 401: invalid_authentication_error'))
      .mockImplementationOnce(async () => {
        kimiPaused = null;
      });
    vi.spyOn(ipc, 'cancelProviderCliLogin').mockResolvedValue(undefined);

    renderWithQuery(<App />);

    expect(await screen.findByText('Claude Code CLI 登录已失效')).toBeInTheDocument();
    expect(screen.getByText('Kimi Code 密钥已失效')).toBeInTheDocument();

    // 1. Recover Claude Code via browser polling
    fireEvent.click(screen.getByRole('button', { name: '重新登录' }));
    const claudeDialog = await screen.findByRole('dialog', { name: 'Claude Code 登录' });
    expect(startCliSpy).toHaveBeenCalledWith('claude_code');
    expect(within(claudeDialog).getByRole('button', { name: '粘贴授权码' })).toBeInTheDocument();

    await waitFor(
      () => {
        expect(pollCliSpy).toHaveBeenCalledWith('claude_code', 'claude_code-sess-1');
      },
      { timeout: 3000 }
    );
    expect(await within(claudeDialog).findByText('Claude Code 登录成功')).toBeInTheDocument();
    fireEvent.click(within(claudeDialog).getByRole('button', { name: '完成' }));

    // 2. Recover Kimi Code API key with verification failure then retry success
    fireEvent.click(screen.getByRole('button', { name: '更新密钥' }));
    const kimiDialog = await screen.findByRole('dialog', { name: 'Kimi Code 密钥更新' });
    const keyInput = within(kimiDialog).getByLabelText('Kimi Code / Moonshot 官方 Key') as HTMLInputElement;
    fireEvent.change(keyInput, { target: { value: 'sk-kimi-wrong' } });
    fireEvent.click(within(kimiDialog).getByRole('button', { name: '验证并保存' }));

    expect(
      await within(kimiDialog).findByText('kimi_code 官方接口返回 HTTP 401: invalid_authentication_error')
    ).toBeInTheDocument();
    expect(setKeySpy).toHaveBeenNthCalledWith(1, 'kimi_code', 'sk-kimi-wrong', true);

    fireEvent.change(keyInput, { target: { value: 'sk-kimi-valid' } });
    fireEvent.click(within(kimiDialog).getByRole('button', { name: '验证并保存' }));
    expect(await within(kimiDialog).findByText('Kimi Code 密钥已验证并恢复同步')).toBeInTheDocument();
    expect(setKeySpy).toHaveBeenNthCalledWith(2, 'kimi_code', 'sk-kimi-valid', true);

    fireEvent.click(within(kimiDialog).getByRole('button', { name: '完成' }));
    await waitFor(() => {
      expect(screen.queryByText('Kimi Code 密钥已失效')).not.toBeInTheDocument();
    });

    // 3. Codex modal does not offer code fallback input and polls browser callback cleanly
    useWorkspaceStore.getState().openAuthModal('codex');
    const codexDialog = await screen.findByRole('dialog', { name: 'Codex 登录' });
    expect(within(codexDialog).queryByRole('button', { name: '粘贴授权码' })).not.toBeInTheDocument();
    await waitFor(
      () => {
        expect(pollCliSpy).toHaveBeenCalledWith('codex', 'codex-sess-1');
      },
      { timeout: 3000 }
    );
    expect(await within(codexDialog).findByText('Codex 登录成功')).toBeInTheDocument();
  });

  it('keeps polling Claude awaiting_code until browser callback completes and isolates stale API key modal requests', async () => {
    const now = Date.now();
    const baseBootstrap = makeBootstrap();
    let claudePaused: string | null = 'Claude Code OAuth 已失效';

    vi.spyOn(ipc, 'getBootstrapState').mockImplementation(async () => ({
      ...baseBootstrap,
      providers: [
        {
          provider_id: 'claude_code',
          enabled: true,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: false,
          last_sync_at_ms: now - 30_000,
          last_error: null,
          cli_auth_paused_reason: claudePaused,
          updated_at_ms: now,
        },
        {
          provider_id: 'kimi_code',
          enabled: true,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: true,
          last_sync_at_ms: now - 30_000,
          last_error: null,
          cli_auth_paused_reason: 'kimi_code 官方接口返回 HTTP 401: authentication failed',
          updated_at_ms: now,
        },
      ],
    }));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(baseBootstrap.preferences);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());

    vi.spyOn(ipc, 'startProviderCliLogin').mockResolvedValue({
      provider_id: 'claude_code',
      session_id: 'claude-awaiting-code-1',
      state: 'awaiting_code',
      auth_url: 'https://claude.ai/oauth/authorize?state=abc',
      supports_code_input: true,
      expires_at_ms: now + 60_000,
      message: '请粘贴浏览器获取的 Claude 授权码',
      error: null,
    });
    const pollSpy = vi
      .spyOn(ipc, 'pollProviderCliLogin')
      .mockImplementation(async (_pid, sid) => {
        claudePaused = null;
        return {
          provider_id: 'claude_code',
          session_id: sid,
          state: 'succeeded',
          auth_url: null,
          supports_code_input: false,
          expires_at_ms: null,
          message: 'Claude Code 登录成功',
          error: null,
        };
      });
    vi.spyOn(ipc, 'cancelProviderCliLogin').mockResolvedValue(undefined);

    let resolveSlowKey!: () => void;
    const setKeySpy = vi
      .spyOn(ipc, 'setProviderApiKey')
      .mockImplementationOnce(
        () =>
          new Promise<void>((resolve) => {
            resolveSlowKey = resolve;
          })
      )
      .mockResolvedValue(undefined);

    renderWithQuery(<App />);

    // 1. Even in `awaiting_code`, polling must continue so localhost browser callback clears pause
    expect(await screen.findByText('Claude Code CLI 登录已失效')).toBeInTheDocument();
    useWorkspaceStore.getState().openAuthModal('claude_code');
    const claudeDialog = await screen.findByRole('dialog', { name: 'Claude Code 登录' });
    await waitFor(
      () => {
        expect(pollSpy).toHaveBeenCalledWith('claude_code', 'claude-awaiting-code-1');
      },
      { timeout: 3000 }
    );
    expect(await within(claudeDialog).findByText('Claude Code 登录成功')).toBeInTheDocument();
    fireEvent.click(within(claudeDialog).getByRole('button', { name: '完成' }));

    // 2. Switching provider while setProviderApiKey is in-flight must ignore stale success
    useWorkspaceStore.getState().openAuthModal('kimi_code');
    const kimiDialog = await screen.findByRole('dialog', { name: 'Kimi Code 密钥更新' });
    fireEvent.change(within(kimiDialog).getByLabelText('Kimi Code / Moonshot 官方 Key'), {
      target: { value: 'sk-kimi-slow' },
    });
    fireEvent.click(within(kimiDialog).getByRole('button', { name: '验证并保存' }));
    expect(setKeySpy).toHaveBeenCalledWith('kimi_code', 'sk-kimi-slow', true);

    act(() => {
      useWorkspaceStore.getState().openAuthModal('minimax_code');
    });
    const mmDialog = await screen.findByRole('dialog', { name: 'MiniMax Code 密钥更新' });

    await act(async () => {
      resolveSlowKey();
      await Promise.resolve();
    });

    expect(
      within(mmDialog).queryByText(/密钥已验证并恢复同步/)
    ).not.toBeInTheDocument();
    expect(within(mmDialog).getByLabelText('MiniMax 官方 API Key')).toBeInTheDocument();
  });

  it('adopts terminal poll result instead of calling submit_code when in-flight poll completes during code submission', async () => {
    const now = Date.now();
    const baseBootstrap = makeBootstrap();
    let claudePaused: string | null = 'Claude Code OAuth 已失效';

    vi.spyOn(ipc, 'getBootstrapState').mockImplementation(async () => ({
      ...baseBootstrap,
      providers: [
        {
          provider_id: 'claude_code',
          enabled: true,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: false,
          last_sync_at_ms: now - 30_000,
          last_error: null,
          cli_auth_paused_reason: claudePaused,
          updated_at_ms: now,
        },
      ],
    }));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(baseBootstrap.preferences);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());

    vi.spyOn(ipc, 'startProviderCliLogin').mockResolvedValue({
      provider_id: 'claude_code',
      session_id: 'claude-race-1',
      state: 'awaiting_code',
      auth_url: 'https://claude.ai/oauth/authorize?state=race',
      supports_code_input: true,
      expires_at_ms: now + 60_000,
      message: '请粘贴浏览器获取的 Claude 授权码',
      error: null,
    });

    let resolvePoll!: (res: Awaited<ReturnType<typeof ipc.pollProviderCliLogin>>) => void;
    const pollSpy = vi.spyOn(ipc, 'pollProviderCliLogin').mockImplementation(
      () =>
        new Promise((resolve) => {
          resolvePoll = resolve;
        })
    );
    const submitSpy = vi.spyOn(ipc, 'submitProviderCliLoginCode').mockRejectedValue(
      new Error('should not be called when in-flight poll already succeeded')
    );
    vi.spyOn(ipc, 'cancelProviderCliLogin').mockResolvedValue(undefined);

    renderWithQuery(<App />);
    expect(await screen.findByText('Claude Code CLI 登录已失效')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '重新登录' }));
    const dialog = await screen.findByRole('dialog', { name: 'Claude Code 登录' });

    await waitFor(
      () => {
        expect(pollSpy).toHaveBeenCalledWith('claude_code', 'claude-race-1');
      },
      { timeout: 3000 }
    );

    // User clicks submit while the poll request is still in-flight
    fireEvent.change(within(dialog).getByLabelText('授权码'), {
      target: { value: 'code_abc#state_xyz' },
    });
    fireEvent.click(within(dialog).getByRole('button', { name: '提交授权码' }));

    await act(async () => {
      claudePaused = null;
      resolvePoll({
        provider_id: 'claude_code',
        session_id: 'claude-race-1',
        state: 'succeeded',
        auth_url: null,
        supports_code_input: false,
        expires_at_ms: null,
        message: 'Claude Code 登录成功',
        error: null,
      });
      await Promise.resolve();
    });

    expect(await within(dialog).findByText('Claude Code 登录成功')).toBeInTheDocument();
    expect(submitSpy).not.toHaveBeenCalled();

    fireEvent.click(within(dialog).getByRole('button', { name: '完成' }));
    await waitFor(() => {
      expect(screen.queryByText('Claude Code CLI 登录已失效')).not.toBeInTheDocument();
    });
  });

  it('always renders Antigravity auth code confirm button with defined theme tokens across all modal states', async () => {
    const parseCssCustomProperties = (block: string): Record<string, string> => {
      const vars: Record<string, string> = {};
      for (const match of block.matchAll(/(--[a-zA-Z0-9_-]+)\s*:\s*([^;]+);/g)) {
        vars[match[1]] = match[2].trim();
      }
      return vars;
    };
    const rootBlockMatch = indexCssRaw.match(/^:root\s*\{([\s\S]*?)^\}/m);
    const lightBlockMatch = indexCssRaw.match(
      /^:root\[data-theme="light"\],\s*\r?\n\[data-theme="light"\]\s*\{([\s\S]*?)^\}/m
    );
    const rootCssVars = parseCssCustomProperties(rootBlockMatch?.[1] ?? '');
    const lightCssVars = parseCssCustomProperties(lightBlockMatch?.[1] ?? '');
    expect(Object.keys(rootCssVars).length).toBeGreaterThan(0);
    expect(Object.keys(lightCssVars).length).toBeGreaterThan(0);

    const serializeCssVars = (vars: Record<string, string>) =>
      Object.entries(vars)
        .map(([k, v]) => `${k}: ${v};`)
        .join(' ');
    const styleEl = document.createElement('style');
    styleEl.textContent = `:root { ${serializeCssVars(rootCssVars)} } :root[data-theme="light"] { ${serializeCssVars(lightCssVars)} }`;
    document.head.appendChild(styleEl);

    const prevThemeAttr = document.documentElement.dataset.theme;
    const prevInlineStyleAttr = document.documentElement.getAttribute('style');

    const assertThemeComputedTokens = (theme: 'dark' | 'light') => {
      document.documentElement.dataset.theme = theme;
      document.documentElement.removeAttribute('style');
      const computed = getComputedStyle(document.documentElement);
      const accentPrimary = computed.getPropertyValue('--accent-primary').trim();
      const accentPrimaryFg = computed.getPropertyValue('--accent-primary-fg').trim();
      const bgSurface = computed.getPropertyValue('--bg-surface').trim();
      expect(accentPrimary).not.toBe('');
      expect(accentPrimaryFg).not.toBe('');
      expect(bgSurface).not.toBe('');
      expect(accentPrimary).not.toBe(bgSurface);
      expect(accentPrimary).not.toBe(accentPrimaryFg);
    };

    const assertDialogCssVariablesDefined = (el: HTMLElement) => {
      const html = el.outerHTML;
      expect(html).not.toContain('--accent-blue');
      expect(html).not.toContain('--accent-red');
      const referencedVars = Array.from(
        new Set(Array.from(html.matchAll(/var\((--[a-zA-Z0-9_-]+)\)/g), (m) => m[1]))
      );
      expect(referencedVars.length).toBeGreaterThan(0);
      for (const varName of referencedVars) {
        expect(rootCssVars[varName]).toBeTruthy();
      }
    };

    const now = Date.now();
    const baseBootstrap = makeBootstrap();
    vi.spyOn(ipc, 'getBootstrapState').mockResolvedValue(baseBootstrap);
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(baseBootstrap.preferences);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());
    vi.spyOn(ipc, 'cancelProviderCliLogin').mockResolvedValue(undefined);

    type CliStatus = Awaited<ReturnType<typeof ipc.startProviderCliLogin>>;
    let resolveStart!: (status: CliStatus) => void;
    let activeSessionStatus: CliStatus | null = null;
    const startSpy = vi.spyOn(ipc, 'startProviderCliLogin').mockImplementationOnce(
      () =>
        new Promise<CliStatus>((resolve) => {
          resolveStart = (status) => {
            activeSessionStatus = status;
            resolve(status);
          };
        })
    );
    vi.spyOn(ipc, 'pollProviderCliLogin').mockImplementation(async (pid, sid) => {
      return (
        activeSessionStatus ?? {
          provider_id: pid,
          session_id: sid,
          state: 'awaiting_code',
          auth_url: 'https://accounts.google.com/o/oauth2/auth?state=confirm',
          supports_code_input: true,
          expires_at_ms: Date.now() + 55_000,
          message: '已在浏览器打开 Google 登录页，完成授权后请粘贴授权码',
          error: null,
        }
      );
    });

    const writeText = vi.fn().mockResolvedValue(undefined);
    const prevClipboardDesc = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    });

    try {
      assertThemeComputedTokens('dark');
      assertThemeComputedTokens('light');
      if (prevThemeAttr !== undefined) {
        document.documentElement.dataset.theme = prevThemeAttr;
      } else {
        delete document.documentElement.dataset.theme;
      }
      if (prevInlineStyleAttr !== null) {
        document.documentElement.setAttribute('style', prevInlineStyleAttr);
      }

      renderWithQuery(<App />);
      await screen.findByText(/今日 API 等效费用/);

      // 1. Open Antigravity modal while startProviderCliLogin is still pending (`starting`)
      act(() => {
        useWorkspaceStore.getState().openAuthModal('antigravity');
      });
      expect(startSpy).toHaveBeenCalledWith('antigravity');

      const dialog = await screen.findByRole('dialog', { name: 'Antigravity 登录' });
      const codeInput = within(dialog).getByLabelText('授权码') as HTMLInputElement;
      const submitBtn = within(dialog).getByRole('button', { name: '提交授权码' }) as HTMLButtonElement;
      expect(codeInput).toBeInTheDocument();
      expect(submitBtn).toBeDisabled();
      expect(submitBtn).toHaveClass('btn-primary');
      expect(submitBtn.style.backgroundColor).toBe('var(--accent-primary)');
      expect(submitBtn.style.color).toBe('var(--accent-primary-fg)');
      assertDialogCssVariablesDefined(dialog);

      // Typing code while `starting` keeps submit button disabled until session_id is ready
      fireEvent.change(codeInput, { target: { value: '4/0A-pre-pasted' } });
      expect(submitBtn).toBeDisabled();

      // 2. Resolve start into `awaiting_code` -> confirm button enables, copy link & countdown appear
      await act(async () => {
        resolveStart({
          provider_id: 'antigravity',
          session_id: 'agy-confirm-1',
          state: 'awaiting_code',
          auth_url: 'https://accounts.google.com/o/oauth2/auth?state=confirm',
          supports_code_input: true,
          expires_at_ms: now + 58_000,
          message: '已在浏览器打开 Google 登录页，完成授权后请粘贴授权码',
          error: null,
        });
        await Promise.resolve();
      });

      expect(submitBtn).not.toBeDisabled();
      expect(within(dialog).getByText(/剩余 \d+s/)).toHaveClass('tabular-nums');
      assertDialogCssVariablesDefined(dialog);

      // Copy URL success
      fireEvent.click(within(dialog).getByRole('button', { name: '复制链接' }));
      await waitFor(() => {
        expect(writeText).toHaveBeenCalledWith(
          'https://accounts.google.com/o/oauth2/auth?state=confirm'
        );
      });
      expect(await within(dialog).findByText('已复制')).toBeInTheDocument();

      // Copy URL failure fallback shows manual selectable input and omits `已复制`
      writeText.mockRejectedValueOnce(new Error('clipboard blocked'));
      fireEvent.click(within(dialog).getByRole('button', { name: '已复制' }));
      expect(await within(dialog).findByText('请手动复制授权链接')).toBeInTheDocument();
      const manualUrlInput = within(dialog).getByLabelText('授权链接') as HTMLInputElement;
      expect(manualUrlInput).toHaveValue('https://accounts.google.com/o/oauth2/auth?state=confirm');
      expect(manualUrlInput).toHaveAttribute('readonly');
      expect(within(dialog).queryByText('已复制')).not.toBeInTheDocument();
      assertDialogCssVariablesDefined(dialog);

      // Start an async copy in session 1 and let it resolve after retrying into session 2
      let resolveDeferredCopy!: () => void;
      writeText.mockImplementationOnce(
        () =>
          new Promise<void>((resolve) => {
            resolveDeferredCopy = resolve;
          })
      );
      fireEvent.click(within(dialog).getByRole('button', { name: '复制链接' }));

      // Clearing code disables submit button again
      fireEvent.change(codeInput, { target: { value: '   ' } });
      expect(submitBtn).toBeDisabled();

      // 3. CLI failed state retaining stale auth_url must hide URL actions & show `重试登录`
      fireEvent.change(codeInput, { target: { value: '4/0A-bad-code' } });
      vi.spyOn(ipc, 'submitProviderCliLoginCode').mockResolvedValueOnce({
        provider_id: 'antigravity',
        session_id: 'agy-confirm-1',
        state: 'failed',
        auth_url: 'https://accounts.google.com/o/oauth2/auth?state=confirm',
        supports_code_input: true,
        expires_at_ms: null,
        message: null,
        error: '授权码无效',
      });
      fireEvent.click(submitBtn);
      expect(await within(dialog).findByRole('alert')).toHaveTextContent('授权码无效');
      expect(
        within(dialog).queryByRole('button', { name: '打开浏览器授权页' })
      ).not.toBeInTheDocument();
      expect(within(dialog).queryByRole('button', { name: '复制链接' })).not.toBeInTheDocument();
      const retryBtn = within(dialog).getByRole('button', { name: '重试登录' });
      expect(retryBtn).toHaveClass('btn-primary');
      expect(retryBtn.style.backgroundColor).toBe('var(--accent-primary)');
      expect(retryBtn.style.color).toBe('var(--accent-primary-fg)');
      assertDialogCssVariablesDefined(dialog);

      // 4. Retry into session 2 (`awaiting_code`), resolve session 1's stale copy -> must NOT mark `已复制`
      const session2Status: CliStatus = {
        provider_id: 'antigravity',
        session_id: 'agy-confirm-2',
        state: 'awaiting_code',
        auth_url: 'https://accounts.google.com/o/oauth2/auth?state=retry2',
        supports_code_input: true,
        expires_at_ms: now + 59_000,
        message: '已在浏览器打开 Google 登录页，完成授权后请粘贴授权码',
        error: null,
      };
      startSpy.mockImplementationOnce(async () => {
        activeSessionStatus = session2Status;
        return session2Status;
      });
      fireEvent.click(retryBtn);
      await waitFor(() => {
        expect(within(dialog).getByRole('button', { name: '复制链接' })).toBeInTheDocument();
      });
      await act(async () => {
        resolveDeferredCopy();
        await Promise.resolve();
      });
      expect(within(dialog).queryByText('已复制')).not.toBeInTheDocument();

      // Fail session 2 so we can test an expired `awaiting_code` session (`expires_at_ms <= now`)
      fireEvent.change(within(dialog).getByLabelText('授权码'), {
        target: { value: '4/0A-bad-2' },
      });
      vi.spyOn(ipc, 'submitProviderCliLoginCode').mockResolvedValueOnce({
        provider_id: 'antigravity',
        session_id: 'agy-confirm-2',
        state: 'failed',
        auth_url: 'https://accounts.google.com/o/oauth2/auth?state=retry2',
        supports_code_input: true,
        expires_at_ms: null,
        message: null,
        error: '授权码无效 2',
      });
      fireEvent.click(within(dialog).getByRole('button', { name: '提交授权码' }));
      const retryBtn2 = await within(dialog).findByRole('button', { name: '重试登录' });

      // 5. Expired `awaiting_code` session disables submit and hides stale URL actions
      const expiredStatus: CliStatus = {
        provider_id: 'antigravity',
        session_id: 'agy-confirm-3',
        state: 'awaiting_code',
        auth_url: 'https://accounts.google.com/o/oauth2/auth?state=expired',
        supports_code_input: true,
        expires_at_ms: Date.now() - 1_000,
        message: '已在浏览器打开 Google 登录页，完成授权后请粘贴授权码',
        error: null,
      };
      startSpy.mockImplementationOnce(async () => {
        activeSessionStatus = expiredStatus;
        return expiredStatus;
      });
      fireEvent.click(retryBtn2);
      expect(await within(dialog).findByText('会话已到期')).toBeInTheDocument();
      expect(
        within(dialog).queryByRole('button', { name: '打开浏览器授权页' })
      ).not.toBeInTheDocument();
      expect(within(dialog).queryByRole('button', { name: '复制链接' })).not.toBeInTheDocument();
      fireEvent.change(within(dialog).getByLabelText('授权码'), {
        target: { value: '4/0A-after-expiry' },
      });
      expect(within(dialog).getByRole('button', { name: '提交授权码' })).toBeDisabled();
      assertDialogCssVariablesDefined(dialog);

      // Simulate backend reaping expired session -> `failed` -> retry into `succeeded`
      act(() => {
        activeSessionStatus = {
          provider_id: 'antigravity',
          session_id: 'agy-confirm-3',
          state: 'failed',
          auth_url: 'https://accounts.google.com/o/oauth2/auth?state=expired',
          supports_code_input: true,
          expires_at_ms: null,
          message: null,
          error: '浏览器授权超时，请点击重新发起登录',
        };
      });
      const retryBtn3 = await within(dialog).findByRole(
        'button',
        { name: '重试登录' },
        { timeout: 3000 }
      );

      // 6. Retry into `succeeded` state -> `完成` button uses defined tokens
      const succeededStatus: CliStatus = {
        provider_id: 'antigravity',
        session_id: 'agy-confirm-4',
        state: 'succeeded',
        auth_url: null,
        supports_code_input: true,
        expires_at_ms: null,
        message: 'Antigravity 登录成功',
        error: null,
      };
      startSpy.mockImplementationOnce(async () => {
        activeSessionStatus = succeededStatus;
        return succeededStatus;
      });
      fireEvent.click(retryBtn3);
      const doneBtn = await within(dialog).findByRole('button', { name: '完成' });
      expect(doneBtn).toHaveClass('btn-primary');
      expect(doneBtn.style.backgroundColor).toBe('var(--accent-primary)');
      expect(doneBtn.style.color).toBe('var(--accent-primary-fg)');
      assertDialogCssVariablesDefined(dialog);
      fireEvent.click(doneBtn);

      // 7. API Key modal (`default`, `error`, `verified`) uses defined tokens everywhere
      vi.spyOn(ipc, 'setProviderApiKey')
        .mockRejectedValueOnce(new Error('HTTP 401: invalid key'))
        .mockResolvedValueOnce(undefined);

      act(() => {
        useWorkspaceStore.getState().openAuthModal('kimi_code');
      });
      const apiDialog = await screen.findByRole('dialog', { name: 'Kimi Code 密钥更新' });
      const saveKeyBtn = within(apiDialog).getByRole('button', { name: '验证并保存' });
      expect(saveKeyBtn).toHaveClass('btn-primary');
      expect(saveKeyBtn.style.backgroundColor).toBe('var(--accent-primary)');
      expect(saveKeyBtn.style.color).toBe('var(--accent-primary-fg)');
      assertDialogCssVariablesDefined(apiDialog);

      fireEvent.change(within(apiDialog).getByLabelText('Kimi Code / Moonshot 官方 Key'), {
        target: { value: 'sk-kimi-bad' },
      });
      fireEvent.click(saveKeyBtn);
      expect(await within(apiDialog).findByRole('alert')).toHaveTextContent('HTTP 401: invalid key');
      assertDialogCssVariablesDefined(apiDialog);

      fireEvent.change(within(apiDialog).getByLabelText('Kimi Code / Moonshot 官方 Key'), {
        target: { value: 'sk-kimi-good' },
      });
      fireEvent.click(within(apiDialog).getByRole('button', { name: '验证并保存' }));
      const apiDoneBtn = await within(apiDialog).findByRole('button', { name: '完成' });
      expect(apiDoneBtn).toHaveClass('btn-primary');
      expect(apiDoneBtn.style.backgroundColor).toBe('var(--accent-primary)');
      expect(apiDoneBtn.style.color).toBe('var(--accent-primary-fg)');
      assertDialogCssVariablesDefined(apiDialog);
    } finally {
      styleEl.remove();
      if (prevThemeAttr !== undefined) {
        document.documentElement.dataset.theme = prevThemeAttr;
      } else {
        delete document.documentElement.dataset.theme;
      }
      if (prevInlineStyleAttr !== null) {
        document.documentElement.setAttribute('style', prevInlineStyleAttr);
      } else {
        document.documentElement.removeAttribute('style');
      }
      if (prevClipboardDesc) {
        Object.defineProperty(navigator, 'clipboard', prevClipboardDesc);
      } else {
        delete (navigator as { clipboard?: unknown }).clipboard;
      }
    }
  });

  it('hides Antigravity CLI auth alert when sanitized pause reason is null and strips Compliance prefix from displayed reasons', async () => {
    const now = Date.now();
    const baseBootstrap = makeBootstrap();

    vi.spyOn(ipc, 'getBootstrapState').mockResolvedValue({
      ...baseBootstrap,
      providers: [
        {
          provider_id: 'antigravity',
          enabled: true,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: false,
          last_sync_at_ms: now - 5_000,
          last_error: null,
          cli_auth_paused_reason: null,
          updated_at_ms: now,
        },
        {
          provider_id: 'claude_code',
          enabled: true,
          collection_mode: 'local_log',
          custom_log_paths: [],
          has_credential: false,
          last_sync_at_ms: now - 60_000,
          last_error: null,
          cli_auth_paused_reason:
            'Compliance or configuration error: Claude Code 待登录，请在应用内重新登录',
          updated_at_ms: now,
        },
      ],
    });
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(baseBootstrap.preferences);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());

    renderWithQuery(<App />);

    expect(await screen.findByText('Claude Code CLI 登录已失效')).toBeInTheDocument();
    expect(screen.queryByText('Antigravity CLI 登录已失效')).not.toBeInTheDocument();
    expect(screen.getByText('Claude Code 待登录，请在应用内重新登录')).toBeInTheDocument();
    expect(screen.queryByText(/Compliance or configuration error:/i)).not.toBeInTheDocument();
  });
});
