import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from '../App';
import { SettingsNav, SettingsSection } from '../components/SettingsLayout';
import { ipc } from '../lib/ipc';
import { DataSourcesPage } from '../pages/DataSourcesPage';
import { OverviewPage } from '../pages/OverviewPage';
import { makeOverviewReport, renderWithQuery, resetWorkspaceState } from './testUtils';

beforeEach(() => {
  resetWorkspaceState();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe('page structure', () => {
  it('folds providers without usage and unfolds them on request', async () => {
    const report = makeOverviewReport();
    const [first] = report.providers;
    report.providers = [
      first,
      {
        ...first,
        provider_id: 'qcode',
        today_tokens: 0,
        month_tokens: 0,
        quota_windows: [],
        last_error: null,
      },
    ];
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(report);
    renderWithQuery(<OverviewPage />);

    const toggle = await screen.findByRole('button', { name: '显示 1 个本月无用量的提供商' });
    expect(screen.queryByText('QCode')).not.toBeInTheDocument();
    fireEvent.click(toggle);
    expect(screen.getByText('QCode')).toBeInTheDocument();
  });

  it('lists every quota window of a provider with a short label', async () => {
    const report = makeOverviewReport();
    report.providers = [
      {
        ...report.providers[0],
        quota_windows: [
          { label: 'Gemini 模型池 · 5h 限额', used_percent: 5 },
          { label: 'Gemini 模型池 · 7d 周限额', used_percent: 74 },
        ],
      },
    ];
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(report);
    renderWithQuery(<OverviewPage />);

    expect(await screen.findByText('Gemini · 5h')).toHaveAttribute('title', 'Gemini 模型池 · 5h 限额');
    expect(screen.getByText('剩余 95.0%')).toBeInTheDocument();
    expect(screen.getByText('Gemini · 7d')).toBeInTheDocument();
    expect(screen.getByText('剩余 26.0%')).toBeInTheDocument();
  });

  it('opens a data source by itself only when it needs attention', async () => {
    const base = {
      enabled: true,
      collection_mode: 'local_log' as const,
      custom_log_paths: [],
      has_credential: false,
      last_sync_at_ms: null,
      last_error: null,
      cli_auth_paused_reason: null,
      updated_at_ms: 0,
    };
    const getConfigs = vi.spyOn(ipc, 'getProviderConfigs').mockResolvedValue([
      { ...base, provider_id: 'qcode' },
      { ...base, provider_id: 'workbuddy', last_error: '读取失败' },
    ]);
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <DataSourcesPage />
      </QueryClientProvider>
    );

    const healthy = await screen.findByRole('button', { name: 'QCode 采集设置' });
    const failing = screen.getByRole('button', { name: 'Workbuddy 采集设置' });
    expect(healthy).toHaveAttribute('aria-expanded', 'false');
    expect(failing).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getAllByPlaceholderText('添加日志目录或文件')).toHaveLength(1);
    fireEvent.click(failing);
    expect(screen.queryByPlaceholderText('添加日志目录或文件')).not.toBeInTheDocument();
    expect(screen.getByText('最近采集告警：读取失败')).toBeInTheDocument();

    // A different problem opens it again.
    getConfigs.mockResolvedValue([
      { ...base, provider_id: 'qcode' },
      { ...base, provider_id: 'workbuddy', last_error: '权限不足' },
    ]);
    await act(() => queryClient.invalidateQueries());
    expect(await screen.findByText('最近采集告警：权限不足')).toBeInTheDocument();
    expect(failing).toHaveAttribute('aria-expanded', 'true');
  });

  it('starts every page at the top', async () => {
    renderWithQuery(<App />);
    const main = screen.getByRole('main');
    main.scrollTo = vi.fn();
    fireEvent.click(screen.getByRole('button', { name: '趋势分析' }));
    expect(main.scrollTo).toHaveBeenCalledWith({ top: 0 });
  });

  it('marks the settings section being read', () => {
    const sections = [
      { id: 'a', label: '甲' },
      { id: 'b', label: '乙' },
    ];
    renderWithQuery(
      <main>
        <SettingsNav sections={sections} />
        <SettingsSection id="a" title="甲">
          <p />
        </SettingsSection>
        <SettingsSection id="b" title="乙">
          <p />
        </SettingsSection>
      </main>
    );
    const nav = within(screen.getByRole('navigation', { name: '设置分类' }));
    expect(nav.getByRole('button', { name: '甲' })).toHaveAttribute('aria-current', 'true');

    const place = (id: string, top: number) =>
      vi
        .spyOn(document.getElementById(`settings-${id}`)!, 'getBoundingClientRect')
        .mockReturnValue({ top } as DOMRect);
    place('a', -400);
    place('b', 40);
    fireEvent.scroll(screen.getByRole('main'));
    expect(nav.getByRole('button', { name: '乙' })).toHaveAttribute('aria-current', 'true');
    expect(nav.getByRole('button', { name: '甲' })).not.toHaveAttribute('aria-current');

    // Jumping keeps the chosen section marked, and moves focus into it, even when scrolling ends
    // elsewhere; the next scroll by hand takes over again.
    const main = screen.getByRole('main');
    main.scrollTo = vi.fn();
    fireEvent.click(nav.getByRole('button', { name: '甲' }));
    fireEvent.scroll(main);
    expect(nav.getByRole('button', { name: '甲' })).toHaveAttribute('aria-current', 'true');
    expect(screen.getByRole('heading', { name: '甲' })).toHaveFocus();
    fireEvent.wheel(main);
    fireEvent.scroll(main);
    expect(nav.getByRole('button', { name: '乙' })).toHaveAttribute('aria-current', 'true');
  });
});
