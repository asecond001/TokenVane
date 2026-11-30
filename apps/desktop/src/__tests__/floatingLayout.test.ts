import { describe, expect, it } from 'vitest';
import { DEFAULT_FLOATING_MODULES, computeFloatingLayout } from '../lib/floatingConfig';

describe('computeFloatingLayout', () => {
  const modules = [...DEFAULT_FLOATING_MODULES];

  it('drops trailing stats and every panel in a short window instead of squashing them', () => {
    // ~ the size in the reported screenshot: wide but only ~140px tall.
    const layout = computeFloatingLayout(modules, 400, 140);
    expect(layout.stats).toEqual(['tokens', 'cost', 'speed']);
    expect(layout.panels).toEqual([]);
  });

  it('adds panels one row at a time as the window grows taller', () => {
    const small = computeFloatingLayout(modules, 304, 248);
    expect(small.stats).toEqual(['tokens', 'cost', 'speed', 'requests']);
    expect(small.panels).toEqual(['sessions']);

    const tall = computeFloatingLayout(modules, 304, 480);
    expect(tall.panels.length).toBeGreaterThan(small.panels.length);
    expect(tall.panels).toEqual(['sessions', 'quotas', 'pulse', 'providers'].slice(0, tall.panels.length));
  });

  it('shows everything with multiple columns in a large window', () => {
    const layout = computeFloatingLayout(modules, 900, 700);
    expect(layout.stats).toHaveLength(4);
    expect(layout.panels).toEqual(['sessions', 'quotas', 'pulse', 'providers']);
    expect(layout.columns).toBe(3);
    expect(layout.listRows).toBeGreaterThan(1);
  });

  it('keeps the user module order when trimming', () => {
    const layout = computeFloatingLayout(['pulse', 'tokens', 'sessions'], 304, 190);
    expect(layout.stats).toEqual(['tokens']);
    expect(layout.panels).toEqual(['pulse']);
  });
});
