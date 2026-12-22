import { useCallback, useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Eye, EyeOff, FlipHorizontal2, Moon, RotateCcw, RotateCw, Sun, X } from 'lucide-react';
import {
  DEFAULT_BACKDROP_CONFIG,
  MAX_BACKDROP_BLUR_PX,
  MAX_BACKDROP_OPACITY,
  MAX_CARD_OPACITY,
  MIN_BACKDROP_OPACITY,
  MIN_CARD_OPACITY,
  computeBackdropVeil,
  type BackdropConfig,
} from '../lib/backdropConfig';
import { measureCroppedBrightness } from '../lib/backdropVeil';
import {
  INITIAL_CROP,
  MAX_CROP_ZOOM,
  clampCrop,
  cropLayout,
  flipCrop,
  panCrop,
  renderCrop,
  rotateCrop,
  type CropState,
  type Size,
} from '../lib/backgroundCrop';
import { useWorkspaceStore, type ResolvedTheme } from '../stores/workspaceStore';
import { WorkspaceUiOverlay } from './WorkspaceBackdrop';

const FRAME_MAX_WIDTH = 560;
/** Window height taken by everything in the dialog except the frame. */
const DIALOG_CHROME_HEIGHT = 270;
const ARROW_STEPS: Record<string, [number, number]> = {
  ArrowLeft: [20, 0],
  ArrowRight: [-20, 0],
  ArrowUp: [0, 20],
  ArrowDown: [0, -20],
};

/** The frame has the shape of the window, so what is inside it is what the window shows. */
function measureFrame(): Size {
  const aspect = window.innerWidth / window.innerHeight;
  const width = Math.min(
    FRAME_MAX_WIDTH,
    window.innerWidth - 120,
    (window.innerHeight - DIALOG_CHROME_HEIGHT) * aspect
  );
  const safeWidth = Math.max(240, width);
  return { width: Math.round(safeWidth), height: Math.round(safeWidth / aspect) };
}

export interface BackgroundImageDialogProps {
  /** Newly picked file from disk, or null when re-editing the existing saved background. */
  file?: File | null;
  /** Existing background data URL when re-opening the studio to adjust crop or effects. */
  imageUrl?: string | null;
  initialConfig?: BackdropConfig;
  onClose: () => void;
  /** Receives cropped JPEG bytes (when a new file is set or crop changed) and the chosen visual config. */
  onSave: (bytes: Uint8Array | null, config: BackdropConfig) => Promise<void>;
  onError: (message: string) => void;
}

/**
 * Telegram-inspired custom background studio: crop/zoom/rotate/flip a photo while
 * previewing live TokenVane cards, opacity, blur, and dark-mode dimming in real time.
 */
export function BackgroundImageDialog({
  file,
  imageUrl,
  initialConfig = DEFAULT_BACKDROP_CONFIG,
  onClose,
  onSave,
  onError,
}: BackgroundImageDialogProps) {
  const appTheme = useWorkspaceStore((state) => state.resolvedTheme);
  const [frame, setFrame] = useState(measureFrame);
  const [src, setSrc] = useState<string | null>(imageUrl ?? null);
  const [natural, setNatural] = useState<Size | null>(null);
  const [brightness, setBrightness] = useState<number[]>([]);
  const [crop, setCrop] = useState<CropState>(INITIAL_CROP);
  const [draftConfig, setDraftConfig] = useState<BackdropConfig>(() => ({
    ...initialConfig,
    presetId: null,
  }));
  const [showUiPreview, setShowUiPreview] = useState(true);
  const [previewTheme, setPreviewTheme] = useState<ResolvedTheme>(appTheme);
  const [busy, setBusy] = useState(false);
  const imageRef = useRef<HTMLImageElement>(null);
  const frameRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ pointerId: number; x: number; y: number } | null>(null);
  const measuredInitialBrightnessRef = useRef(false);

  useEffect(() => {
    if (file) {
      const url = URL.createObjectURL(file);
      setSrc(url);
      return () => URL.revokeObjectURL(url);
    }
    setSrc(imageUrl ?? null);
    return undefined;
  }, [file, imageUrl]);

  useEffect(() => {
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !busy) onClose();
    };
    document.addEventListener('keydown', handleKey);
    return () => document.removeEventListener('keydown', handleKey);
  }, [busy, onClose]);

  const change = useCallback(
    (update: (crop: CropState) => CropState) => {
      if (natural) {
        setCrop((prev) => clampCrop(update(prev), natural, frame));
      }
    },
    [natural, frame]
  );

  useEffect(() => {
    const onResize = () => {
      const next = measureFrame();
      setFrame(next);
      if (natural) setCrop((prev) => clampCrop(prev, natural, next));
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, [natural]);

  useEffect(() => {
    measuredInitialBrightnessRef.current = false;
  }, [src]);

  useEffect(() => {
    const img = imageRef.current;
    if (!img || !natural) return;
    if (!measuredInitialBrightnessRef.current) {
      measuredInitialBrightnessRef.current = true;
      setBrightness(measureCroppedBrightness(img, crop, frame));
      return;
    }
    const timer = window.setTimeout(() => {
      setBrightness(measureCroppedBrightness(img, crop, frame));
    }, 100);
    return () => window.clearTimeout(timer);
  }, [natural, crop, frame]);
  // Keep the keyboard inside the dialog, and hand it back afterwards.
  useEffect(() => {
    const page = document.getElementById('root');
    const previous = document.activeElement;
    page?.toggleAttribute('inert', true);
    frameRef.current?.focus();
    return () => {
      page?.toggleAttribute('inert', false);
      if (previous instanceof HTMLElement) previous.focus();
    };
  }, []);

  // React attaches wheel listeners as passive, which could not stop the page from zooming.
  useEffect(() => {
    const el = frameRef.current;
    if (!el) return;
    const onWheel = (event: WheelEvent) => {
      event.preventDefault();
      change((prev) => ({ ...prev, zoom: prev.zoom * Math.exp(-event.deltaY * 0.002) }));
    };
    el.addEventListener('wheel', onWheel, { passive: false });
    return () => el.removeEventListener('wheel', onWheel);
  }, [change]);

  const pan = (dx: number, dy: number) => {
    if (natural) {
      setCrop((prev) => panCrop(prev, dx, dy, natural, frame));
    }
  };

  const isCropChanged =
    crop.rotation !== INITIAL_CROP.rotation ||
    crop.flipped !== INITIAL_CROP.flipped ||
    Math.abs(crop.zoom - INITIAL_CROP.zoom) > 0.001 ||
    Math.abs(crop.centerX - INITIAL_CROP.centerX) > 0.0005 ||
    Math.abs(crop.centerY - INITIAL_CROP.centerY) > 0.0005;

  const save = async () => {
    const image = imageRef.current;
    if (!image || !natural) return;
    setBusy(true);
    try {
      const shouldRenderImage = Boolean(file) || isCropChanged;
      let bytes: Uint8Array | null = null;
      if (shouldRenderImage) {
        const fill = getComputedStyle(document.documentElement).getPropertyValue('--bg-canvas');
        bytes = await renderCrop(crop, image, frame, fill.trim() || '#000000');
      }
      await onSave(bytes, { ...draftConfig, presetId: null });
    } catch (err: unknown) {
      onError(err instanceof Error ? err.message : '设置背景图片失败');
      setBusy(false);
    }
  };

  const layout = natural && cropLayout(crop, natural, frame);
  const disabled = !natural || busy;
  const veil = computeBackdropVeil(brightness, previewTheme, draftConfig);
  const blurScale = draftConfig.blurPx > 0 ? 1 + draftConfig.blurPx * 0.005 : 1;
  const previewCanvas = previewTheme === 'light' ? '#f4f5f7' : '#0b0c0e';
  const toolClass =
    'btn-interactive inline-flex items-center gap-1.5 px-2.5 py-1.5 text-[12px] rounded-lg cursor-pointer disabled:opacity-50';
  const toolStyle = { border: '1px solid var(--border-strong)', color: 'var(--text-primary)' };

  return createPortal(
    <div
      className="drawer-backdrop-enter fixed inset-0 z-[75] flex items-center justify-center p-4"
      style={{ backgroundColor: 'rgba(0, 0, 0, 0.52)' }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="调整背景图片"
        className="liquid-popover dialog-panel-enter flex flex-col max-h-[92vh] max-w-[92vw]"
      >
        <div
          className="flex items-center justify-between gap-3 px-4 py-2.5"
          style={{ borderBottom: '1px solid var(--border-hairline)' }}
        >
          <span className="text-[13px] font-semibold">自定义背景与预览</span>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              aria-pressed={showUiPreview}
              onClick={() => setShowUiPreview((prev) => !prev)}
              className="btn-interactive inline-flex items-center gap-1 px-2 py-1 text-[11.5px] rounded-md cursor-pointer"
              style={{
                backgroundColor: showUiPreview ? 'var(--accent-tonal-bg)' : 'var(--bg-input)',
                border: showUiPreview
                  ? '1px solid var(--accent-primary)'
                  : '1px solid var(--border-subtle)',
                color: showUiPreview ? 'var(--accent-tonal-text)' : 'var(--text-secondary)',
              }}
            >
              {showUiPreview ? <Eye className="w-3 h-3" /> : <EyeOff className="w-3 h-3" />}
              <span>界面预览</span>
            </button>
            <div
              className="inline-flex rounded-md p-0.5"
              style={{
                backgroundColor: 'var(--bg-input)',
                border: '1px solid var(--border-subtle)',
              }}
            >
              <button
                type="button"
                aria-label="深色预览"
                aria-pressed={previewTheme === 'dark'}
                onClick={() => setPreviewTheme('dark')}
                className="inline-flex items-center gap-1 px-1.5 py-0.5 text-[11px] rounded cursor-pointer"
                style={{
                  backgroundColor:
                    previewTheme === 'dark' ? 'var(--accent-tonal-bg)' : 'transparent',
                  color:
                    previewTheme === 'dark' ? 'var(--accent-tonal-text)' : 'var(--text-muted)',
                }}
              >
                <Moon className="w-3 h-3" />
                <span>深色</span>
              </button>
              <button
                type="button"
                aria-label="浅色预览"
                aria-pressed={previewTheme === 'light'}
                onClick={() => setPreviewTheme('light')}
                className="inline-flex items-center gap-1 px-1.5 py-0.5 text-[11px] rounded cursor-pointer"
                style={{
                  backgroundColor:
                    previewTheme === 'light' ? 'var(--accent-tonal-bg)' : 'transparent',
                  color:
                    previewTheme === 'light' ? 'var(--accent-tonal-text)' : 'var(--text-muted)',
                }}
              >
                <Sun className="w-3 h-3" />
                <span>浅色</span>
              </button>
            </div>
            <button
              type="button"
              aria-label="关闭"
              disabled={busy}
              onClick={onClose}
              className="btn-interactive p-1 rounded-md cursor-pointer"
              style={{ color: 'var(--text-muted)' }}
            >
              <X className="w-3.5 h-3.5" />
            </button>
          </div>
        </div>

        <div className="px-4 pt-3.5 pb-3 space-y-3 overflow-y-auto">
          <div className="flex justify-center">
            <div
              ref={frameRef}
              role="group"
              aria-label="裁剪范围，拖动或用方向键移动图片"
              tabIndex={0}
              className="crop-frame"
              style={{ ...frame, backgroundColor: previewCanvas }}
              onPointerDown={(event) => {
                if (event.button !== 0 || disabled) return;
                event.currentTarget.setPointerCapture?.(event.pointerId);
                dragRef.current = { pointerId: event.pointerId, x: event.clientX, y: event.clientY };
              }}
              onPointerMove={(event) => {
                const drag = dragRef.current;
                if (!drag || drag.pointerId !== event.pointerId) return;
                pan(event.clientX - drag.x, event.clientY - drag.y);
                drag.x = event.clientX;
                drag.y = event.clientY;
              }}
              onPointerUp={() => {
                dragRef.current = null;
              }}
              onPointerCancel={() => {
                dragRef.current = null;
              }}
              onKeyDown={(event) => {
                const step = ARROW_STEPS[event.key];
                if (!step || disabled) return;
                event.preventDefault();
                pan(step[0], step[1]);
              }}
            >
              {src && (
                <div
                  className="pointer-events-none absolute inset-0"
                  style={{
                    filter:
                      draftConfig.blurPx > 0 ? `blur(${draftConfig.blurPx}px)` : undefined,
                    transform: blurScale > 1 ? `scale(${blurScale.toFixed(3)})` : undefined,
                  }}
                >
                  <img
                    ref={imageRef}
                    src={src}
                    alt=""
                    draggable={false}
                    onLoad={(event) => {
                      const el = event.currentTarget;
                      const { naturalWidth, naturalHeight } = el;
                      if (naturalWidth > 0 && naturalHeight > 0) {
                        setNatural({ width: naturalWidth, height: naturalHeight });
                      }
                    }}
                    onError={() => {
                      onError('无法读取这张图片');
                      onClose();
                    }}
                    style={
                      natural && layout
                        ? {
                            position: 'absolute',
                            top: '50%',
                            left: '50%',
                            maxWidth: 'none',
                            width: natural.width * layout.scale,
                            height: natural.height * layout.scale,
                            transform: `translate(-50%, -50%) translate(${layout.offsetX}px, ${layout.offsetY}px) scaleX(${crop.flipped ? -1 : 1}) rotate(${crop.rotation}deg)`,
                          }
                        : { visibility: 'hidden' }
                    }
                  />
                </div>
              )}
              <div
                aria-hidden="true"
                className="pointer-events-none absolute inset-0"
                style={{ backgroundColor: previewCanvas, opacity: veil }}
              />
              {showUiPreview && (
                <WorkspaceUiOverlay
                  theme={previewTheme}
                  cardOpacity={draftConfig.cardOpacity}
                />
              )}
            </div>
          </div>

          {/* Crop controls */}
          <div className="flex flex-wrap items-center gap-2">
            <label
              className="flex flex-1 min-w-[160px] items-center gap-2.5 text-[12px]"
              style={{ color: 'var(--text-secondary)' }}
            >
              <span>缩放</span>
              <input
                type="range"
                min={1}
                max={MAX_CROP_ZOOM}
                step={0.01}
                value={crop.zoom}
                disabled={disabled}
                onChange={(event) => {
                  const zoom = Number(event.target.value);
                  change((prev) => ({ ...prev, zoom }));
                }}
                className="flex-1 min-w-0 cursor-pointer accent-[var(--accent-primary)]"
              />
            </label>
            <button
              type="button"
              disabled={disabled}
              onClick={() => change(rotateCrop)}
              className={toolClass}
              style={toolStyle}
            >
              <RotateCw className="w-3.5 h-3.5" />
              <span>旋转</span>
            </button>
            <button
              type="button"
              disabled={disabled}
              onClick={() => change(flipCrop)}
              className={toolClass}
              style={toolStyle}
            >
              <FlipHorizontal2 className="w-3.5 h-3.5" />
              <span>翻转</span>
            </button>
            <button
              type="button"
              disabled={disabled}
              onClick={() => change(() => INITIAL_CROP)}
              className={toolClass}
              style={toolStyle}
            >
              <RotateCcw className="w-3.5 h-3.5" />
              <span>重置</span>
            </button>
          </div>

          {/* Telegram-style visual adjustment sliders */}
          <div
            className="grid grid-cols-1 sm:grid-cols-2 gap-x-4 gap-y-2.5 pt-2.5 text-[12px]"
            style={{ borderTop: '1px solid var(--border-hairline)' }}
          >
            <label className="space-y-1 block">
              <div className="flex items-center justify-between">
                <span style={{ color: 'var(--text-secondary)' }}>背景可见度</span>
                <span className="font-mono tabular-nums" style={{ color: 'var(--text-primary)' }}>
                  {Math.round(draftConfig.opacity * 100)}%
                </span>
              </div>
              <input
                type="range"
                aria-label="预览背景可见度"
                min={MIN_BACKDROP_OPACITY}
                max={MAX_BACKDROP_OPACITY}
                step={0.01}
                value={draftConfig.opacity}
                disabled={disabled}
                onChange={(event) =>
                  setDraftConfig((prev) => ({ ...prev, opacity: Number(event.target.value) }))
                }
                className="w-full cursor-pointer accent-[var(--accent-primary)]"
              />
            </label>

            <label className="space-y-1 block">
              <div className="flex items-center justify-between">
                <span style={{ color: 'var(--text-secondary)' }}>背景模糊</span>
                <span className="font-mono tabular-nums" style={{ color: 'var(--text-primary)' }}>
                  {draftConfig.blurPx === 0 ? '关闭' : `${draftConfig.blurPx}px`}
                </span>
              </div>
              <input
                type="range"
                aria-label="预览背景模糊"
                min={0}
                max={MAX_BACKDROP_BLUR_PX}
                step={1}
                value={draftConfig.blurPx}
                disabled={disabled}
                onChange={(event) =>
                  setDraftConfig((prev) => ({ ...prev, blurPx: Number(event.target.value) }))
                }
                className="w-full cursor-pointer accent-[var(--accent-primary)]"
              />
            </label>

            <label className="space-y-1 block">
              <div className="flex items-center justify-between">
                <span style={{ color: 'var(--text-secondary)' }}>卡片不透明度</span>
                <span className="font-mono tabular-nums" style={{ color: 'var(--text-primary)' }}>
                  {Math.round(draftConfig.cardOpacity * 100)}%
                </span>
              </div>
              <input
                type="range"
                aria-label="预览卡片不透明度"
                min={MIN_CARD_OPACITY}
                max={MAX_CARD_OPACITY}
                step={0.01}
                value={draftConfig.cardOpacity}
                disabled={disabled}
                onChange={(event) =>
                  setDraftConfig((prev) => ({ ...prev, cardOpacity: Number(event.target.value) }))
                }
                className="w-full cursor-pointer accent-[var(--accent-primary)]"
              />
            </label>

            <div className="flex items-center justify-between self-end pb-1">
              <label className="toggle-row">
                <input
                  type="checkbox"
                  className="switch"
                  aria-label="深色模式自动调暗"
                  checked={draftConfig.dimInDark}
                  disabled={disabled}
                  onChange={(event) =>
                    setDraftConfig((prev) => ({ ...prev, dimInDark: event.target.checked }))
                  }
                />
                <span>深色模式调暗</span>
              </label>
              <button
                type="button"
                disabled={disabled}
                onClick={() =>
                  setDraftConfig((prev) => ({
                    ...prev,
                    opacity: DEFAULT_BACKDROP_CONFIG.opacity,
                    blurPx: DEFAULT_BACKDROP_CONFIG.blurPx,
                    cardOpacity: DEFAULT_BACKDROP_CONFIG.cardOpacity,
                    dimInDark: DEFAULT_BACKDROP_CONFIG.dimInDark,
                  }))
                }
                className="text-[11.5px] cursor-pointer hover:underline disabled:opacity-50"
                style={{ color: 'var(--text-muted)' }}
              >
                重置效果
              </button>
            </div>
          </div>
        </div>

        <div
          className="flex items-center justify-end gap-2 px-4 py-2.5"
          style={{ borderTop: '1px solid var(--border-hairline)' }}
        >
          <button
            type="button"
            disabled={busy}
            onClick={onClose}
            className={toolClass}
            style={toolStyle}
          >
            取消
          </button>
          <button
            type="button"
            disabled={disabled}
            onClick={() => void save()}
            className="btn-primary inline-flex items-center px-3 py-1.5 text-[12px] font-medium rounded-lg cursor-pointer disabled:opacity-50"
            style={{ backgroundColor: 'var(--accent-primary)', color: 'var(--accent-primary-fg)' }}
          >
            {busy ? '保存中…' : '设为背景'}
          </button>
        </div>
      </div>
    </div>,
    document.body
  );
}
