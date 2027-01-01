import { useMemo } from 'react';
import {
  DEFAULT_THEME_ACCENT_HEX,
  computeHeatmapRamp,
  normalizeThemeAccentHex,
} from './themeAccent';
import { useWorkspaceStore, type ResolvedTheme } from '../stores/workspaceStore';

/**
 * Concrete font stack for ECharts Canvas text.
 *
 * Avoids starting with generic `sans-serif`: ZRender's `measureText` uses a detached `<canvas>`
 * that does not inherit `<html lang="zh-CN">`, whereas the mounted chart canvas does. On macOS
 * WKWebView that resolves `sans-serif` to Helvetica when measuring and PingFang SC when painting,
 * causing Latin model names to render wider than measured and collide or clip in legends.
 */
export const CHART_FONT_FAMILY =
  '"Helvetica Neue", "Segoe UI", "Inter", "PingFang SC", "Microsoft YaHei", sans-serif';

export interface ChartTheme {
  isLight: boolean;
  accentColor: string;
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

const DARK_BASE_THEME: Omit<ChartTheme, 'accentColor' | 'heatmapRamp'> = {
  isLight: false,
  canvasBg: '#151921',
  textPrimary: '#EDF0F5',
  textSecondary: '#A8B1BF',
  textMuted: '#8A94A6',
  borderSubtle: '#262D3B',
  tooltipBg: '#1A1F29',
  tooltipBorder: '#2D3546',
  tooltipText: '#EDF0F5',
  splitLineColor: '#222834',
  axisLineColor: '#2C3444',
  dashedTrendColor: '#64748B',
  heatmapEmptyColor: '#1E242E',
  heatmapBorderColor: '#151921',
};

const LIGHT_BASE_THEME: Omit<ChartTheme, 'accentColor' | 'heatmapRamp'> = {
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
  dashedTrendColor: '#94A3B8',
  heatmapEmptyColor: '#EFF2F6',
  heatmapBorderColor: '#ffffff',
};

export function getChartTheme(
  resolvedTheme: ResolvedTheme,
  accentHex = DEFAULT_THEME_ACCENT_HEX
): ChartTheme {
  const normalized = normalizeThemeAccentHex(accentHex);
  const base = resolvedTheme === 'light' ? LIGHT_BASE_THEME : DARK_BASE_THEME;
  return {
    ...base,
    accentColor: normalized,
    heatmapRamp: computeHeatmapRamp(normalized, resolvedTheme),
  };
}

export function useChartTheme(): ChartTheme {
  const resolvedTheme = useWorkspaceStore((state) => state.resolvedTheme);
  const themeAccentHex = useWorkspaceStore((state) => state.themeAccentHex);
  return useMemo(
    () => getChartTheme(resolvedTheme, themeAccentHex),
    [resolvedTheme, themeAccentHex]
  );
}
