import { useCallback, useEffect, useState, type CSSProperties } from 'react';
import type { ResolvedTheme } from '../stores/workspaceStore';

export const BACKDROP_CONFIG_STORAGE_KEY = 'tokenvane.backdrop.config.v1';
const BACKDROP_CONFIG_EVENT = 'tokenvane-backdrop-config-change';

export type BackdropPresetId =
  | 'aurora'
  | 'dusk'
  | 'ocean'
  | 'forest'
  | 'sakura'
  | 'graphite';

export interface BackdropPreset {
  id: BackdropPresetId;
  label: string;
  /** Multi-stop organic mesh inspired by Telegram's adaptive chat wallpapers. */
  backgrounds: Record<ResolvedTheme, string>;
  /** Representative color pair for compact UI accents. */
  swatch: [string, string];
}

export const BACKDROP_PRESETS: readonly BackdropPreset[] = [
  {
    id: 'aurora',
    label: '极光',
    swatch: ['#4F46E5', '#10B981'],
    backgrounds: {
      dark: [
        'radial-gradient(66% 58% at 14% 12%, rgba(99, 102, 241, 0.88) 0%, rgba(99, 102, 241, 0) 70%)',
        'radial-gradient(62% 54% at 86% 18%, rgba(16, 185, 129, 0.72) 0%, rgba(16, 185, 129, 0) 68%)',
        'radial-gradient(72% 62% at 52% 94%, rgba(56, 189, 248, 0.56) 0%, rgba(56, 189, 248, 0) 72%)',
        'linear-gradient(155deg, #0d1324 0%, #0b1820 52%, #0f1021 100%)',
      ].join(', '),
      light: [
        'radial-gradient(66% 58% at 14% 12%, rgba(99, 102, 241, 0.45) 0%, rgba(99, 102, 241, 0) 70%)',
        'radial-gradient(62% 54% at 86% 18%, rgba(16, 185, 129, 0.38) 0%, rgba(16, 185, 129, 0) 68%)',
        'radial-gradient(72% 62% at 52% 94%, rgba(56, 189, 248, 0.34) 0%, rgba(56, 189, 248, 0) 72%)',
        'linear-gradient(155deg, #eef2ff 0%, #ecfdf5 55%, #f0f9ff 100%)',
      ].join(', '),
    },
  },
  {
    id: 'dusk',
    label: '暮光',
    swatch: ['#F59E0B', '#EC4899'],
    backgrounds: {
      dark: [
        'radial-gradient(64% 58% at 18% 14%, rgba(245, 158, 11, 0.76) 0%, rgba(245, 158, 11, 0) 68%)',
        'radial-gradient(60% 56% at 86% 24%, rgba(236, 72, 153, 0.66) 0%, rgba(236, 72, 153, 0) 68%)',
        'radial-gradient(70% 60% at 46% 92%, rgba(124, 58, 237, 0.58) 0%, rgba(124, 58, 237, 0) 72%)',
        'linear-gradient(150deg, #1b1318 0%, #1c1020 55%, #121024 100%)',
      ].join(', '),
      light: [
        'radial-gradient(64% 58% at 18% 14%, rgba(245, 158, 11, 0.40) 0%, rgba(245, 158, 11, 0) 68%)',
        'radial-gradient(60% 56% at 86% 24%, rgba(236, 72, 153, 0.32) 0%, rgba(236, 72, 153, 0) 68%)',
        'radial-gradient(70% 60% at 46% 92%, rgba(139, 92, 246, 0.30) 0%, rgba(139, 92, 246, 0) 72%)',
        'linear-gradient(150deg, #fffbeb 0%, #fdf2f8 55%, #f5f3ff 100%)',
      ].join(', '),
    },
  },
  {
    id: 'ocean',
    label: '深海',
    swatch: ['#0284C7', '#2563EB'],
    backgrounds: {
      dark: [
        'radial-gradient(64% 58% at 16% 16%, rgba(14, 165, 233, 0.80) 0%, rgba(14, 165, 233, 0) 70%)',
        'radial-gradient(62% 54% at 84% 20%, rgba(37, 99, 235, 0.78) 0%, rgba(37, 99, 235, 0) 70%)',
        'radial-gradient(70% 60% at 50% 94%, rgba(20, 184, 166, 0.54) 0%, rgba(20, 184, 166, 0) 72%)',
        'linear-gradient(155deg, #091526 0%, #0a1c2e 52%, #091322 100%)',
      ].join(', '),
      light: [
        'radial-gradient(64% 58% at 16% 16%, rgba(14, 165, 233, 0.42) 0%, rgba(14, 165, 233, 0) 70%)',
        'radial-gradient(62% 54% at 84% 20%, rgba(59, 130, 246, 0.36) 0%, rgba(59, 130, 246, 0) 70%)',
        'radial-gradient(70% 60% at 50% 94%, rgba(20, 184, 166, 0.28) 0%, rgba(20, 184, 166, 0) 72%)',
        'linear-gradient(155deg, #e0f2fe 0%, #eff6ff 55%, #f0fdfa 100%)',
      ].join(', '),
    },
  },
  {
    id: 'forest',
    label: '松林',
    swatch: ['#059669', '#0D9488'],
    backgrounds: {
      dark: [
        'radial-gradient(64% 58% at 20% 14%, rgba(16, 185, 129, 0.76) 0%, rgba(16, 185, 129, 0) 68%)',
        'radial-gradient(62% 56% at 82% 28%, rgba(20, 184, 166, 0.66) 0%, rgba(20, 184, 166, 0) 68%)',
        'radial-gradient(68% 60% at 44% 92%, rgba(132, 204, 22, 0.42) 0%, rgba(132, 204, 22, 0) 70%)',
        'linear-gradient(155deg, #091915 0%, #0b1f1c 54%, #0f1c14 100%)',
      ].join(', '),
      light: [
        'radial-gradient(64% 58% at 20% 14%, rgba(16, 185, 129, 0.38) 0%, rgba(16, 185, 129, 0) 68%)',
        'radial-gradient(62% 56% at 82% 28%, rgba(20, 184, 166, 0.34) 0%, rgba(20, 184, 166, 0) 68%)',
        'radial-gradient(68% 60% at 44% 92%, rgba(132, 204, 22, 0.26) 0%, rgba(132, 204, 22, 0) 70%)',
        'linear-gradient(155deg, #ecfdf5 0%, #f0fdfa 55%, #f7fee7 100%)',
      ].join(', '),
    },
  },
  {
    id: 'sakura',
    label: '樱霞',
    swatch: ['#F43F5E', '#A855F7'],
    backgrounds: {
      dark: [
        'radial-gradient(64% 58% at 18% 16%, rgba(244, 63, 94, 0.72) 0%, rgba(244, 63, 94, 0) 68%)',
        'radial-gradient(62% 56% at 84% 20%, rgba(168, 85, 247, 0.68) 0%, rgba(168, 85, 247, 0) 68%)',
        'radial-gradient(70% 60% at 50% 94%, rgba(251, 146, 60, 0.48) 0%, rgba(251, 146, 60, 0) 70%)',
        'linear-gradient(155deg, #1d1018 0%, #191022 55%, #1c1412 100%)',
      ].join(', '),
      light: [
        'radial-gradient(64% 58% at 18% 16%, rgba(244, 63, 94, 0.34) 0%, rgba(244, 63, 94, 0) 68%)',
        'radial-gradient(62% 56% at 84% 20%, rgba(168, 85, 247, 0.30) 0%, rgba(168, 85, 247, 0) 68%)',
        'radial-gradient(70% 60% at 50% 94%, rgba(251, 146, 60, 0.28) 0%, rgba(251, 146, 60, 0) 70%)',
        'linear-gradient(155deg, #fff1f2 0%, #faf5ff 55%, #fff7ed 100%)',
      ].join(', '),
    },
  },
  {
    id: 'graphite',
    label: '石墨',
    swatch: ['#64748B', '#6366F1'],
    backgrounds: {
      dark: [
        'radial-gradient(64% 58% at 22% 14%, rgba(148, 163, 184, 0.56) 0%, rgba(148, 163, 184, 0) 68%)',
        'radial-gradient(62% 56% at 80% 24%, rgba(99, 102, 241, 0.50) 0%, rgba(99, 102, 241, 0) 68%)',
        'radial-gradient(72% 58% at 48% 92%, rgba(71, 85, 105, 0.62) 0%, rgba(71, 85, 105, 0) 72%)',
        'linear-gradient(155deg, #11151d 0%, #141824 55%, #0e1117 100%)',
      ].join(', '),
      light: [
        'radial-gradient(64% 58% at 22% 14%, rgba(100, 116, 139, 0.34) 0%, rgba(100, 116, 139, 0) 68%)',
        'radial-gradient(62% 56% at 80% 24%, rgba(99, 102, 241, 0.26) 0%, rgba(99, 102, 241, 0) 68%)',
        'radial-gradient(72% 58% at 48% 92%, rgba(148, 163, 184, 0.38) 0%, rgba(148, 163, 184, 0) 72%)',
        'linear-gradient(155deg, #f1f5f9 0%, #eef2ff 55%, #f8fafc 100%)',
      ].join(', '),
    },
  },
];

export const MIN_BACKDROP_OPACITY = 0.15;
export const MAX_BACKDROP_OPACITY = 1.0;
export const MAX_BACKDROP_BLUR_PX = 24;
export const MIN_CARD_OPACITY = 0.45;
export const MAX_CARD_OPACITY = 1.0;

export interface BackdropConfig {
  /** 0.15..1.0 — how strongly the wallpaper shows through the canvas tint. */
  opacity: number;
  /** 0..24 — Gaussian blur radius in CSS pixels. */
  blurPx: number;
  /** 0.45..1.0 — opacity of cards and the workspace sheet over the wallpaper. */
  cardOpacity: number;
  /** Telegram-style automatic dimming when dark theme is active. */
  dimInDark: boolean;
  /** Curated mesh wallpaper when no custom image is active. */
  presetId: BackdropPresetId | null;
}

export const DEFAULT_BACKDROP_CONFIG: BackdropConfig = {
  opacity: 0.72,
  blurPx: 0,
  cardOpacity: 0.78,
  dimInDark: true,
  presetId: null,
};

const VALID_PRESET_IDS = new Set<string>(BACKDROP_PRESETS.map((p) => p.id));

function clamp(value: number, min: number, max: number, fallback: number): number {
  if (!Number.isFinite(value)) return fallback;
  return Math.min(max, Math.max(min, value));
}

export function normalizeBackdropConfig(raw: Partial<BackdropConfig> | null | undefined): BackdropConfig {
  const preset =
    typeof raw?.presetId === 'string' && VALID_PRESET_IDS.has(raw.presetId)
      ? (raw.presetId as BackdropPresetId)
      : null;
  return {
    opacity: clamp(raw?.opacity ?? DEFAULT_BACKDROP_CONFIG.opacity, MIN_BACKDROP_OPACITY, MAX_BACKDROP_OPACITY, DEFAULT_BACKDROP_CONFIG.opacity),
    blurPx: Math.round(clamp(raw?.blurPx ?? DEFAULT_BACKDROP_CONFIG.blurPx, 0, MAX_BACKDROP_BLUR_PX, DEFAULT_BACKDROP_CONFIG.blurPx)),
    cardOpacity: clamp(raw?.cardOpacity ?? DEFAULT_BACKDROP_CONFIG.cardOpacity, MIN_CARD_OPACITY, MAX_CARD_OPACITY, DEFAULT_BACKDROP_CONFIG.cardOpacity),
    dimInDark: typeof raw?.dimInDark === 'boolean' ? raw.dimInDark : DEFAULT_BACKDROP_CONFIG.dimInDark,
    presetId: preset,
  };
}

export function getBackdropPreset(id: string | null | undefined): BackdropPreset | null {
  if (!id) return null;
  return BACKDROP_PRESETS.find((preset) => preset.id === id) ?? null;
}

let memoryBackdropConfig: BackdropConfig | null = null;

export function loadBackdropConfig(): BackdropConfig {
  try {
    if (typeof window === 'undefined' || typeof window.localStorage === 'undefined') {
      return memoryBackdropConfig ?? DEFAULT_BACKDROP_CONFIG;
    }
    const raw = window.localStorage.getItem(BACKDROP_CONFIG_STORAGE_KEY);
    if (!raw) return memoryBackdropConfig ?? DEFAULT_BACKDROP_CONFIG;
    const parsed = normalizeBackdropConfig(JSON.parse(raw) as Partial<BackdropConfig>);
    memoryBackdropConfig = parsed;
    return parsed;
  } catch {
    return memoryBackdropConfig ?? DEFAULT_BACKDROP_CONFIG;
  }
}

export function saveBackdropConfig(patch: Partial<BackdropConfig>): BackdropConfig {
  const base = memoryBackdropConfig ?? loadBackdropConfig();
  const next = normalizeBackdropConfig({ ...base, ...patch });
  if (
    memoryBackdropConfig &&
    memoryBackdropConfig.opacity === next.opacity &&
    memoryBackdropConfig.blurPx === next.blurPx &&
    memoryBackdropConfig.cardOpacity === next.cardOpacity &&
    memoryBackdropConfig.dimInDark === next.dimInDark &&
    memoryBackdropConfig.presetId === next.presetId
  ) {
    return memoryBackdropConfig;
  }
  memoryBackdropConfig = next;
  if (typeof window !== 'undefined') {
    try {
      if (typeof window.localStorage !== 'undefined') {
        window.localStorage.setItem(BACKDROP_CONFIG_STORAGE_KEY, JSON.stringify(next));
      }
    } catch {
      // Keep in-memory state consistent and still notify live listeners if storage is unavailable.
    }
    window.dispatchEvent(new CustomEvent(BACKDROP_CONFIG_EVENT, { detail: next }));
  }
  return next;
}

export function resetBackdropConfigCacheForTests(): void {
  memoryBackdropConfig = null;
}

export function resetBackdropEffects(): BackdropConfig {
  return saveBackdropConfig({
    opacity: DEFAULT_BACKDROP_CONFIG.opacity,
    blurPx: DEFAULT_BACKDROP_CONFIG.blurPx,
    cardOpacity: DEFAULT_BACKDROP_CONFIG.cardOpacity,
    dimInDark: DEFAULT_BACKDROP_CONFIG.dimInDark,
  });
}

export function hasCustomBackdropEffects(config: BackdropConfig): boolean {
  return (
    Math.abs(config.opacity - DEFAULT_BACKDROP_CONFIG.opacity) > 0.005 ||
    config.blurPx !== DEFAULT_BACKDROP_CONFIG.blurPx ||
    Math.abs(config.cardOpacity - DEFAULT_BACKDROP_CONFIG.cardOpacity) > 0.005 ||
    config.dimInDark !== DEFAULT_BACKDROP_CONFIG.dimInDark
  );
}

export function useBackdropConfig(): [
  BackdropConfig,
  (patch: Partial<BackdropConfig>) => BackdropConfig,
] {
  const [config, setConfig] = useState<BackdropConfig>(() => loadBackdropConfig());

  useEffect(() => {
    if (typeof window === 'undefined') return;
    const onCustom = (event: Event) => {
      const detail = (event as CustomEvent<BackdropConfig>).detail;
      setConfig(detail ? normalizeBackdropConfig(detail) : loadBackdropConfig());
    };
    const onStorage = (event: StorageEvent) => {
      if (event.key === BACKDROP_CONFIG_STORAGE_KEY) {
        setConfig(loadBackdropConfig());
      }
    };
    window.addEventListener(BACKDROP_CONFIG_EVENT, onCustom);
    window.addEventListener('storage', onStorage);
    return () => {
      window.removeEventListener(BACKDROP_CONFIG_EVENT, onCustom);
      window.removeEventListener('storage', onStorage);
    };
  }, []);

  const update = useCallback((patch: Partial<BackdropConfig>) => {
    const next = saveBackdropConfig(patch);
    setConfig(next);
    return next;
  }, []);

  return [config, update];
}

/**
 * Computes the canvas-colored veil opacity over a wallpaper image or preset.
 * Responds directly to the user's opacity slider, while optionally dimming bright
 * pictures in dark mode (Telegram's "Dim in Dark Mode" behavior).
 */
export function computeBackdropVeil(
  brightness: number[],
  theme: ResolvedTheme,
  config: Pick<BackdropConfig, 'opacity' | 'dimInDark'>
): number {
  const opacity = clamp(config.opacity, MIN_BACKDROP_OPACITY, MAX_BACKDROP_OPACITY, DEFAULT_BACKDROP_CONFIG.opacity);
  let dimPenalty = 0;
  if (config.dimInDark && theme === 'dark') {
    const meanLuma =
      brightness.length > 0
        ? brightness.reduce((sum, value) => sum + value, 0) / brightness.length / 255
        : 0.45;
    dimPenalty = 0.18 + Math.min(1, Math.max(0, meanLuma)) * 0.38;
  }
  const effectiveVisibility = opacity * (1 - dimPenalty);
  return Math.min(0.92, Math.max(0.04, 1 - effectiveVisibility));
}

/**
 * Frosted background color for bare-text chrome (sidebar & title bar) so navigation labels
 * always maintain WCAG AA readability even over extreme black/white photos.
 */
export function computeChromeBackground(theme: ResolvedTheme, cardOpacity: number): string {
  const card = clamp(cardOpacity, MIN_CARD_OPACITY, MAX_CARD_OPACITY, DEFAULT_BACKDROP_CONFIG.cardOpacity);
  const alpha =
    theme === 'light'
      ? Math.min(0.95, Math.max(0.82, card * 0.94))
      : Math.min(0.95, Math.max(0.78, card * 0.92));
  return theme === 'light'
    ? `rgba(248, 249, 251, ${alpha.toFixed(3)})`
    : `rgba(14, 17, 23, ${alpha.toFixed(3)})`;
}

/**
 * CSS custom properties for workspace chrome, sheet, and cards when a custom background is active.
 */
export function computeBackdropSurfaceVars(
  theme: ResolvedTheme,
  cardOpacity: number
): CSSProperties {
  const card = clamp(cardOpacity, MIN_CARD_OPACITY, MAX_CARD_OPACITY, DEFAULT_BACKDROP_CONFIG.cardOpacity);
  const sheet = Math.min(0.92, Math.max(0.24, card * 0.72));
  const sheetBg =
    theme === 'light'
      ? `rgba(252, 252, 253, ${sheet.toFixed(3)})`
      : `rgba(17, 21, 28, ${sheet.toFixed(3)})`;
  const cardBg =
    theme === 'light'
      ? `rgba(255, 255, 255, ${card.toFixed(3)})`
      : `rgba(21, 25, 33, ${card.toFixed(3)})`;

  return {
    '--chrome-bg': computeChromeBackground(theme, card),
    '--sheet-bg': sheetBg,
    '--surface-card-bg': cardBg,
  } as CSSProperties;
}
