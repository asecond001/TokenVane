import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_FLOATING_MODULES,
  FLOATING_LAYOUT,
  computeFloatingDimensions,
  computeFloatingLayout,
  loadFloatingConfig,
  quotaNaturalHeight,
  saveFloatingConfig,
  type FloatingLayout,
} from '../lib/floatingConfig';

const panelIds = (layout: FloatingLayout) => layout.rows.map((row) => row.panels);

describe('computeFloatingLayout', () => {
  const modules = [...DEFAULT_FLOATING_MODULES];

  it('drops trailing stats and every panel in a short window instead of squashing them', () => {
    const layout = computeFloatingLayout(modules, 320, 140);
    expect(layout.stats).toEqual(['tokens', 'cost', 'speed']);
    expect(layout.rows).toEqual([]);
  });

  it('shows every quota completely before admitting extra stats or active sessions', () => {
    // 3 groups, 5 windows -> full quota list needs 26 + 3*24 + 5*20 = 198px.
    const fiveQuotas = { groups: 3, windows: 5 };
    const fullQuotaHeight = quotaNaturalHeight(fiveQuotas);
    expect(fullQuotaHeight).toBe(198);

    // Default compact-expanded size: only first stat row + quotas taking all remaining space.
    const small = computeFloatingLayout(modules, 304, 248, fiveQuotas);
    expect(small.stats).toEqual(['tokens', 'cost', 'speed']);
    expect(small.rows).toEqual([{ panels: ['quotas'], height: 248 - 28 - 26 - 56 }]);

    // Wide-but-short window with many quotas must never clip quotas to squeeze in sessions.
    const wideShort = computeFloatingLayout(modules, 412, 294, { groups: 4, windows: 8 });
    expect(wideShort.stats).toEqual(['tokens', 'cost', 'speed', 'requests']);
    expect(panelIds(wideShort)).toEqual([['quotas']]);

    // Reported screenshot size (~306x426 with 3 groups, 5 windows): all 5 quotas fit without
    // scrolling, and sessions stay hidden until the user drags the window taller.
    const screenshotFormula = computeFloatingLayout(modules, 306, 426, fiveQuotas);
    expect(panelIds(screenshotFormula)).toEqual([['quotas']]);
    expect(screenshotFormula.rows[0].height).toBeGreaterThanOrEqual(fullQuotaHeight);

    // Dragging the window taller past full quotas + sessions threshold (448px) admits sessions.
    expect(panelIds(computeFloatingLayout(modules, 306, 447, fiveQuotas))).toEqual([['quotas']]);
    const taller = computeFloatingLayout(modules, 306, 448, fiveQuotas);
    expect(panelIds(taller)).toEqual([['quotas'], ['sessions']]);
    expect(taller.rows[0].height).toBe(fullQuotaHeight);

    // Dragging even taller then admits the pulse panel.
    const tallest = computeFloatingLayout(modules, 306, 510, fiveQuotas);
    expect(panelIds(tallest)).toEqual([['quotas'], ['sessions'], ['pulse']]);
    expect(tallest.rows[0].height).toBe(fullQuotaHeight);

    // One quota is worth more than a session when there is room for only one of them.
    for (const height of [172, 185, 202, 203]) {
      expect(panelIds(computeFloatingLayout(modules, 304, height, fiveQuotas))).toEqual([['quotas']]);
    }

    // Never skip quotas for a shorter panel (pulse = 55px) right below quotaMin (56px).
    // At 304x161 (tight): available = 111, 1 stat row = 56 -> spare = 55 (< 56).
    const pulseOrder = ['tokens', 'quotas', 'pulse', 'sessions'] as const;
    expect(panelIds(computeFloatingLayout(pulseOrder, 304, 161, fiveQuotas))).toEqual([]);
    expect(panelIds(computeFloatingLayout(pulseOrder, 304, 162, fiveQuotas))).toEqual([['quotas']]);

    // Also when the user put quotas last in their module list.
    const last = computeFloatingLayout(['tokens', 'sessions', 'pulse', 'quotas'], 304, 260, fiveQuotas);
    expect(panelIds(last)).toEqual([['quotas']]);
  });

  it('respects measured naturalHeight from the DOM so real WKWebView/CJK heights never leak sessions early', () => {
    // WKWebView measured height for 3 groups / 5 windows is 189px.
    const measured = { groups: 3, windows: 5, naturalHeight: 189 };
    // At 306x426: available = 372, 2 stat rows = 100 -> 272 left; 272 - 189 = 83 < 96 (sessions).
    const atScreenshot = computeFloatingLayout(modules, 306, 426, measured);
    expect(panelIds(atScreenshot)).toEqual([['quotas']]);
    expect(atScreenshot.rows[0].height).toBeGreaterThanOrEqual(189);

    // Still hidden at 438px (spare = 95), appears at 439px (spare = 96).
    expect(panelIds(computeFloatingLayout(modules, 306, 438, measured))).toEqual([['quotas']]);
    const afterThreshold = computeFloatingLayout(modules, 306, 439, measured);
    expect(panelIds(afterThreshold)).toEqual([['quotas'], ['sessions']]);
    expect(afterThreshold.rows[0].height).toBe(189);
  });

  it('shows every quota without scrolling before the other panels grow', () => {
    const layout = computeFloatingLayout(modules, 900, 700, { groups: 3, windows: 7 });
    expect(layout.stats).toHaveLength(4);
    expect(panelIds(layout)).toEqual([['quotas'], ['sessions', 'pulse', 'providers']]);
    const expectedQuota =
      FLOATING_LAYOUT.quotaChrome + 3 * FLOATING_LAYOUT.quotaGroup + 7 * FLOATING_LAYOUT.quotaWindow;
    expect(layout.rows[0].height).toBe(expectedQuota);
    expect(layout.rows[0].height + layout.rows[1].height).toBe(
      700 - FLOATING_LAYOUT.header - FLOATING_LAYOUT.padding - (FLOATING_LAYOUT.statStripPadding + FLOATING_LAYOUT.statRow)
    );
  });

  it('keeps the user module order when trimming', () => {
    const layout = computeFloatingLayout(['pulse', 'tokens', 'sessions'], 304, 190);
    expect(layout.stats).toEqual(['tokens']);
    expect(panelIds(layout)).toEqual([['pulse']]);
  });

  it('suggests a window size that shows every enabled module', () => {
    const config = { modules, opacity: 1, compact: false };
    const quota = { groups: 3, windows: 5 };
    const { width, height } = computeFloatingDimensions(config, 304, quota);
    const layout = computeFloatingLayout(modules, width, height, quota);
    expect(layout.stats).toHaveLength(4);
    expect(panelIds(layout).flat()).toEqual(['quotas', 'sessions', 'pulse', 'providers']);
  });
});

describe('saved floating config', () => {
  const KEY = 'tokenvane.floating_config.v1';
  const store = (config: object) => window.localStorage.setItem(KEY, JSON.stringify(config));
  afterEach(() => window.localStorage.removeItem(KEY));

  it('moves quotas in front of the other panels once', () => {
    store({ modules: ['cost', 'sessions', 'tokens', 'quotas', 'pulse'], opacity: 0.7, compact: true });
    const moved = ['cost', 'quotas', 'sessions', 'tokens', 'pulse'];
    expect(loadFloatingConfig()).toEqual({ modules: moved, opacity: 0.7, compact: true });

    const own = ['cost', 'sessions', 'quotas'] as const;
    saveFloatingConfig({ modules: [...own] });
    expect(loadFloatingConfig().modules).toEqual(own);
  });

  it('leaves quotas off when the user turned them off', () => {
    store({ modules: ['tokens', 'sessions'] });
    expect(loadFloatingConfig().modules).toEqual(['tokens', 'sessions']);
  });
});
