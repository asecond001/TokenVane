import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_FLOATING_MODULES,
  computeFloatingDimensions,
  computeFloatingLayout,
  loadFloatingConfig,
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

  it('gives the quotas their room before further stats and panels', () => {
    const small = computeFloatingLayout(modules, 304, 248);
    expect(small.stats).toEqual(['tokens', 'cost', 'speed']);
    expect(small.rows).toEqual([{ panels: ['quotas'], height: 132 }]);

    // The size in the reported screenshot.
    const wide = computeFloatingLayout(modules, 412, 294, { groups: 4, windows: 8 });
    expect(wide.stats).toEqual(['tokens', 'cost', 'speed', 'requests']);
    expect(panelIds(wide)).toEqual([['quotas'], ['sessions']]);

    // One quota is worth more than a session when there is room for one of them.
    for (const height of [172, 185, 202, 203]) {
      expect(panelIds(computeFloatingLayout(modules, 304, height))).toEqual([['quotas']]);
    }

    // Also when the user put them last.
    const last = computeFloatingLayout(['tokens', 'sessions', 'pulse', 'quotas'], 304, 260);
    expect(panelIds(last)).toEqual([['quotas']]);
  });

  it('shows every quota without scrolling before the other panels grow', () => {
    const layout = computeFloatingLayout(modules, 900, 700, { groups: 3, windows: 7 });
    expect(layout.stats).toHaveLength(4);
    expect(panelIds(layout)).toEqual([['quotas'], ['sessions', 'pulse', 'providers']]);
    expect(layout.rows[0].height).toBe(26 + 3 * 23 + 7 * 19);
    expect(layout.rows[0].height + layout.rows[1].height).toBe(700 - 28 - 24 - 64);
  });

  it('keeps the user module order when trimming', () => {
    const layout = computeFloatingLayout(['pulse', 'tokens', 'sessions'], 304, 190);
    expect(layout.stats).toEqual(['tokens']);
    expect(panelIds(layout)).toEqual([['pulse']]);
  });

  it('suggests a window size that shows every enabled module', () => {
    const config = { modules, opacity: 1, compact: false };
    const { width, height } = computeFloatingDimensions(config, 304);
    const layout = computeFloatingLayout(modules, width, height);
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
