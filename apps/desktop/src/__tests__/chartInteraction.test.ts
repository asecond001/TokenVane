import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { coalesceMouseMoves, withHoverDefaults } from '../lib/chartInteraction';
import { CHART_FONT_FAMILY } from '../lib/chartTheme';

describe('withHoverDefaults', () => {
  it('disables hover animations, injects concrete font stack, and keeps chart tooltip settings', () => {
    const formatter = () => 'x';
    const option = withHoverDefaults({ tooltip: { trigger: 'axis', formatter }, series: [] });
    expect(option.stateAnimation).toEqual({ duration: 0 });
    expect(option.textStyle).toMatchObject({ fontFamily: CHART_FONT_FAMILY });
    expect(option.tooltip).toMatchObject({ trigger: 'axis', formatter, transitionDuration: 0 });
  });

  it('lets a chart override the defaults and does not add a tooltip', () => {
    expect(withHoverDefaults({ tooltip: { transitionDuration: 1 } }).tooltip).toMatchObject({
      transitionDuration: 1,
    });
    expect(
      withHoverDefaults({ textStyle: { fontFamily: 'CustomFont' } }).textStyle
    ).toMatchObject({ fontFamily: 'CustomFont' });
    expect(withHoverDefaults({ series: [] })).not.toHaveProperty('tooltip');
  });
});

describe('coalesceMouseMoves', () => {
  let frames: Map<number, FrameRequestCallback>;
  let container: HTMLDivElement;
  let canvas: HTMLCanvasElement;
  let tooltip: HTMLDivElement;
  let seen: number[];
  let onDelivered: ReturnType<typeof vi.fn<() => void>>;
  let dispose: () => void;

  const runFrame = () => {
    const due = [...frames.values()];
    frames.clear();
    due.forEach((cb) => cb(0));
  };
  const fire = (el: Element, type: string, init: MouseEventInit = {}) =>
    el.dispatchEvent(new MouseEvent(type, { bubbles: type !== 'mouseleave', ...init }));

  beforeEach(() => {
    frames = new Map();
    let nextId = 1;
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
      frames.set(nextId, cb);
      return nextId++;
    });
    vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
    container = document.createElement('div');
    canvas = container.appendChild(document.createElement('canvas'));
    tooltip = container.appendChild(document.createElement('div'));
    document.body.appendChild(container);
    seen = [];
    const record = (e: Event) => seen.push((e as MouseEvent).clientX);
    canvas.addEventListener('mousemove', record);
    tooltip.addEventListener('mousemove', record);
    onDelivered = vi.fn<() => void>();
    dispose = coalesceMouseMoves(container, onDelivered);
  });

  afterEach(() => {
    dispose();
    container.remove();
    vi.unstubAllGlobals();
  });

  it('delivers only the latest move once per frame', () => {
    for (const clientX of [1, 2, 3]) fire(canvas, 'mousemove', { clientX });
    expect(seen).toEqual([]);
    runFrame();
    expect(seen).toEqual([3]);
    expect(onDelivered).toHaveBeenCalledTimes(1);
    runFrame();
    expect(seen).toEqual([3]);
    fire(canvas, 'mousemove', { clientX: 4 });
    runFrame();
    expect(seen).toEqual([3, 4]);
  });

  it('drops a pending move when the pointer leaves, so the tooltip cannot reappear', () => {
    fire(canvas, 'mousemove', { clientX: 1 });
    fire(container, 'mouseleave');
    runFrame();
    expect(seen).toEqual([]);
  });

  it('delivers the pending move before a press', () => {
    const order: string[] = [];
    canvas.addEventListener('mousemove', () => order.push('move'));
    canvas.addEventListener('mousedown', () => order.push('down'));
    fire(canvas, 'mousemove', { clientX: 5 });
    fire(canvas, 'mousedown', { clientX: 5 });
    runFrame();
    expect(order).toEqual(['move', 'down']);
  });

  it('passes drags and moves over the tooltip straight through', () => {
    fire(canvas, 'mousemove', { clientX: 1, buttons: 1 });
    fire(tooltip, 'mousemove', { clientX: 2 });
    expect(seen).toEqual([1, 2]);
  });

  it('restores native delivery after dispose', () => {
    fire(canvas, 'mousemove', { clientX: 1 });
    dispose();
    runFrame();
    fire(canvas, 'mousemove', { clientX: 2 });
    expect(seen).toEqual([2]);
  });
});
