import { useLayoutEffect, useRef } from 'react';
import {
  heatmapWeek,
  mixCorners,
  outlinePath,
  spanCorners,
  type HeatmapGeometry,
  type HeatmapSpan,
} from '../lib/heatmapRange';

const DURATION_MS = 420;

export interface HeatmapRangeOutlineProps {
  span: HeatmapSpan | null;
  /** First day of the calendar below. */
  originDay: string;
  left: number;
  top: number;
  cellSize: number;
}

/** Outlines the selected days on the heatmap and reshapes the outline when the range changes. */
export function HeatmapRangeOutline({ span, originDay, left, top, cellSize }: HeatmapRangeOutlineProps) {
  const pathRef = useRef<SVGPathElement | null>(null);
  const cornersRef = useRef<ReturnType<typeof spanCorners> | null>(null);
  const geometryRef = useRef<HeatmapGeometry | null>(null);

  // Declared first: resizing redraws the outline as it is, even halfway through a change.
  useLayoutEffect(() => {
    geometryRef.current = { originWeek: heatmapWeek(originDay), left, top, cellSize };
    if (cornersRef.current) {
      pathRef.current?.setAttribute('d', outlinePath(cornersRef.current, geometryRef.current));
    }
  }, [originDay, left, top, cellSize]);

  useLayoutEffect(() => {
    if (!span) {
      cornersRef.current = null;
      return;
    }
    const draw = (corners: ReturnType<typeof spanCorners>) => {
      cornersRef.current = corners;
      if (geometryRef.current) pathRef.current?.setAttribute('d', outlinePath(corners, geometryRef.current));
    };
    const from = cornersRef.current;
    const to = spanCorners(span);
    if (!from || window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) {
      draw(to);
      return;
    }
    let frame = 0;
    let startedAt: number | null = null;
    const step = (now: number) => {
      startedAt ??= now;
      const t = Math.min(1, (now - startedAt) / DURATION_MS);
      draw(t < 1 ? mixCorners(from, to, 1 - (1 - t) ** 4) : to);
      if (t < 1) frame = requestAnimationFrame(step);
    };
    frame = requestAnimationFrame(step);
    return () => cancelAnimationFrame(frame);
  }, [span]);

  return (
    <svg
      aria-hidden="true"
      data-testid="heatmap-range-outline"
      data-visible={span !== null}
      className="absolute inset-0 h-full w-full overflow-visible pointer-events-none"
      style={{ opacity: span ? 1 : 0, transition: 'opacity 180ms ease-out' }}
    >
      <path
        ref={pathRef}
        fill="none"
        stroke="var(--text-primary)"
        strokeWidth={1.5}
        strokeLinejoin="round"
      />
    </svg>
  );
}
