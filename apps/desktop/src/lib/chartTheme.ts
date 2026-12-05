import { useMemo } from 'react';
import { useWorkspaceStore, type ResolvedTheme } from '../stores/workspaceStore';

export interface ChartTheme {
  isLight: boolean;
  canvasBg: string;
  textPrimary: string;
  textSecondary: string;
  textMuted: string;
  borderSubtle: string;
  tooltipBg: string;
  tooltipBorder: string;
  tooltipText: string;
  splitLineColor: string;
  axisLineColor: string;
  dashedTrendColor: string;
  heatmapEmptyColor: string;
  heatmapBorderColor: string;
  heatmapRamp: [string, string, string, string];
}

const DARK_CHART_THEME: ChartTheme = {
  isLight: false,
  canvasBg: '#0c0d10',
  textPrimary: '#eceff4',
  textSecondary: '#98a2b3',
  textMuted: '#6b7280',
  borderSubtle: '#232733',
  tooltipBg: '#161922',
  tooltipBorder: '#2d3343',
  tooltipText: '#eceff4',
  splitLineColor: '#1f232e',
  axisLineColor: '#2b3040',
  dashedTrendColor: '#eceff4',
  heatmapEmptyColor: '#161b22',
  heatmapBorderColor: '#0c0d10',
  heatmapRamp: ['#0f3f36', '#0d7a5f', '#22c55e', '#facc15'],
};

const LIGHT_CHART_THEME: ChartTheme = {
  isLight: true,
  canvasBg: '#ffffff',
  textPrimary: '#111827',
  textSecondary: '#475467',
  textMuted: '#667085',
  borderSubtle: '#e2e6ef',
  tooltipBg: '#ffffff',
  tooltipBorder: '#e2e6ef',
  tooltipText: '#111827',
  splitLineColor: '#eef1f6',
  axisLineColor: '#d5dbe7',
  dashedTrendColor: '#374151',
  heatmapEmptyColor: '#ebedf0',
  heatmapBorderColor: '#ffffff',
  heatmapRamp: ['#99e6be', '#2bb685', '#0e7490', '#312e81'],
};

export function getChartTheme(resolvedTheme: ResolvedTheme): ChartTheme {
  return resolvedTheme === 'light' ? LIGHT_CHART_THEME : DARK_CHART_THEME;
}

export function useChartTheme(): ChartTheme {
  const resolvedTheme = useWorkspaceStore((state) => state.resolvedTheme);
  return useMemo(() => getChartTheme(resolvedTheme), [resolvedTheme]);
}
