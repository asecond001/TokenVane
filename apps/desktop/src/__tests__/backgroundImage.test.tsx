import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import {
  BACKDROP_CONFIG_STORAGE_KEY,
  DEFAULT_BACKDROP_CONFIG,
  computeBackdropSurfaceVars,
  computeBackdropVeil,
  computeChromeBackground,
  loadBackdropConfig,
  resetBackdropConfigCacheForTests,
  saveBackdropConfig,
} from '../lib/backdropConfig';
import * as backgroundCrop from '../lib/backgroundCrop';
import {
  INITIAL_CROP,
  MAX_CROP_ZOOM,
  clampCrop,
  cropLayout,
  cropOutputSize,
  flipCrop,
  panCrop,
  rotateCrop,
} from '../lib/backgroundCrop';
import { ipc } from '../lib/ipc';
import { useWorkspaceStore } from '../stores/workspaceStore';
import type { AppPreferences } from '../types/ipc';
import {
  makeBootstrap,
  makeOverviewReport,
  makePreferences,
  makeTraySummary,
  renderWithQuery,
} from './testUtils';

const frame = { width: 600, height: 400 };
const landscape = { width: 3000, height: 1000 };

describe('background crop geometry', () => {
  it('covers the frame and never pans past the edge of the picture', () => {
    const layout = cropLayout(INITIAL_CROP, landscape, frame);
    expect([layout.turnedWidth, layout.turnedHeight]).toEqual([1200, 400]);

    const panned = panCrop(INITIAL_CROP, 9999, 50, landscape, frame);
    expect(panned.centerX).toBeCloseTo(0.25);
    expect(panned.centerY).toBeCloseTo(0.5);
    expect(cropLayout(panned, landscape, frame).offsetX).toBeCloseTo(300);
  });

  it('keeps the zoom in range and pulls the picture back over the frame when zooming out', () => {
    expect(clampCrop({ ...INITIAL_CROP, zoom: 99 }, landscape, frame).zoom).toBe(MAX_CROP_ZOOM);
    const corner = panCrop({ ...INITIAL_CROP, zoom: 2 }, 9999, 9999, landscape, frame);
    const out = clampCrop({ ...corner, zoom: 1 }, landscape, frame);
    expect(out.centerX).toBeCloseTo(0.25);
    expect(out.centerY).toBeCloseTo(0.5);
  });

  it('turns and mirrors what is on screen, also in combination', () => {
    const start = { ...INITIAL_CROP, centerX: 0.3, centerY: 0.6 };
    const turned = rotateCrop(start);
    expect(turned).toMatchObject({ rotation: 90, centerX: 0.4, centerY: 0.3 });
    expect(cropLayout(turned, landscape, frame).turnedHeight).toBeCloseTo(1800);
    expect(rotateCrop(flipCrop(INITIAL_CROP)).rotation).toBe(270);

    let full = start;
    for (let i = 0; i < 4; i += 1) full = rotateCrop(full);
    expect(full.rotation).toBe(0);
    expect(full.centerX).toBeCloseTo(0.3);
    expect(flipCrop(flipCrop(start)).centerX).toBeCloseTo(0.3);
  });

  it('saves the pixels inside the frame without enlarging small or keeping huge pictures', () => {
    expect(cropOutputSize(INITIAL_CROP, landscape, frame)).toEqual({ width: 1500, height: 1000 });
    expect(cropOutputSize(INITIAL_CROP, { width: 12000, height: 8000 }, frame)).toEqual({
      width: 2560,
      height: 1707,
    });
  });
});

describe('background veil and config', () => {
  it('responds smoothly to opacity and dims bright images in dark mode when enabled', () => {
    const bright = Array(100).fill(240);
    const dark = Array(100).fill(20);
    const dimOnBright = computeBackdropVeil(bright, 'dark', { opacity: 0.8, dimInDark: true });
    const dimOnDark = computeBackdropVeil(dark, 'dark', { opacity: 0.8, dimInDark: true });
    const dimOff = computeBackdropVeil(bright, 'dark', { opacity: 0.8, dimInDark: false });
    const lowerOpacity = computeBackdropVeil(bright, 'dark', { opacity: 0.3, dimInDark: false });
    expect(dimOnBright).toBeGreaterThan(dimOnDark);
    expect(dimOnBright).toBeGreaterThan(dimOff);
    expect(lowerOpacity).toBeGreaterThan(dimOff);
  });

  it('protects bare chrome surfaces with a readability alpha floor even at low cardOpacity', () => {
    expect(computeChromeBackground('light', 0.45)).toBe('rgba(248, 249, 251, 0.820)');
    expect(computeChromeBackground('dark', 0.45)).toBe('rgba(14, 17, 23, 0.780)');
    const vars = computeBackdropSurfaceVars('light', 0.6) as Record<string, string>;
    expect(vars['--chrome-bg']).toBe('rgba(248, 249, 251, 0.820)');
    expect(vars['--surface-card-bg']).toBe('rgba(255, 255, 255, 0.600)');
  });

  it('clamps and persists backdrop config values and retains in-memory state if storage fails', () => {
    window.localStorage.removeItem(BACKDROP_CONFIG_STORAGE_KEY);
    resetBackdropConfigCacheForTests();
    expect(loadBackdropConfig()).toEqual(DEFAULT_BACKDROP_CONFIG);
    const saved = saveBackdropConfig({ opacity: 5, blurPx: 99, cardOpacity: 0.1, dimInDark: false, presetId: 'aurora' });
    expect(saved).toEqual({ opacity: 1, blurPx: 24, cardOpacity: 0.45, dimInDark: false, presetId: 'aurora' });
    expect(loadBackdropConfig()).toEqual(saved);

    window.localStorage.removeItem(BACKDROP_CONFIG_STORAGE_KEY);
    resetBackdropConfigCacheForTests();
    const seen: unknown[] = [];
    const listener = (event: Event) => seen.push((event as CustomEvent).detail);
    window.addEventListener('tokenvane-backdrop-config-change', listener);
    const setItemSpy = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('quota exceeded');
    });
    saveBackdropConfig({ presetId: 'ocean' });
    const afterBlur = saveBackdropConfig({ blurPx: 8 });
    setItemSpy.mockRestore();
    window.removeEventListener('tokenvane-backdrop-config-change', listener);
    expect(seen).toHaveLength(2);
    expect(afterBlur).toMatchObject({ presetId: 'ocean', blurPx: 8 });
    expect(loadBackdropConfig()).toMatchObject({ presetId: 'ocean', blurPx: 8 });
    window.localStorage.removeItem(BACKDROP_CONFIG_STORAGE_KEY);
    resetBackdropConfigCacheForTests();
  });
});

describe('background image and Telegram-style studio', () => {
  let prefs: AppPreferences;

  beforeEach(() => {
    window.localStorage.removeItem(BACKDROP_CONFIG_STORAGE_KEY);
    resetBackdropConfigCacheForTests();
    prefs = makePreferences();
    vi.spyOn(ipc, 'getBootstrapState').mockImplementation(async () => makeBootstrap(prefs));
    vi.spyOn(ipc, 'getPreferences').mockImplementation(async () => prefs);
    vi.spyOn(ipc, 'getTraySummary').mockResolvedValue(makeTraySummary());
    vi.spyOn(ipc, 'getOverview').mockResolvedValue(makeOverviewReport());
    vi.spyOn(ipc, 'getBackgroundImageDataUrl').mockResolvedValue('data:image/jpeg;base64,/9j/');
    useWorkspaceStore.setState({ activePage: 'preferences' });
    URL.createObjectURL = vi.fn(() => 'blob:picked');
    URL.revokeObjectURL = vi.fn();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    window.localStorage.removeItem(BACKDROP_CONFIG_STORAGE_KEY);
    resetBackdropConfigCacheForTests();
    useWorkspaceStore.setState({ activePage: 'overview' });
  });

  async function pickPicture(): Promise<HTMLImageElement> {
    const input = await screen.findByLabelText('背景图片文件');
    fireEvent.change(input, { target: { files: [new File(['x'], 'a.png', { type: 'image/png' })] } });
    const dialog = await screen.findByRole('dialog', { name: '调整背景图片' });
    const img = dialog.querySelector('img') as HTMLImageElement;
    Object.defineProperty(img, 'naturalWidth', { value: 3000 });
    Object.defineProperty(img, 'naturalHeight', { value: 1000 });
    return img;
  }

  it('crops a picked picture with live preview & sliders, applies it, and removes it again', async () => {
    const bytes = new Uint8Array([1, 2, 3]);
    const render = vi.spyOn(backgroundCrop, 'renderCrop').mockResolvedValue(bytes);
    const save = vi.spyOn(ipc, 'saveBackgroundImage').mockImplementation(async () => {
      prefs = { ...prefs, bg_mode: 'image', bg_image_path: 'wallpaper_1.jpg' };
      return prefs;
    });
    const clear = vi.spyOn(ipc, 'clearBackgroundImage').mockImplementation(async () => {
      prefs = { ...prefs, bg_mode: 'none', bg_image_path: null };
      return prefs;
    });
    renderWithQuery(<App />);

    const img = await pickPicture();
    expect(screen.getByRole('button', { name: '设为背景' })).toBeDisabled();
    fireEvent.load(img);

    // Live Telegram-style UI preview is shown by default and can be toggled.
    const uiPreviewToggle = screen.getByRole('button', { name: '界面预览' });
    expect(uiPreviewToggle).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(uiPreviewToggle);
    expect(uiPreviewToggle).toHaveAttribute('aria-pressed', 'false');
    fireEvent.click(uiPreviewToggle);

    // Adjust crop + opacity + blur + card opacity inside the studio dialog.
    fireEvent.click(screen.getByRole('button', { name: '旋转' }));
    fireEvent.click(screen.getByRole('button', { name: '翻转' }));
    fireEvent.change(screen.getByLabelText('缩放'), { target: { value: '2' } });
    fireEvent.change(screen.getByLabelText('预览背景可见度'), { target: { value: '0.88' } });
    fireEvent.change(screen.getByLabelText('预览背景模糊'), { target: { value: '10' } });
    fireEvent.change(screen.getByLabelText('预览卡片不透明度'), { target: { value: '0.68' } });
    expect(img.style.transform).toContain('scaleX(-1) rotate(90deg)');
    expect((img.parentElement as HTMLElement).style.filter).toBe('blur(10px)');
    fireEvent.click(screen.getByRole('button', { name: '设为背景' }));

    const backdrop = await screen.findByTestId('workspace-backdrop');
    expect(render.mock.calls[0][0]).toMatchObject({ rotation: 90, flipped: true, zoom: 2 });
    expect(save).toHaveBeenCalledWith(bytes);
    const backdropImg = backdrop.querySelector('img') as HTMLImageElement;
    expect(backdropImg).toHaveAttribute('src', 'data:image/jpeg;base64,/9j/');
    expect(backdropImg.style.filter).toBe('blur(10px)');
    expect(loadBackdropConfig()).toMatchObject({ opacity: 0.88, blurPx: 10, cardOpacity: 0.68 });
    expect(screen.queryByRole('dialog')).toBeNull();

    // Live inline opacity & blur sliders update the real backdrop immediately.
    fireEvent.change(screen.getByLabelText('背景模糊'), { target: { value: '4' } });
    expect(backdropImg.style.filter).toBe('blur(4px)');

    // Re-open studio to adjust without re-picking a file (rotating then resetting must not re-upload bytes).
    fireEvent.click(screen.getByRole('button', { name: '调整与预览' }));
    const reopenDialog = await screen.findByRole('dialog', { name: '调整背景图片' });
    const reopenImg = reopenDialog.querySelector('img') as HTMLImageElement;
    Object.defineProperty(reopenImg, 'naturalWidth', { value: 3000 });
    Object.defineProperty(reopenImg, 'naturalHeight', { value: 1000 });
    fireEvent.load(reopenImg);
    fireEvent.click(screen.getByRole('button', { name: '旋转' }));
    fireEvent.click(screen.getByRole('button', { name: '重置' }));
    fireEvent.change(screen.getByLabelText('预览背景可见度'), { target: { value: '0.55' } });
    fireEvent.click(screen.getByRole('button', { name: '设为背景' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    // Saving effects-only re-edit (even after reset) does not re-upload bytes.
    expect(save).toHaveBeenCalledTimes(1);
    expect(loadBackdropConfig().opacity).toBeCloseTo(0.55);

    fireEvent.click(screen.getByRole('button', { name: '移除' }));
    await waitFor(() => expect(screen.queryByTestId('workspace-backdrop')).toBeNull());
    expect(clear).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('button', { name: '选择图片' })).toBeInTheDocument();
  });

  it('applies curated Telegram-style mesh presets with live opacity and blur controls', async () => {
    renderWithQuery(<App />);
    const auroraBtn = await screen.findByRole('button', { name: '预设壁纸：极光' });
    fireEvent.click(auroraBtn);

    const presetLayer = await screen.findByTestId('workspace-backdrop-preset');
    expect(presetLayer).toHaveAttribute('data-preset-id', 'aurora');

    fireEvent.change(screen.getByLabelText('背景模糊'), { target: { value: '12' } });
    expect(presetLayer.style.filter).toBe('blur(12px)');

    fireEvent.click(screen.getByRole('button', { name: '移除' }));
    await waitFor(() => expect(screen.queryByTestId('workspace-backdrop')).toBeNull());
  });

  it('takes the keyboard, follows the window size, and gives the focus back', async () => {
    renderWithQuery(<App />);
    const opener = await screen.findByRole('button', { name: '选择图片' });
    opener.focus();
    fireEvent.load(await pickPicture());
    const cropFrame = screen.getByRole('group', { name: /裁剪范围/ });
    expect(cropFrame).toHaveFocus();

    const { innerWidth, innerHeight } = window;
    Object.assign(window, { innerWidth: 1080, innerHeight: 1920 });
    fireEvent(window, new Event('resize'));
    expect(Number.parseInt(cropFrame.style.height, 10)).toBeGreaterThan(800);
    Object.assign(window, { innerWidth: 1080, innerHeight: 680 });
    fireEvent(window, new Event('resize'));
    expect(Number.parseInt(cropFrame.style.height, 10)).toBeLessThan(500);
    Object.assign(window, { innerWidth, innerHeight });

    fireEvent.click(screen.getByRole('button', { name: '取消' }));
    expect(opener).toHaveFocus();
  });

  it('keeps the dialog open when saving fails', async () => {
    vi.spyOn(backgroundCrop, 'renderCrop').mockResolvedValue(new Uint8Array([1]));
    vi.spyOn(ipc, 'saveBackgroundImage').mockRejectedValue(new Error('磁盘已满'));
    renderWithQuery(<App />);
    fireEvent.load(await pickPicture());
    fireEvent.click(screen.getByRole('button', { name: '设为背景' }));
    expect(await screen.findByText('磁盘已满')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '设为背景' })).toBeEnabled();
    expect(screen.queryByTestId('workspace-backdrop')).toBeNull();
  });

  it('closes with a message when the file is not a readable picture', async () => {
    renderWithQuery(<App />);
    fireEvent.error(await pickPicture());
    expect(await screen.findByText('无法读取这张图片')).toBeInTheDocument();
    expect(screen.queryByRole('dialog', { name: '调整背景图片' })).toBeNull();
  });

  it('ignores legacy gradient bg_mode until user picks a preset', async () => {
    prefs = makePreferences({ bg_mode: 'gradient' });
    renderWithQuery(<App />);
    expect(await screen.findByRole('button', { name: '选择图片' })).toBeInTheDocument();
    expect(screen.queryByTestId('workspace-backdrop')).toBeNull();
  });
});
