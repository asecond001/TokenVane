import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { veilOpacity } from '../lib/backdropVeil';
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

describe('background veil', () => {
  it('is light on a picture that suits the theme and heavy on one that fights it', () => {
    const night = Array(100).fill(20);
    const snow = Array(100).fill(250);
    expect(veilOpacity(night, 'dark')).toBe(veilOpacity(snow, 'light'));
    expect(veilOpacity(snow, 'dark')).toBeGreaterThan(0.8);
    expect(veilOpacity(night, 'light')).toBeGreaterThan(0.75);
    // A dark picture with a bright region is held back for the text over that region.
    expect(veilOpacity([...night.slice(20), ...snow.slice(80)], 'dark')).toBeGreaterThan(0.8);
  });

  it('holds back a small bright spot only where text has no surface under it', () => {
    const withSpot = (column: number) => {
      const picture = Array(24 * 16).fill(20);
      picture[8 * 24 + column] = 250;
      return veilOpacity(picture, 'dark');
    };
    expect(withSpot(3)).toBeGreaterThan(0.8);
    expect(withSpot(15)).toBeLessThan(0.5);
  });
});

describe('background image setting', () => {
  let prefs: AppPreferences;

  beforeEach(() => {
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

  it('crops a picked picture, shows it behind the workspace, and removes it again', async () => {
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
    fireEvent.click(screen.getByRole('button', { name: '旋转' }));
    fireEvent.click(screen.getByRole('button', { name: '翻转' }));
    fireEvent.change(screen.getByLabelText('缩放'), { target: { value: '2' } });
    expect(img.style.transform).toContain('scaleX(-1) rotate(90deg)');
    fireEvent.click(screen.getByRole('button', { name: '设为背景' }));

    const backdrop = await screen.findByTestId('workspace-backdrop');
    expect(render.mock.calls[0][0]).toMatchObject({ rotation: 90, flipped: true, zoom: 2 });
    expect(save).toHaveBeenCalledWith(bytes);
    expect(backdrop.querySelector('img')).toHaveAttribute('src', 'data:image/jpeg;base64,/9j/');
    expect(screen.queryByRole('dialog')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: '移除' }));
    await waitFor(() => expect(screen.queryByTestId('workspace-backdrop')).toBeNull());
    expect(clear).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('button', { name: '选择图片' })).toBeInTheDocument();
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
    expect(cropFrame.style.height).toBe('1067px');
    Object.assign(window, { innerWidth: 1080, innerHeight: 680 });
    fireEvent(window, new Event('resize'));
    expect(cropFrame.style.height).toBe('378px');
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

  it('ignores the retired gradient backgrounds', async () => {
    prefs = makePreferences({ bg_mode: 'gradient' });
    renderWithQuery(<App />);
    expect(await screen.findByRole('button', { name: '选择图片' })).toBeInTheDocument();
    expect(screen.queryByTestId('workspace-backdrop')).toBeNull();
  });
});
