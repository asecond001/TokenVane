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
  canvasBg: '#151921',
  textPrimary: '#EDF0F5',
  textSecondary: '#9CA3AF',
  textMuted: '#6B7280',
  borderSubtle: '#262D3B',
  tooltipBg: '#1A1F29',
  tooltipBorder: '#2D3546',
  tooltipText: '#EDF0F5',
  splitLineColor: '#222834',
  axisLineColor: '#2C3444',
  dashedTrendColor: '#475569',
  heatmapEmptyColor: '#1E242E',
  heatmapBorderColor: '#151921',
  heatmapRamp: ['#243545', '#3B5873', '#6085A6', '#B4CFE6'],
};

const LIGHT_CHART_THEME: ChartTheme = {
  isLight: true,
  canvasBg: '#ffffff',
  textPrimary: '#111827',
  textSecondary: '#4B5563',
  textMuted: '#6B7280',
  borderSubtle: '#E5E7EB',
  tooltipBg: '#ffffff',
  tooltipBorder: '#E5E7EB',
  tooltipText: '#111827',
  splitLineColor: '#F1F3F5',
  axisLineColor: '#E5E7EB',
  dashedTrendColor: '#CBD5E1',
  heatmapEmptyColor: '#EFF2F6',
  heatmapBorderColor: '#ffffff',
  heatmapRamp: ['#D9E4EE', '#9FB8CD', '#5B7C99', '#253D54'],
};

export function getChartTheme(resolvedTheme: ResolvedTheme): ChartTheme {
  return resolvedTheme === 'light' ? LIGHT_CHART_THEME : DARK_CHART_THEME;
}

export function useChartTheme(): ChartTheme {
  const resolvedTheme = useWorkspaceStore((state) => state.resolvedTheme);
  return useMemo(() => getChartTheme(resolvedTheme), [resolvedTheme]);
}
