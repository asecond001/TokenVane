const DAY_MS = 86_400_000;

export function parseYmdUtcMs(ymd: string): number | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(ymd);
  if (!match) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const ms = Date.UTC(year, month - 1, day);
  if (!Number.isFinite(ms)) return null;
  const date = new Date(ms);
  if (
    date.getUTCFullYear() !== year ||
    date.getUTCMonth() !== month - 1 ||
    date.getUTCDate() !== day
  ) {
    return null;
  }
  return ms;
}

/** A run of days on the calendar. Weeks count from a fixed Monday, so they stay valid when the calendar moves. */
export interface HeatmapSpan {
  startWeek: number;
  startRow: number;
  endWeek: number;
  endRow: number;
}

/** Monday-based week and weekday of a UTC day; 1970-01-05 was a Monday. */
function weekAndRow(utcMs: number): [week: number, row: number] {
  const days = Math.round(utcMs / DAY_MS) - 4;
  const week = Math.floor(days / 7);
  return [week, days - week * 7];
}

export function heatmapWeek(day: string): number {
  const ms = parseYmdUtcMs(day);
  return ms === null ? 0 : weekAndRow(ms)[0];
}

/** The part of a range the calendar shows; `null` when it shows none of it. */
export function resolveHeatmapSpan(
  startDay: string,
  endDay: string,
  calendarStart: string,
  calendarEnd: string
): HeatmapSpan | null {
  const [start, end, first, last] = [startDay, endDay, calendarStart, calendarEnd].map(parseYmdUtcMs);
  if (start === null || end === null || first === null || last === null) return null;
  const from = Math.max(start, first);
  const to = Math.min(end, last);
  if (from > to) return null;
  const [startWeek, startRow] = weekAndRow(from);
  const [endWeek, endRow] = weekAndRow(to);
  return { startWeek, startRow, endWeek, endRow };
}

type Point = readonly [x: number, y: number];

/**
 * Outline of a span in weeks and weekdays, clockwise from the first day. Every span has the same
 * eight corners (some coincide), so any outline can turn into any other corner by corner.
 */
export function spanCorners({ startWeek, startRow, endWeek, endRow }: HeatmapSpan): Point[] {
  const oneWeek = startWeek === endWeek;
  const top = oneWeek ? startRow : 0;
  const bottom = oneWeek ? endRow + 1 : 7;
  return [
    [startWeek, startRow],
    [startWeek + 1, startRow],
    [startWeek + 1, top],
    [endWeek + 1, top],
    [endWeek + 1, endRow + 1],
    [endWeek, endRow + 1],
    [endWeek, bottom],
    [startWeek, bottom],
  ];
}

export function mixCorners(from: Point[], to: Point[], t: number): Point[] {
  return to.map(([x, y], i) => [from[i][0] + (x - from[i][0]) * t, from[i][1] + (y - from[i][1]) * t]);
}

function roundedLoop(points: Point[], radius: number): string {
  const loop = points.filter((p, i) => {
    const prev = points[(i + points.length - 1) % points.length];
    return Math.hypot(p[0] - prev[0], p[1] - prev[1]) > 0.01;
  });
  const parts = loop.map((p, i) => {
    const prev = loop[(i + loop.length - 1) % loop.length];
    const next = loop[(i + 1) % loop.length];
    const inLength = Math.hypot(p[0] - prev[0], p[1] - prev[1]);
    const outLength = Math.hypot(next[0] - p[0], next[1] - p[1]);
    const r = Math.min(radius, inLength / 2, outLength / 2);
    const at = (q: Point, length: number) =>
      `${(p[0] + ((q[0] - p[0]) * r) / length).toFixed(2)} ${(p[1] + ((q[1] - p[1]) * r) / length).toFixed(2)}`;
    return `${i === 0 ? 'M' : 'L'}${at(prev, inLength)}Q${p[0].toFixed(2)} ${p[1].toFixed(2)} ${at(next, outLength)}`;
  });
  return parts.length > 0 ? `${parts.join('')}Z` : '';
}

export interface HeatmapGeometry {
  originWeek: number;
  left: number;
  top: number;
  cellSize: number;
}

const clamp01 = (value: number) => Math.min(1, Math.max(0, value));

export interface OutlineLayer {
  path: string;
  opacity: number;
}

/**
 * SVG paths of an outline, whether settled or halfway between two spans. Two neighbouring weeks that
 * have days between them are two separate boxes; the closer an outline gets to that, the more the
 * boxes replace the single loop, so the bridge between them fades instead of vanishing at the end.
 * Weeks that touch at a corner, as in most 7-day ranges, stay one loop that narrows to a point.
 */
export function outlineLayers(
  corners: Point[],
  { originWeek, left, top, cellSize }: HeatmapGeometry
): [joined: OutlineLayer, split: OutlineLayer] {
  const bridgeWidth = corners[5][0] - corners[1][0];
  const bridgeLength = corners[1][1] - corners[5][1];
  const split = (1 - clamp01(bridgeWidth)) * clamp01(bridgeLength * 2);
  const p = corners.map(([week, row]): Point => [left + (week - originWeek) * cellSize, top + row * cellSize]);
  const radius = Math.min(4, cellSize / 4);
  // One of the two is always fully opaque, so the shared edges never dim.
  return [
    { path: split < 1 ? roundedLoop(p, radius) : '', opacity: clamp01(2 - 2 * split) },
    {
      path:
        split > 0
          ? roundedLoop([p[0], p[1], [p[1][0], p[6][1]], p[7]], radius) +
            roundedLoop([[p[5][0], p[2][1]], p[3], p[4], p[5]], radius)
          : '',
      opacity: clamp01(2 * split),
    },
  ];
}
