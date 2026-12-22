import { useEffect, useState } from 'react';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import {
  DEFAULT_BACKDROP_CONFIG,
  computeBackdropVeil,
  computeChromeBackground,
  getBackdropPreset,
  type BackdropConfig,
  type BackdropPresetId,
} from '../lib/backdropConfig';
import { measureBrightness } from '../lib/backdropVeil';
import { ipc } from '../lib/ipc';
import { useWorkspaceStore, type ResolvedTheme } from '../stores/workspaceStore';
import type { AppPreferences } from '../types/ipc';

/** The user's background picture as a URL; null when there is none, undefined while it loads. */
export function useBackgroundImage(
  preferences: AppPreferences | null | undefined
): string | null | undefined {
  const path = preferences?.bg_mode === 'image' ? preferences.bg_image_path : null;
  const { data, isError } = useQuery({
    queryKey: ['bg-image-data-url', path],
    queryFn: () => ipc.getBackgroundImageDataUrl(),
    enabled: Boolean(path),
    staleTime: Number.POSITIVE_INFINITY,
    placeholderData: keepPreviousData,
  });
  return path && !isError ? data : null;
}

export interface WorkspaceBackdropProps {
  src?: string | null;
  presetId?: BackdropPresetId | null;
  config?: BackdropConfig;
}

/** The user's custom image or Telegram-style mesh wallpaper behind the workspace. */
export function WorkspaceBackdrop({
  src,
  presetId,
  config = DEFAULT_BACKDROP_CONFIG,
}: WorkspaceBackdropProps) {
  const theme = useWorkspaceStore((state) => state.resolvedTheme);
  const [brightness, setBrightness] = useState<number[] | null>(null);

  useEffect(() => {
    setBrightness(null);
  }, [src]);

  const preset = !src ? getBackdropPreset(presetId) : null;
  if (!src && !preset) return null;

  const blurPx = Math.max(0, config.blurPx);
  const blurScale = blurPx > 0 ? 1 + blurPx * 0.005 : 1;
  const veil = computeBackdropVeil(src ? (brightness ?? []) : [theme === 'dark' ? 72 : 210], theme, config);

  return (
    <div aria-hidden="true" data-testid="workspace-backdrop" className="workspace-backdrop">
      {src ? (
        <img
          src={src}
          alt=""
          decoding="async"
          draggable={false}
          onLoad={(event) => setBrightness(measureBrightness(event.currentTarget))}
          style={{
            opacity: brightness ? 1 : 0,
            filter: blurPx > 0 ? `blur(${blurPx}px)` : undefined,
            transform: blurScale > 1 ? `scale(${blurScale.toFixed(3)})` : undefined,
          }}
        />
      ) : (
        preset && (
          <div
            data-testid="workspace-backdrop-preset"
            data-preset-id={preset.id}
            className="workspace-backdrop-preset"
            style={{
              backgroundImage: preset.backgrounds[theme],
              filter: blurPx > 0 ? `blur(${blurPx}px)` : undefined,
              transform: blurScale > 1 ? `scale(${blurScale.toFixed(3)})` : undefined,
            }}
          />
        )
      )}
      <div className="workspace-backdrop-veil" style={{ opacity: veil }} />
    </div>
  );
}

export interface WorkspaceUiOverlayProps {
  theme: ResolvedTheme;
  cardOpacity: number;
  compact?: boolean;
}

/**
 * Miniature TokenVane workspace chrome overlaid onto a wallpaper preview (Telegram-style),
 * so users immediately judge text contrast and glass card translucency before applying.
 */
export function WorkspaceUiOverlay({
  theme,
  cardOpacity,
  compact = false,
}: WorkspaceUiOverlayProps) {
  const isLight = theme === 'light';
  const chromeBg = computeChromeBackground(theme, cardOpacity);
  const sheetAlpha = Math.min(0.92, Math.max(0.24, cardOpacity * 0.72));
  const sheetBg = isLight
    ? `rgba(252, 252, 253, ${sheetAlpha.toFixed(3)})`
    : `rgba(17, 21, 28, ${sheetAlpha.toFixed(3)})`;
  const cardBg = isLight
    ? `rgba(255, 255, 255, ${cardOpacity.toFixed(3)})`
    : `rgba(21, 25, 33, ${cardOpacity.toFixed(3)})`;
  const border = isLight ? 'rgba(15, 23, 42, 0.09)' : 'rgba(255, 255, 255, 0.11)';
  const fg = isLight ? '#0f172a' : '#f1f5f9';
  const muted = isLight ? 'rgba(15, 23, 42, 0.56)' : 'rgba(241, 245, 249, 0.58)';
  const track = isLight ? 'rgba(15, 23, 42, 0.10)' : 'rgba(255, 255, 255, 0.12)';
  const pad = compact ? 'p-2' : 'p-3';

  return (
    <div
      data-testid="backdrop-ui-preview"
      className={`pointer-events-none select-none absolute inset-0 flex gap-2 ${pad}`}
      style={{ color: fg }}
    >
      {/* Mini sidebar */}
      <div
        className={`flex flex-col justify-between shrink-0 rounded-lg ${compact ? 'w-[54px] px-1.5 py-2' : 'w-[86px] px-2 py-2.5'}`}
        style={{
          backgroundColor: chromeBg,
          border: `1px solid ${border}`,
          backdropFilter: 'blur(10px)',
        }}
      >
        <div className="space-y-1.5">
          <div className="flex items-center gap-1">
            <span
              className="inline-block w-1.5 h-1.5 rounded-full"
              style={{ backgroundColor: 'var(--accent-primary)' }}
            />
            <span className={`${compact ? 'text-[8px]' : 'text-[10px]'} font-semibold truncate`}>
              TokenVane
            </span>
          </div>
          <div
            className={`rounded-md ${compact ? 'h-3.5 px-1.5' : 'h-5 px-2'} flex items-center`}
            style={{
              backgroundColor: isLight ? 'rgba(37, 99, 235, 0.14)' : 'rgba(96, 165, 250, 0.22)',
              color: 'var(--accent-primary)',
            }}
          >
            <span className={`${compact ? 'text-[7px]' : 'text-[9px]'} font-medium`}>概览</span>
          </div>
          <div className={`rounded-md ${compact ? 'h-3 px-1.5' : 'h-4 px-2'} flex items-center`}>
            <span className={`${compact ? 'text-[7px]' : 'text-[9px]'}`} style={{ color: muted }}>
              趋势
            </span>
          </div>
          <div className={`rounded-md ${compact ? 'h-3 px-1.5' : 'h-4 px-2'} flex items-center`}>
            <span className={`${compact ? 'text-[7px]' : 'text-[9px]'}`} style={{ color: muted }}>
              订阅
            </span>
          </div>
        </div>
        <div className={`${compact ? 'text-[7px]' : 'text-[8.5px]'} tabular-nums`} style={{ color: muted }}>
          实时同步中
        </div>
      </div>

      {/* Mini content sheet */}
      <div
        className={`flex-1 min-w-0 rounded-xl flex flex-col justify-between ${compact ? 'p-2 gap-1.5' : 'p-3 gap-2.5'}`}
        style={{
          backgroundColor: sheetBg,
          border: `1px solid ${border}`,
          backdropFilter: cardOpacity < 0.96 ? 'blur(10px)' : undefined,
        }}
      >
        {/* Hero KPI mock card */}
        <div
          className={`rounded-lg ${compact ? 'p-1.5' : 'p-2.5'}`}
          style={{ backgroundColor: cardBg, border: `1px solid ${border}` }}
        >
          <div className="flex items-baseline justify-between gap-2">
            <div>
              <div className={`${compact ? 'text-[7px]' : 'text-[9px]'}`} style={{ color: muted }}>
                今日 Token
              </div>
              <div className={`${compact ? 'text-[13px]' : 'text-[19px]'} font-bold leading-tight tabular-nums`}>
                128.4K
              </div>
            </div>
            <span
              className={`${compact ? 'text-[7px]' : 'text-[9px]'} font-medium tabular-nums`}
              style={{ color: '#10b981' }}
            >
              ↑ 14.2%
            </span>
          </div>
        </div>

        {/* Quota mock card */}
        <div
          className={`rounded-lg space-y-1.5 ${compact ? 'p-1.5' : 'p-2.5'}`}
          style={{ backgroundColor: cardBg, border: `1px solid ${border}` }}
        >
          <div className="flex items-center justify-between gap-2">
            <span className={`${compact ? 'text-[7.5px]' : 'text-[9.5px]'} font-medium truncate`}>
              Codex · 5h 窗口
            </span>
            <span
              className={`${compact ? 'text-[7.5px]' : 'text-[9.5px]'} font-semibold tabular-nums`}
              style={{ color: 'var(--accent-primary)' }}
            >
              剩 76%
            </span>
          </div>
          <div className="h-1.5 rounded-full overflow-hidden" style={{ backgroundColor: track }}>
            <div
              className="h-full rounded-full"
              style={{ width: '76%', backgroundColor: 'var(--accent-primary)' }}
            />
          </div>
          {!compact && (
            <>
              <div className="flex items-center justify-between gap-2 pt-1">
                <span className="text-[9.5px] font-medium truncate">Claude · 5h 窗口</span>
                <span className="text-[9.5px] font-semibold tabular-nums" style={{ color: '#f59e0b' }}>
                  剩 24%
                </span>
              </div>
              <div className="h-1.5 rounded-full overflow-hidden" style={{ backgroundColor: track }}>
                <div
                  className="h-full rounded-full"
                  style={{ width: '24%', backgroundColor: '#f59e0b' }}
                />
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}

export interface WorkspaceMiniPreviewProps {
  src?: string | null;
  presetId?: BackdropPresetId | null;
  config: BackdropConfig;
  theme: ResolvedTheme;
  onClick?: () => void;
}

/** Live miniature workspace preview shown in Preferences -> Appearance -> Background. */
export function WorkspaceMiniPreview({
  src,
  presetId,
  config,
  theme,
  onClick,
}: WorkspaceMiniPreviewProps) {
  const [brightness, setBrightness] = useState<number[] | null>(null);
  const preset = !src ? getBackdropPreset(presetId) : null;
  const blurPx = Math.max(0, config.blurPx);
  const previewBlur = Math.round(blurPx * 0.55);
  const blurScale = previewBlur > 0 ? 1 + previewBlur * 0.008 : 1;
  const canvasBg = theme === 'light' ? '#f4f5f7' : '#0b0c0e';
  const veil = computeBackdropVeil(src ? (brightness ?? []) : [theme === 'dark' ? 72 : 210], theme, config);

  useEffect(() => {
    setBrightness(null);
  }, [src]);

  const inner = (
    <div
      data-testid="backdrop-mini-preview"
      className="relative w-full max-w-[340px] aspect-[16/10] rounded-xl overflow-hidden"
      style={{
        backgroundColor: canvasBg,
        border: '1px solid var(--border-strong)',
      }}
    >
      {src ? (
        <>
          <img
            src={src}
            alt=""
            decoding="async"
            draggable={false}
            onLoad={(event) => setBrightness(measureBrightness(event.currentTarget))}
            className="absolute inset-0 w-full h-full object-cover"
            style={{
              filter: previewBlur > 0 ? `blur(${previewBlur}px)` : undefined,
              transform: blurScale > 1 ? `scale(${blurScale.toFixed(3)})` : undefined,
            }}
          />
          <div className="absolute inset-0" style={{ backgroundColor: canvasBg, opacity: veil }} />
        </>
      ) : preset ? (
        <>
          <div
            className="absolute inset-0"
            style={{
              backgroundImage: preset.backgrounds[theme],
              filter: previewBlur > 0 ? `blur(${previewBlur}px)` : undefined,
              transform: blurScale > 1 ? `scale(${blurScale.toFixed(3)})` : undefined,
            }}
          />
          <div className="absolute inset-0" style={{ backgroundColor: canvasBg, opacity: veil }} />
        </>
      ) : (
        <div
          className="absolute inset-0"
          style={{
            background:
              theme === 'light'
                ? 'radial-gradient(65% 65% at 18% 12%, color-mix(in oklab, var(--accent-primary) 22%, transparent), transparent 72%)'
                : 'radial-gradient(65% 65% at 18% 12%, color-mix(in oklab, var(--accent-primary) 30%, transparent), transparent 72%)',
          }}
        />
      )}
      <WorkspaceUiOverlay
        theme={theme}
        cardOpacity={src || preset ? config.cardOpacity : 0.88}
        compact
      />
    </div>
  );

  if (!onClick) return inner;
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label="打开背景预览与调整"
      className="block w-full max-w-[340px] text-left rounded-xl cursor-pointer transition-transform hover:scale-[1.01] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--accent-primary)]"
    >
      {inner}
    </button>
  );
}
