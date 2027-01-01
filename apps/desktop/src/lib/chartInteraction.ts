import type { EChartsOption } from 'echarts';
import { CHART_FONT_FAMILY } from './chartTheme';

/**
 * Hover & typography defaults shared by every chart:
 * - `textStyle.fontFamily`: concrete font stack so macOS WKWebView measures and paints identically.
 * - `stateAnimation` off: ECharts otherwise cross-fades highlighted / blurred elements for 300 ms
 *   on every step of the pointer, repainting the whole Retina canvas on each of those frames.
 * - tooltip `transitionDuration` 0: a non-zero value also limits position updates to 20 per second
 *   and eases each one over 0.4 s, so the tooltip trails the cursor. Only the fade is kept.
 */
export function withHoverDefaults(option: EChartsOption): EChartsOption {
  const { tooltip, textStyle } = option;
  return {
    stateAnimation: { duration: 0 },
    ...option,
    textStyle: {
      fontFamily: CHART_FONT_FAMILY,
      ...(textStyle && !Array.isArray(textStyle) ? textStyle : {}),
    },
    ...(tooltip && !Array.isArray(tooltip)
      ? {
          tooltip: {
            transitionDuration: 0,
            extraCssText: 'transition:opacity 0.12s ease-out,visibility 0.12s ease-out;',
            ...tooltip,
          },
        }
      : {}),
  };
}

/**
 * Deliver at most one `mousemove` per animation frame (the latest) to the chart canvas inside
 * `container`. WebKit can dispatch many moves per frame for high-polling-rate mice, and ECharts
 * hit-tests every element and rebuilds the tooltip for each of them.
 *
 * `onDelivered` runs right after a move was delivered, still inside the frame, so the chart can
 * paint immediately instead of one frame later. Returns a disposer.
 */
export function coalesceMouseMoves(container: HTMLElement, onDelivered: () => void): () => void {
  let pending: MouseEvent | null = null;
  let frameId: number | null = null;
  let delivering = false;

  const drop = () => {
    pending = null;
    if (frameId !== null) {
      cancelAnimationFrame(frameId);
      frameId = null;
    }
  };

  const deliver = () => {
    const event = pending;
    drop();
    if (!event?.target) return;
    delivering = true;
    try {
      event.target.dispatchEvent(new MouseEvent('mousemove', event));
    } finally {
      delivering = false;
    }
    onDelivered();
  };

  const onMouseMove = (event: MouseEvent) => {
    if (delivering) return;
    // Tooltip content and drags (pointer capture) keep their native event stream.
    if (!(event.target instanceof HTMLCanvasElement) || event.buttons !== 0) {
      drop();
      return;
    }
    event.stopPropagation();
    pending = event;
    frameId ??= requestAnimationFrame(deliver);
  };

  // A press must see the hover state of the latest position; a leave must not be undone by a
  // move that happened before it.
  container.addEventListener('mousemove', onMouseMove, true);
  container.addEventListener('mousedown', deliver, true);
  container.addEventListener('mouseleave', drop);

  return () => {
    drop();
    container.removeEventListener('mousemove', onMouseMove, true);
    container.removeEventListener('mousedown', deliver, true);
    container.removeEventListener('mouseleave', drop);
  };
}
