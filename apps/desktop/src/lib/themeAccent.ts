import type { ResolvedTheme } from '../stores/workspaceStore';

export const THEME_ACCENT_STORAGE_KEY = 'tokenvane.theme.accent_hex';
export const DEFAULT_THEME_ACCENT_HEX = '#2B7BF4';

export interface ThemeAccentPreset {
  id: string;
  hex: string;
  label: string;
}

export const THEME_ACCENT_PRESETS: readonly ThemeAccentPreset[] = [
  { id: 'blue', hex: '#2B7BF4', label: '经典蓝' },
  { id: 'green', hex: '#1DA678', label: '翡翠绿' },
  { id: 'orange', hex: '#E8683C', label: '珊瑚橙' },
  { id: 'purple', hex: '#7C5CFA', label: '靛紫' },
  { id: 'pink', hex: '#E0487A', label: '玫红' },
  { id: 'teal', hex: '#169CB8', label: '湖青' },
  { id: 'amber', hex: '#D98C1F', label: '琥珀金' },
  { id: 'slate', hex: '#526075', label: '石墨灰' },
] as const;

export function normalizeThemeAccentHex(raw?: string | null): string {
  if (!raw) return DEFAULT_THEME_ACCENT_HEX;
  const cleaned = raw.trim().replace(/^#/, '').toUpperCase();
  if (!/^[0-9A-F]{6}$/.test(cleaned)) {
    return DEFAULT_THEME_ACCENT_HEX;
  }
  return `#${cleaned}`;
}

export function parseHexRgb(hex: string): { r: number; g: number; b: number } {
  const normalized = normalizeThemeAccentHex(hex);
  const value = Number.parseInt(normalized.slice(1), 16);
  return {
    r: (value >> 16) & 0xff,
    g: (value >> 8) & 0xff,
    b: value & 0xff,
  };
}

function toHexByte(channel: number): string {
  const clamped = Math.min(255, Math.max(0, Math.round(channel)));
  return clamped.toString(16).padStart(2, '0').toUpperCase();
}

export function mixHex(hexA: string, hexB: string, weightA: number): string {
  const w = Math.min(1, Math.max(0, Number.isFinite(weightA) ? weightA : 0.5));
  const a = parseHexRgb(hexA);
  const b = parseHexRgb(hexB);
  const r = a.r * w + b.r * (1 - w);
  const g = a.g * w + b.g * (1 - w);
  const bl = a.b * w + b.b * (1 - w);
  return `#${toHexByte(r)}${toHexByte(g)}${toHexByte(bl)}`;
}

function linearizeChannel(byteVal: number): number {
  const srgb = byteVal / 255;
  return srgb <= 0.03928 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
}

function relativeLuminance(hex: string): number {
  const { r, g, b } = parseHexRgb(hex);
  return 0.2126 * linearizeChannel(r) + 0.7152 * linearizeChannel(g) + 0.0722 * linearizeChannel(b);
}

function contrastRatio(hexA: string, hexB: string): number {
  const lumA = relativeLuminance(hexA);
  const lumB = relativeLuminance(hexB);
  const lighter = Math.max(lumA, lumB);
  const darker = Math.min(lumA, lumB);
  return (lighter + 0.05) / (darker + 0.05);
}

export function contrastingForeground(hex: string): '#111827' | '#FFFFFF' {
  const { r, g, b } = parseHexRgb(hex);
  const luma = 0.2126 * (r / 255) + 0.7152 * (g / 255) + 0.0722 * (b / 255);
  return luma > 0.68 ? '#111827' : '#FFFFFF';
}

export function computeReadableAccentText(hex: string, resolvedTheme: ResolvedTheme): string {
  const base = normalizeThemeAccentHex(hex);
  const surface = resolvedTheme === 'dark' ? '#151921' : '#FFFFFF';
  const target = resolvedTheme === 'dark' ? '#FFFFFF' : '#0F172A';

  if (contrastRatio(base, surface) >= 4.5) {
    return base;
  }

  for (let step = 1; step <= 20; step += 1) {
    const candidate = mixHex(target, base, step / 20);
    if (contrastRatio(candidate, surface) >= 4.5) {
      return candidate;
    }
  }
  return target;
}

export function computeHeatmapRamp(
  hex: string,
  resolvedTheme: ResolvedTheme
): [string, string, string, string] {
  const h = normalizeThemeAccentHex(hex);
  if (resolvedTheme === 'dark') {
    return [
      mixHex(h, '#151921', 0.26),
      mixHex(h, '#151921', 0.5),
      mixHex(h, '#151921', 0.78),
      mixHex(h, '#FFFFFF', 0.78),
    ];
  }
  return [
    mixHex(h, '#FFFFFF', 0.22),
    mixHex(h, '#FFFFFF', 0.45),
    mixHex(h, '#FFFFFF', 0.72),
    mixHex(h, '#0F172A', 0.88),
  ];
}

export function loadStoredThemeAccentHex(): string {
  try {
    if (typeof window === 'undefined' || typeof window.localStorage === 'undefined') {
      return DEFAULT_THEME_ACCENT_HEX;
    }
    return normalizeThemeAccentHex(window.localStorage.getItem(THEME_ACCENT_STORAGE_KEY));
  } catch {
    return DEFAULT_THEME_ACCENT_HEX;
  }
}

export function saveStoredThemeAccentHex(rawHex: string): string {
  const normalized = normalizeThemeAccentHex(rawHex);
  try {
    if (typeof window !== 'undefined' && typeof window.localStorage !== 'undefined') {
      window.localStorage.setItem(THEME_ACCENT_STORAGE_KEY, normalized);
    }
  } catch {
    // Ignore storage errors in restricted environments
  }
  return normalized;
}

export function applyThemeAccentToDocument(
  rawHex: string,
  resolvedTheme: ResolvedTheme
): void {
  if (typeof document === 'undefined') return;
  const hex = normalizeThemeAccentHex(rawHex);
  const { r, g, b } = parseHexRgb(hex);
  const readableText = computeReadableAccentText(hex, resolvedTheme);
  const fg = contrastingForeground(hex);
  const tonalAlpha = resolvedTheme === 'dark' ? 0.2 : 0.11;

  const rootStyle = document.documentElement.style;
  rootStyle.setProperty('--accent-primary', hex);
  rootStyle.setProperty('--accent-primary-fg', fg);
  rootStyle.setProperty('--accent-tonal-bg', `rgba(${r}, ${g}, ${b}, ${tonalAlpha})`);
  rootStyle.setProperty('--accent-tonal-text', readableText);
  rootStyle.setProperty('--accent-sky', readableText);
}
