import { useCallback, useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { FlipHorizontal2, RotateCcw, RotateCw, X } from 'lucide-react';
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

const FRAME_MAX_WIDTH = 600;
/** Window height taken by everything in the dialog except the frame. */
const DIALOG_CHROME_HEIGHT = 200;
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
    window.innerWidth - 80,
    (window.innerHeight - DIALOG_CHROME_HEIGHT) * aspect
  );
  return { width: Math.round(width), height: Math.round(width / aspect) };
}

export interface BackgroundImageDialogProps {
  file: File;
  onClose: () => void;
  /** Receives the cropped picture as JPEG. The dialog stays open if this rejects. */
  onSave: (bytes: Uint8Array) => Promise<void>;
  onError: (message: string) => void;
}

/** Crop, zoom, turn and mirror a picture before it becomes the window background. */
export function BackgroundImageDialog({
  file,
  onClose,
  onSave,
  onError,
}: BackgroundImageDialogProps) {
  const [frame, setFrame] = useState(measureFrame);
  const [src, setSrc] = useState<string | null>(null);
  const [natural, setNatural] = useState<Size | null>(null);
  const [crop, setCrop] = useState<CropState>(INITIAL_CROP);
  const [busy, setBusy] = useState(false);
  const imageRef = useRef<HTMLImageElement>(null);
  const frameRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ pointerId: number; x: number; y: number } | null>(null);

  useEffect(() => {
    const url = URL.createObjectURL(file);
    setSrc(url);
    return () => URL.revokeObjectURL(url);
  }, [file]);

  useEffect(() => {
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !busy) onClose();
    };
    document.addEventListener('keydown', handleKey);
    return () => document.removeEventListener('keydown', handleKey);
  }, [busy, onClose]);

  const change = useCallback(
    (update: (crop: CropState) => CropState) => {
      if (natural) setCrop((prev) => clampCrop(update(prev), natural, frame));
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
    if (natural) setCrop((prev) => panCrop(prev, dx, dy, natural, frame));
  };

  const save = async () => {
    const image = imageRef.current;
    if (!image || !natural) return;
    setBusy(true);
    try {
      const fill = getComputedStyle(document.documentElement).getPropertyValue('--bg-canvas');
      await onSave(await renderCrop(crop, image, frame, fill.trim() || '#000000'));
    } catch (err: unknown) {
      onError(err instanceof Error ? err.message : '设置背景图片失败');
      setBusy(false);
    }
  };

  const layout = natural && cropLayout(crop, natural, frame);
  const disabled = !natural || busy;
  const toolClass =
    'btn-interactive inline-flex items-center gap-1.5 px-2.5 py-1.5 text-[12px] rounded-lg cursor-pointer disabled:opacity-50';
  const toolStyle = { border: '1px solid var(--border-strong)', color: 'var(--text-primary)' };

  return createPortal(
    <div
      className="drawer-backdrop-enter fixed inset-0 z-[75] flex items-center justify-center p-4"
      style={{ backgroundColor: 'rgba(0, 0, 0, 0.45)' }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="调整背景图片"
        className="liquid-popover dialog-panel-enter flex flex-col"
      >
        <div
          className="flex items-center justify-between px-4 py-2.5"
          style={{ borderBottom: '1px solid var(--border-hairline)' }}
        >
          <span className="text-[13px] font-semibold">调整背景图片</span>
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

        <div className="px-4 pt-4 pb-3 space-y-3">
          <div
            ref={frameRef}
            role="group"
            aria-label="裁剪范围，拖动或用方向键移动图片"
            tabIndex={0}
            className="crop-frame"
            style={frame}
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
              <img
                ref={imageRef}
                src={src}
                alt=""
                draggable={false}
                onLoad={(event) => {
                  const { naturalWidth, naturalHeight } = event.currentTarget;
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
                        width: natural.width * layout.scale,
                        height: natural.height * layout.scale,
                        transform: `translate(-50%, -50%) translate(${layout.offsetX}px, ${layout.offsetY}px) scaleX(${crop.flipped ? -1 : 1}) rotate(${crop.rotation}deg)`,
                      }
                    : { visibility: 'hidden' }
                }
              />
            )}
          </div>

          <div className="flex items-center gap-2">
            <label
              className="flex flex-1 items-center gap-2.5 text-[12px]"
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
                className="flex-1 min-w-0 cursor-pointer"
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
