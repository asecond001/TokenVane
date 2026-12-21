import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ipc } from '../lib/ipc';
import { installSlidingSelection, slideFromTransform } from '../lib/slidingSelection';
import {
  WINDOW_TRANSLUCENT_STORAGE_KEY,
  setWindowTranslucent,
  syncWindowMaterial,
  useWindowMaterialStore,
} from '../lib/windowMaterial';
import { PreferencesPage } from '../pages/PreferencesPage';
import type { WindowMaterialState } from '../types/ipc';
import { renderWithQuery } from './testUtils';

const root = document.documentElement;

function stubMatchMedia(matching: string[]): void {
  vi.spyOn(window, 'matchMedia').mockImplementation(
    (query: string) =>
      ({
        matches: matching.includes(query),
        media: query,
        addEventListener: () => {},
        removeEventListener: () => {},
      }) as unknown as MediaQueryList
  );
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe('translucent window material', () => {
  beforeEach(() => {
    window.__TAURI_INTERNALS__ = {};
    window.localStorage.clear();
    delete root.dataset.windowMaterial;
    useWindowMaterialStore.setState({ supported: false, translucent: true, blockedBySystem: false });
  });

  afterEach(() => {
    delete window.__TAURI_INTERNALS__;
    delete root.dataset.windowMaterial;
  });

  it('turns the page see-through only once the native material is in place', async () => {
    let resolve!: (state: WindowMaterialState) => void;
    vi.spyOn(ipc, 'setWindowMaterial').mockReturnValue(new Promise((r) => (resolve = r)));
    const done = syncWindowMaterial();
    expect(root.dataset.windowMaterial).toBeUndefined();
    resolve({ supported: true, blocked_by_system: false, active: true });
    await done;
    expect(root.dataset.windowMaterial).toBe('on');
    expect(useWindowMaterialStore.getState().supported).toBe(true);
  });

  it('stays opaque when the system has no material or the call fails', async () => {
    const spy = vi
      .spyOn(ipc, 'setWindowMaterial')
      .mockResolvedValueOnce({ supported: false, blocked_by_system: false, active: false });
    await syncWindowMaterial();
    expect(root.dataset.windowMaterial).toBeUndefined();

    spy.mockRejectedValueOnce(new Error('no window'));
    await syncWindowMaterial();
    expect(root.dataset.windowMaterial).toBeUndefined();
  });

  it('turns the page solid before asking to remove the material, and remembers the choice', () => {
    root.dataset.windowMaterial = 'on';
    const spy = vi.spyOn(ipc, 'setWindowMaterial').mockImplementation(async (enabled) => {
      expect(root.dataset.windowMaterial).toBeUndefined();
      return { supported: true, blocked_by_system: false, active: enabled };
    });
    setWindowTranslucent(false);
    expect(spy).toHaveBeenCalledWith(false);
    expect(window.localStorage.getItem(WINDOW_TRANSLUCENT_STORAGE_KEY)).toBe('off');
  });

  it('sends one request at a time and ends on the last of several quick changes', async () => {
    const resolvers: Array<() => void> = [];
    const spy = vi.spyOn(ipc, 'setWindowMaterial').mockImplementation(
      (enabled) =>
        new Promise((r) =>
          resolvers.push(() => r({ supported: true, blocked_by_system: false, active: enabled }))
        )
    );
    setWindowTranslucent(true);
    setWindowTranslucent(false);
    setWindowTranslucent(true);
    setWindowTranslucent(false);
    const done = syncWindowMaterial();
    expect(spy.mock.calls).toEqual([[true]]);
    resolvers[0]();
    await waitFor(() => expect(spy).toHaveBeenCalledTimes(2));
    expect(root.dataset.windowMaterial).toBeUndefined();
    resolvers[1]();
    await done;
    expect(spy.mock.calls).toEqual([[true], [false]]);
    expect(root.dataset.windowMaterial).toBeUndefined();
  });

  it('never turns see-through on a leftover material after switching off', async () => {
    useWindowMaterialStore.setState({ translucent: false });
    vi.spyOn(ipc, 'setWindowMaterial').mockResolvedValue({
      supported: true,
      blocked_by_system: false,
      active: true,
    });
    await syncWindowMaterial();
    expect(root.dataset.windowMaterial).toBeUndefined();
  });

  it('reports a macOS accessibility setting that only the backend can see', async () => {
    vi.spyOn(ipc, 'setWindowMaterial').mockResolvedValue({
      supported: true,
      blocked_by_system: true,
      active: false,
    });
    await syncWindowMaterial();
    expect(useWindowMaterialStore.getState().blockedBySystem).toBe(true);
    expect(root.dataset.windowMaterial).toBeUndefined();
  });

  it('respects the OS setting that turns transparency off', async () => {
    stubMatchMedia(['(prefers-reduced-transparency: reduce)']);
    const spy = vi
      .spyOn(ipc, 'setWindowMaterial')
      .mockResolvedValue({ supported: true, blocked_by_system: false, active: false });
    await syncWindowMaterial();
    expect(spy).toHaveBeenCalledWith(false);
    expect(useWindowMaterialStore.getState().blockedBySystem).toBe(true);
  });
});

describe('window background preference', () => {
  it('is offered only where the system supports it', async () => {
    useWindowMaterialStore.setState({ supported: false, translucent: true, blockedBySystem: false });
    renderWithQuery(<PreferencesPage />);
    expect(screen.queryByLabelText('半透明，透出桌面的色调')).toBeNull();

    useWindowMaterialStore.setState({ supported: true });
    const toggle = await screen.findByLabelText('半透明，透出桌面的色调');
    expect(toggle).toBeChecked();
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle).not.toBeChecked());
    expect(window.localStorage.getItem(WINDOW_TRANSLUCENT_STORAGE_KEY)).toBe('off');
  });
});

describe('sliding selection highlight', () => {
  function layout(el: HTMLElement, left: number, width: number): void {
    const box = { offsetLeft: left, offsetTop: 0, offsetWidth: width, offsetHeight: 20 };
    for (const [key, value] of Object.entries(box)) {
      Object.defineProperty(el, key, { value, configurable: true });
    }
  }

  function makeGroup(): { a: HTMLElement; b: HTMLElement; animate: ReturnType<typeof vi.fn> } {
    document.body.innerHTML =
      '<div class="seg-group"><button class="seg-pill" data-active="true"></button><button class="seg-pill"></button></div>';
    const [a, b] = Array.from(document.querySelectorAll<HTMLElement>('.seg-pill'));
    layout(a, 2, 40);
    layout(b, 44, 80);
    const animate = vi.fn();
    b.animate = animate as unknown as typeof b.animate;
    return { a, b, animate };
  }

  let uninstall = () => {};
  afterEach(() => {
    uninstall();
    document.body.innerHTML = '';
  });

  it('starts the highlight from the previously selected item', async () => {
    const { a, b, animate } = makeGroup();
    expect(slideFromTransform(a, b)).toBe('translate(-42px, 0px) scale(0.5, 1)');
    uninstall = installSlidingSelection();
    a.removeAttribute('data-active');
    b.setAttribute('data-active', 'true');
    await waitFor(() => expect(animate).toHaveBeenCalledTimes(1));
    expect(animate.mock.calls[0][1]).toMatchObject({ pseudoElement: '::before' });
  });

  it('does not move when the user prefers reduced motion', async () => {
    stubMatchMedia(['(prefers-reduced-motion: reduce)']);
    const { a, b, animate } = makeGroup();
    uninstall = installSlidingSelection();
    a.removeAttribute('data-active');
    b.setAttribute('data-active', 'true');
    await new Promise((r) => setTimeout(r, 0));
    expect(animate).not.toHaveBeenCalled();
  });
});
