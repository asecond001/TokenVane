import { describe, expect, it } from 'vitest';
import { mixCorners, outlinePath, resolveHeatmapSpan, spanCorners, heatmapWeek } from '../lib/heatmapRange';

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

  it('draws one outline, or two when neighbouring weeks share no weekday', () => {
    const path = (from: string, to: string) => outlinePath(spanCorners(span(from, to)!), geometry);
    expect(loops(path('2026-12-30', '2026-12-30'))).toBe(1);
    expect(loops(path('2026-12-01', '2026-12-30'))).toBe(1);
    expect(loops(path('2026-12-21', '2026-12-27'))).toBe(1);
    expect(loops(path('2026-12-24', '2026-12-30'))).toBe(2);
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
          expect(outlinePath(mixCorners(from, to, t), geometry)).toMatch(/^M[^a-z]+Z$/);
        }
      }
    }
  });
});
