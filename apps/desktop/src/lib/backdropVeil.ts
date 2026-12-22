import { cropLayout, type CropState, type Size } from './backgroundCrop';
import type { ResolvedTheme } from '../stores/workspaceStore';

const SAMPLE_WIDTH = 24;
const SAMPLE_HEIGHT = 16;
/** Enough for any picture; used when the picture cannot be measured. */
const STRONGEST_VEIL = 0.85;
const LIGHTEST_VEIL = 0.35;
/** Share of the picture that may be brighter (dark theme) or darker (light theme) than the limit. */
const TOLERATED_SHARE = 0.05;
/** Samples behind the sidebar and the title bar, whose text has no sheet or card under it. */
const BARE_COLUMNS = 5;
const BARE_ROWS = 1;

/** Canvas brightness, and how far from it the background may get before text is hard to read. */
const TARGETS: Record<ResolvedTheme, { canvas: number; limit: number }> = {
  dark: { canvas: 16, limit: 52 },
  light: { canvas: 245, limit: 204 },
};

let sharedSampleCtx: CanvasRenderingContext2D | null | undefined;

function getSampleContext(): CanvasRenderingContext2D | null {
  if (sharedSampleCtx !== undefined) {
    return sharedSampleCtx;
  }
  if (typeof document === 'undefined') {
    return null;
  }
  const canvas = document.createElement('canvas');
  canvas.width = SAMPLE_WIDTH;
  canvas.height = SAMPLE_HEIGHT;
  const ctx = canvas.getContext('2d', { willReadFrequently: true });
  // Only cache when 2D context is available (avoid caching null in jsdom tests that mock later).
  if (ctx) {
    sharedSampleCtx = ctx;
  }
  return ctx;
}

function readCanvasBrightness(ctx: CanvasRenderingContext2D): number[] {
  const { data } = ctx.getImageData(0, 0, SAMPLE_WIDTH, SAMPLE_HEIGHT);
  const out: number[] = [];
  for (let i = 0; i < data.length; i += 4) {
    out.push(0.2126 * data[i] + 0.7152 * data[i + 1] + 0.0722 * data[i + 2]);
  }
  return out;
}

/** Brightness (0..255) of the picture on a coarse grid, row by row; empty when it cannot be read. */
export function measureBrightness(image: HTMLImageElement): number[] {
  const ctx = getSampleContext();
  if (!ctx) return [];
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, SAMPLE_WIDTH, SAMPLE_HEIGHT);
  ctx.imageSmoothingQuality = 'high';
  ctx.drawImage(image, 0, 0, SAMPLE_WIDTH, SAMPLE_HEIGHT);
  return readCanvasBrightness(ctx);
}

/** Brightness (0..255) of the currently framed crop region so preview dimming matches exported image. */
export function measureCroppedBrightness(
  image: HTMLImageElement,
  crop: CropState,
  frame: Size
): number[] {
  const natural = { width: image.naturalWidth, height: image.naturalHeight };
  if (natural.width <= 0 || natural.height <= 0 || frame.width <= 0 || frame.height <= 0) {
    return [];
  }
  const ctx = getSampleContext();
  if (!ctx) return [];
  const sampleSize = { width: SAMPLE_WIDTH, height: SAMPLE_HEIGHT };
  const layout = cropLayout(crop, natural, sampleSize);
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, SAMPLE_WIDTH, SAMPLE_HEIGHT);
  ctx.imageSmoothingQuality = 'high';
  ctx.translate(SAMPLE_WIDTH / 2 + layout.offsetX, SAMPLE_HEIGHT / 2 + layout.offsetY);
  ctx.scale(crop.flipped ? -1 : 1, 1);
  ctx.rotate((crop.rotation * Math.PI) / 180);
  const width = natural.width * layout.scale;
  const height = natural.height * layout.scale;
  ctx.drawImage(image, -width / 2, -height / 2, width, height);
  return readCanvasBrightness(ctx);
}

/** The thinnest veil of canvas color that keeps text readable over this picture. */
export function veilOpacity(brightness: number[], theme: ResolvedTheme): number {
  if (brightness.length === 0) return STRONGEST_VEIL;
  const { canvas, limit } = TARGETS[theme];
  const sorted = [...brightness].sort((a, b) => (theme === 'dark' ? b - a : a - b));
  const bare = brightness.filter(
    (_, i) => i % SAMPLE_WIDTH < BARE_COLUMNS || i < BARE_ROWS * SAMPLE_WIDTH
  );
  const typical = sorted[Math.floor(sorted.length * TOLERATED_SHARE)];
  const worst =
    theme === 'dark' ? Math.max(typical, ...bare) : Math.min(typical, ...bare);
  const readable = theme === 'dark' ? worst <= limit : worst >= limit;
  const needed = readable ? 0 : (worst - limit) / (worst - canvas);
  return Math.min(STRONGEST_VEIL, Math.max(LIGHTEST_VEIL, needed));
}
