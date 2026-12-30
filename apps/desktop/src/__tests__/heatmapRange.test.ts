import { describe, expect, it } from 'vitest';
import { mixCorners, outlineLayers, resolveHeatmapSpan, spanCorners, heatmapWeek } from '../lib/heatmapRange';

const FIRST = '2025-12-31';
const LAST = '2026-12-30';
const origin = heatmapWeek(FIRST);
const span = (from: string, to: string) => resolveHeatmapSpan(from, to, FIRST, LAST);
const loops = (path: string) => path.split('Z').filter(Boolean).length;
const geometry = { originWeek: origin, left: 0, top: 0, cellSize: 20 };

describe('heatmap range outline', () => {
  it('maps days to Monday-based weeks and clips to the calendar', () => {
    expect(span('2026-12-24', '2026-12-30')).toEqual({
      startWeek: origin + 51,
      startRow: 3,
      endWeek: origin + 52,
      endRow: 2,
    });
    expect(span('2020-01-01', '2027-02-01')).toEqual({
      startWeek: origin,
      startRow: 2,
      endWeek: origin + 52,
      endRow: 2,
    });
    expect(span('2024-01-01', '2024-02-01')).toBeNull();
    expect(span('bad', '2026-02-01')).toBeNull();
  });

  it('draws one outline, or two when days lie between neighbouring weeks', () => {
    const path = (from: string, to: string) => {
      const visible = outlineLayers(spanCorners(span(from, to)!), geometry).filter((l) => l.opacity > 0);
      expect(visible).toHaveLength(1);
      return visible[0].path;
    };
    expect(loops(path('2026-12-30', '2026-12-30'))).toBe(1);
    expect(loops(path('2026-12-01', '2026-12-30'))).toBe(1);
    expect(loops(path('2026-12-21', '2026-12-27'))).toBe(1);
    // Thursday to Wednesday: both halves meet in one point.
    expect(loops(path('2026-12-24', '2026-12-30'))).toBe(1);
    expect(loops(path('2026-10-10', '2026-10-13'))).toBe(2);
  });

  it('stays drawable at every point between two ranges', () => {
    const spans = [
      span('2026-12-30', '2026-12-30')!,
      span('2026-12-24', '2026-12-30')!,
      span('2026-10-10', '2026-10-13')!,
      span('2026-08-05', '2026-08-22')!,
      span(FIRST, LAST)!,
    ].map(spanCorners);
    for (const from of spans) {
      for (const to of spans) {
        expect(mixCorners(from, to, 1)).toEqual(to);
        for (let t = 0; t <= 1; t += 0.05) {
          const layers = outlineLayers(mixCorners(from, to, t), geometry);
          expect(Math.max(...layers.map((l) => l.opacity))).toBe(1);
          for (const l of layers) if (l.opacity > 0) expect(l.path).toMatch(/^M[^a-z]+Z$/);
        }
      }
    }
  });

  it('fades the bridge between two separating weeks instead of dropping it at the end', () => {
    const from = spanCorners(span('2026-12-01', '2026-12-30')!);
    const to = spanCorners(span('2026-10-10', '2026-10-13')!);
    let previous = 1;
    for (let t = 0; t <= 1.0001; t += 0.01) {
      const { opacity } = outlineLayers(mixCorners(from, to, Math.min(1, t)), geometry)[0];
      expect(previous - opacity).toBeLessThan(0.12);
      previous = opacity;
    }
    expect(previous).toBe(0);
  });
});
