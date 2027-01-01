import { act, cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { buildModelSeriesColorMap, providerAccentColor } from '../lib/format';
import { ipc } from '../lib/ipc';
import {
  OVERVIEW_PULSE_GROUP_BY_KEY,
  OverviewPage,
  formatPulseTooltipHtml,
} from '../pages/OverviewPage';
import { TrendsPage } from '../pages/TrendsPage';
import { useWorkspaceStore } from '../stores/workspaceStore';
import {
  renderWithQuery,
  makePreferences,
  makeBootstrap,
  makeTraySummary,
  makeOverviewReport,
  makeTrendsReport,
  resetWorkspaceState,
} from './testUtils';

describe('Overview & Trends defaults, Today Live Pulse, and all-time preset', () => {
  beforeEach(() => {
    resetWorkspaceState();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('queries strictly today bounds on OverviewPage regardless of global timePreset and switches 24h pulse between model and provider', async () => {
    const overviewSpy = vi
      .spyOn(ipc, 'getOverview')
      .mockResolvedValue(makeOverviewReport());

    renderWithQuery(<OverviewPage />);

    expect(await screen.findByText('今日实时概览')).toBeInTheDocument();
    expect(screen.queryByTestId('time-range-control')).not.toBeInTheDocument();

    const chart = await screen.findByTestId('echart-stub');
    const modelBtn = screen.getByRole('button', { name: '按模型' });
    const providerBtn = screen.getByRole('button', { name: '按提供商' });
    expect(modelBtn).toHaveAttribute('aria-pressed', 'true');
    expect(providerBtn).toHaveAttribute('aria-pressed', 'false');
    expect(chart).toHaveAttribute('data-series-names', 'claude-sonnet-4-5,gpt-5.3-codex');
    expect(screen.getByTestId('overview-pulse-legend')).toBeInTheDocument();
    const firstLegendBtn = screen.getByRole('button', { name: 'claude-sonnet-4-5' });
    expect(firstLegendBtn).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(firstLegendBtn);
    expect(firstLegendBtn).toHaveAttribute('aria-pressed', 'false');
    const toggledOption = JSON.parse(chart.getAttribute('data-option-json') ?? '{}') as {
      legend?: { show?: boolean; selected?: Record<string, boolean> };
    };
    expect(toggledOption.legend?.show).toBe(false);
    expect(toggledOption.legend?.selected?.['claude-sonnet-4-5']).toBe(false);
    fireEvent.click(firstLegendBtn);
    expect(firstLegendBtn).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByText('较昨日同期 +9.8%')).toBeInTheDocument();
    expect(screen.getByText('较昨日同期 +14.5%')).toBeInTheDocument();

    // Switch to provider grouping and verify persistence across remount
    fireEvent.click(providerBtn);
    expect(providerBtn).toHaveAttribute('aria-pressed', 'true');
    expect(modelBtn).toHaveAttribute('aria-pressed', 'false');
    expect(screen.getByTestId('echart-stub')).toHaveAttribute(
      'data-series-names',
      'Claude Code,Codex'
    );
    expect(window.localStorage.getItem(OVERVIEW_PULSE_GROUP_BY_KEY)).toBe('provider');

    cleanup();
    renderWithQuery(<OverviewPage />);
    expect(await screen.findByTestId('echart-stub')).toHaveAttribute(
      'data-series-names',
      'Claude Code,Codex'
    );
    expect(screen.getByRole('button', { name: '按提供商' })).toHaveAttribute(
      'aria-pressed',
      'true'
    );

    // Even if global timePreset becomes 'all', OverviewPage continues querying only today's bounds
    act(() => {
      useWorkspaceStore.getState().setTimePreset('all');
    });
    expect(overviewSpy).toHaveBeenCalledWith(
      expect.objectContaining({ all_time: false })
    );
    expect(overviewSpy).not.toHaveBeenCalledWith(
      expect.objectContaining({ all_time: true })
    );
  });

  it('collapses 7th+ models into 其他模型 in OverviewPage 24h model pulse', async () => {
    const bucketTs = 1_770_000_000_000;
    const manyModels = Array.from({ length: 8 }, (_, idx) => ({
      key: `model-${idx + 1}`,
      label: `model-${idx + 1}`,
      total_tokens: (8 - idx) * 10_000,
      total_cost_micro_usd: (8 - idx) * 100_000,
      points: [
        {
          bucket_start_ms: bucketTs,
          tokens: (8 - idx) * 10_000,
          cost_micro_usd: (8 - idx) * 100_000,
          requests: 1,
        },
      ],
    }));
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(
      makeOverviewReport({ today_hourly_model_series: manyModels })
    );

    renderWithQuery(<OverviewPage />);
    const chart = await screen.findByTestId('echart-stub');
    expect(chart).toHaveAttribute(
      'data-series-names',
      'model-1,model-2,model-3,model-4,model-5,model-6,其他模型'
    );
  });

  it('colors model bars using their provider primary colors and tonal variants within the same provider', async () => {
    const bucketTs = 1_770_000_000_000;
    const models = [
      {
        key: 'gemini-4-neon',
        label: 'gemini-4-neon',
        provider_id: 'antigravity',
        total_tokens: 180_000,
        total_cost_micro_usd: 180_000,
        points: [{ bucket_start_ms: bucketTs, tokens: 180_000, cost_micro_usd: 180_000, requests: 3 }],
      },
      {
        key: 'claude-opus-5-6',
        label: 'claude-opus-5-6',
        provider_id: 'claude_code',
        total_tokens: 90_000,
        total_cost_micro_usd: 90_000,
        points: [{ bucket_start_ms: bucketTs, tokens: 90_000, cost_micro_usd: 90_000, requests: 2 }],
      },
      {
        key: 'gpt-6.3-astra',
        label: 'gpt-6.3-astra',
        provider_id: 'codex',
        total_tokens: 80_000,
        total_cost_micro_usd: 80_000,
        points: [{ bucket_start_ms: bucketTs, tokens: 80_000, cost_micro_usd: 80_000, requests: 2 }],
      },
      {
        key: 'claude-sonnet-4-5',
        label: 'claude-sonnet-4-5',
        provider_id: 'claude_code',
        total_tokens: 40_000,
        total_cost_micro_usd: 40_000,
        points: [{ bucket_start_ms: bucketTs, tokens: 40_000, cost_micro_usd: 40_000, requests: 1 }],
      },
    ];
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(
      makeOverviewReport({ today_hourly_model_series: models })
    );

    renderWithQuery(<OverviewPage />);
    const chart = await screen.findByTestId('echart-stub');
    const option = JSON.parse(chart.getAttribute('data-option-json') ?? '{}') as {
      series?: Array<{ name?: string; itemStyle?: { color?: string } }>;
    };
    const byName = new Map(
      (option.series ?? []).map((s) => [s.name ?? '', s.itemStyle?.color ?? ''])
    );
    expect(byName.get('gemini-4-neon')).toBe(providerAccentColor('antigravity'));
    expect(byName.get('claude-opus-5-6')).toBe(providerAccentColor('claude_code'));
    expect(byName.get('gpt-6.3-astra')).toBe(providerAccentColor('codex'));
    expect(byName.get('claude-sonnet-4-5')).toBe('#E59A7F');

    // Also infers provider when provider_id is omitted and stays stable regardless of rank order
    const inferred = buildModelSeriesColorMap([
      { key: 'gemini-4-neon' },
      { key: 'claude-opus-5-6' },
      { key: 'gpt-6.3-astra' },
      { key: 'claude-sonnet-4-5' },
      { key: 'claude-haiku-4-5' },
    ]);
    expect(inferred.get('gemini-4-neon')).toBe('#4F6BF0');
    expect(inferred.get('claude-opus-5-6')).toBe('#D96B43');
    expect(inferred.get('gpt-6.3-astra')).toBe('#249B74');
    expect(inferred.get('claude-sonnet-4-5')).toBe('#E59A7F');
    expect(inferred.get('claude-haiku-4-5')).toBe('#A4553D');
  });

  it('lists constituent models inside 其他模型 tooltip breakdown and summarizes 7th+ overflow', () => {
    const breakdown = [
      { name: 'codex-auto-review', values: [0, 20_000] },
      { name: 'claude-haiku-5-5', values: [0, 5_000] },
      { name: 'extra-a', values: [0, 4_000] },
      { name: 'extra-b', values: [0, 3_000] },
      { name: 'extra-c', values: [0, 2_000] },
      { name: 'extra-d', values: [0, 1_500] },
      { name: 'extra-e', values: [0, 500] },
      { name: 'zero-this-hour', values: [9_000, 0] },
    ];
    const html = formatPulseTooltipHtml(
      [
        {
          axisValueLabel: '14:00',
          dataIndex: 1,
          seriesId: 'pulse-model-gemini-4-neon',
          seriesName: 'gemini-4-neon',
          color: '#4F6BF0',
          value: 100_000,
        },
        {
          axisValueLabel: '14:00',
          dataIndex: 1,
          seriesId: 'pulse-model-other',
          seriesName: '其他模型',
          color: '#64748B',
          value: 36_000,
        },
      ],
      '#334155',
      breakdown
    );

    expect(html).toContain('14:00');
    expect(html).toContain('其他模型');
    expect(html).toContain('codex-auto-review');
    expect(html).toContain('20.0K');
    expect(html).toContain('extra-c');
    // 5 visible contributors + 2 overflow collapsed into 其余 2 款 (1500 + 500 = 2,000)
    expect(html).not.toContain('extra-d');
    expect(html).not.toContain('zero-this-hour');
    expect(html).toContain('其余 2 款');
    expect(html).toContain('2,000');
    expect(html).toContain('合计');
  });

  it('defaults Trends to Auto granularity & Provider dimension and hides previous-period deltas for All preset', async () => {
    const trendsSpy = vi
      .spyOn(ipc, 'getTrends')
      .mockResolvedValue(makeTrendsReport({ effective_granularity: 'daily' }));

    renderWithQuery(<TrendsPage />);

    expect(await screen.findByText('自动: 天')).toBeInTheDocument();
    expect(screen.getByLabelText('时间粒度')).toHaveValue('auto');
    expect(screen.getByLabelText('分组维度')).toHaveValue('provider');
    await waitFor(() =>
      expect(screen.getByTestId('echart-stub').getAttribute('data-series-names')).toMatch(
        /^Claude Code,Antigravity,前 7 日 · \d+\/\d+–\d+\/\d+$/
      )
    );
    expect(trendsSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        granularity: 'auto',
        dimension: 'provider',
        filter: expect.objectContaining({ all_time: false }),
      })
    );

    fireEvent.change(screen.getByLabelText('时间粒度'), { target: { value: 'hourly' } });
    fireEvent.change(screen.getByLabelText('分组维度'), { target: { value: 'model' } });
    await waitFor(() => {
      expect(trendsSpy).toHaveBeenLastCalledWith(
        expect.objectContaining({
          granularity: 'hourly',
          dimension: 'model',
        })
      );
    });
    expect(screen.getByText('区间增量变化对比')).toBeInTheDocument();
    expect(screen.getByText('前 7 日 Token')).toBeInTheDocument();
    expect(screen.getByText('Token 环比')).toBeInTheDocument();
    expect(screen.getByText('费用环比')).toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '缓存命中率' })).toBeInTheDocument();

    // Navigate to TrendsPage, select '全部', and verify all-time period deltas hide cleanly
    cleanup();
    trendsSpy.mockResolvedValue(makeTrendsReport({ effective_granularity: 'weekly' }));
    const prefs = makePreferences();
    vi.spyOn(ipc, 'getBootstrapState').mockResolvedValue(makeBootstrap(prefs));
    vi.spyOn(ipc, 'getPreferences').mockResolvedValue(prefs);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());

    renderWithQuery(<App />);
    fireEvent.click(await screen.findByRole('button', { name: '趋势分析' }));
    fireEvent.click(await screen.findByRole('button', { name: '全部' }));

    await waitFor(() => {
      expect(trendsSpy).toHaveBeenLastCalledWith(
        expect.objectContaining({
          filter: expect.objectContaining({ all_time: true, start_ms: 0 }),
        })
      );
    });
    expect(await screen.findByText('自动: 周')).toBeInTheDocument();
    expect(screen.getByText('全周期累计分布汇总')).toBeInTheDocument();
    expect(screen.queryByText('前 7 日 Token')).not.toBeInTheDocument();
    expect(screen.queryByText('Token 环比')).not.toBeInTheDocument();
    expect(screen.queryByText('费用环比')).not.toBeInTheDocument();
    expect(screen.getByRole('columnheader', { name: '缓存命中率' })).toBeInTheDocument();
  });
});
