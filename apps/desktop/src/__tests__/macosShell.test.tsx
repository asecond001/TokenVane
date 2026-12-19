import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import { TitleBar } from '../components/TitleBar';
import { isMacOS } from '../lib/platform';

const MAC_WEBVIEW_UA =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)';
const WINDOWS_WEBVIEW_UA =
  'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Edg/130.0';

const renderTitleBar = (userAgent: string) => {
  vi.spyOn(window.navigator, 'userAgent', 'get').mockReturnValue(userAgent);
  render(<TitleBar collectorWatching isScanning={false} onScanNow={() => {}} />);
};

describe('macOS window chrome', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('uses the native traffic lights instead of custom window buttons on macOS', () => {
    renderTitleBar(MAC_WEBVIEW_UA);
    expect(isMacOS()).toBe(true);
    expect(screen.queryByLabelText('关闭窗口')).toBeNull();
    expect(screen.queryByLabelText('最小化')).toBeNull();
    expect(screen.getByRole('banner').style.paddingLeft).toBe('84px');
    expect(screen.getByLabelText('切换桌面悬浮窗')).toBeInTheDocument();
  });

  it('keeps the custom window buttons on Windows', () => {
    renderTitleBar(WINDOWS_WEBVIEW_UA);
    expect(isMacOS()).toBe(false);
    expect(screen.getByLabelText('关闭窗口')).toBeInTheDocument();
    expect(screen.getByLabelText('最小化')).toBeInTheDocument();
    expect(screen.getByRole('banner').style.paddingLeft).toBe('');
  });
});
