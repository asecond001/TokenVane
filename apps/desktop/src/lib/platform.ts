/** Whether the UI runs on macOS, where the window keeps its native traffic-light buttons. */
export function isMacOS(): boolean {
  return typeof navigator !== 'undefined' && /Macintosh|Mac OS X/.test(navigator.userAgent ?? '');
}
