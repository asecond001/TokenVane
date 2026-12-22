import {
  Activity,
  BarChart3,
  CalendarDays,
  Cpu,
  Database,
  LayoutDashboard,
  Settings,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';
import { TodayCost, TodayTokens } from './TodayMetric';
import { APP_VERSION } from '../lib/appVersion';
import { useUpdaterStore } from '../lib/updater';
import { useWorkspaceStore, type NavPage } from '../stores/workspaceStore';
import type { TraySummary } from '../types/ipc';

export interface SidebarProps {
  traySummary?: TraySummary;
}

const ANALYTICS_NAV: Array<{ id: NavPage; label: string; icon: typeof LayoutDashboard }> = [
  { id: 'overview', label: '概览', icon: LayoutDashboard },
  { id: 'trends', label: '趋势分析', icon: Activity },
  { id: 'monthly', label: '统计', icon: CalendarDays },
  { id: 'models', label: '模型对比', icon: Cpu },
  { id: 'subscriptions', label: '用量', icon: BarChart3 },
];

const SYSTEM_NAV: Array<{ id: NavPage; label: string; icon: typeof Database }> = [
  { id: 'sources', label: '数据源与合规', icon: Database },
  { id: 'preferences', label: '偏好设置', icon: Settings },
];

export function Sidebar({ traySummary }: SidebarProps) {
  const { activePage, setActivePage, currency, usdToCnyRate } = useWorkspaceStore(
    useShallow((s) => ({
      activePage: s.activePage,
      setActivePage: s.setActivePage,
      currency: s.currency,
      usdToCnyRate: s.usdToCnyRate,
    }))
  );
  const availableUpdate = useUpdaterStore((s) => s.availableUpdate);

  const renderItem = (item: { id: NavPage; label: string; icon: typeof LayoutDashboard }) => {
    const active = activePage === item.id;
    const Icon = item.icon;
    return (
      <button
        key={item.id}
        type="button"
        data-selected={active ? 'true' : undefined}
        onClick={() => setActivePage(item.id)}
        className="row-interactive nav-item relative w-full flex items-center gap-3 px-3 py-2 text-left text-[13px] cursor-pointer"
        style={{
          color: active ? 'var(--accent-tonal-text)' : 'var(--text-secondary)',
          fontWeight: active ? 600 : 450,
        }}
      >
        <Icon
          className="w-4 h-4 shrink-0"
          style={{
            color: active ? 'var(--accent-tonal-text)' : 'var(--text-muted)',
          }}
        />
        <span>{item.label}</span>
      </button>
    );
  };

  return (
    <aside
      data-slide-group
      className="workspace-chrome relative z-10 flex flex-col justify-between shrink-0 h-full"
      style={{ width: '212px' }}
    >
      <div className="px-3 pt-3 pb-2.5 space-y-6 overflow-y-auto">
        <div>
          <div
            className="px-3 pb-2 text-[11px] font-medium"
            style={{ color: 'var(--text-muted)' }}
          >
            监测视图
          </div>
          <nav className="space-y-0.5">{ANALYTICS_NAV.map(renderItem)}</nav>
        </div>

        <div>
          <div
            className="px-3 pb-2 flex items-center justify-between text-[11px] font-medium"
            style={{ color: 'var(--text-muted)' }}
          >
            <span>系统配置</span>
            <div className="flex items-center gap-1.5">
              {availableUpdate && (
                <button
                  type="button"
                  onClick={() => setActivePage('preferences')}
                  className="px-1.5 py-0.5 rounded-md text-[9.5px] font-medium normal-case tracking-normal cursor-pointer hover:opacity-90 tabular-nums"
                  style={{
                    backgroundColor: 'var(--status-live-soft)',
                    color: 'var(--accent-emerald)',
                  }}
                  title={`发现新版本 v${availableUpdate.version}，点击前往偏好设置安装`}
                >
                  有新版本 v{availableUpdate.version}
                </button>
              )}
              <span className="font-mono text-[10px] font-normal lowercase tabular-nums">
                v{APP_VERSION}
              </span>
            </div>
          </div>
          <nav className="space-y-0.5">{SYSTEM_NAV.map(renderItem)}</nav>
        </div>
      </div>

      {/* Bottom Pinned Live Summary */}
      <div
        className="mx-3 mb-3 px-3 py-2.5 rounded-xl flex items-end justify-between gap-2 text-[11.5px] tabular-nums"
        style={{ backgroundColor: 'var(--surface-tonal-2)' }}
      >
        <div>
          <div style={{ color: 'var(--text-secondary)' }}>
            今日{' '}
            <strong style={{ color: 'var(--text-primary)', fontWeight: 600 }}>
              <TodayTokens value={traySummary?.today_tokens} />
            </strong>
          </div>
          <div style={{ color: 'var(--text-muted)' }}>
            <TodayCost
              value={traySummary?.today_cost_micro_usd}
              currency={currency}
              rate={usdToCnyRate}
            />
          </div>
        </div>
        <span style={{ color: 'var(--text-muted)' }}>
          {(traySummary?.total_ingested_events ?? 0).toLocaleString('en-US')} 条
        </span>
      </div>
    </aside>
  );
}
