import { create } from 'zustand';
import { ipc, isTauriRuntime } from './ipc';

export const WINDOW_TRANSLUCENT_STORAGE_KEY = 'tokenvane.window.translucent';

/** OS accessibility settings that call for a solid window whatever the user chose here. */
const OPAQUE_MEDIA_QUERIES = ['(prefers-reduced-transparency: reduce)', '(forced-colors: active)'];

interface WindowMaterialStore {
  /** Whether this system can draw a translucent window; false until the backend answers. */
  supported: boolean;
  /** The user's choice; on by default. */
  translucent: boolean;
  /** An OS accessibility setting currently keeps the window solid. */
  blockedBySystem: boolean;
}

function loadStoredTranslucent(): boolean {
  try {
    return window.localStorage.getItem(WINDOW_TRANSLUCENT_STORAGE_KEY) !== 'off';
  } catch {
    return true;
  }
}

function systemWantsOpaque(): boolean {
  return (
    typeof window.matchMedia === 'function' &&
    OPAQUE_MEDIA_QUERIES.some((query) => window.matchMedia(query).matches)
  );
}

export const useWindowMaterialStore = create<WindowMaterialStore>(() => ({
  supported: false,
  translucent: loadStoredTranslucent(),
  blockedBySystem: false,
}));

function markDocument(active: boolean): void {
  if (active) {
    document.documentElement.dataset.windowMaterial = 'on';
  } else {
    delete document.documentElement.dataset.windowMaterial;
  }
}

let latestRequest = 0;

/**
 * Bring the native window and the page in line with the current choice. The page only turns
 * see-through after the native material is in place, and turns solid before it is removed.
 */
export async function syncWindowMaterial(): Promise<void> {
  if (!isTauriRuntime()) return;
  const request = ++latestRequest;
  const blockedBySystem = systemWantsOpaque();
  useWindowMaterialStore.setState({ blockedBySystem });
  const wanted = useWindowMaterialStore.getState().translucent && !blockedBySystem;
  if (!wanted) markDocument(false);
  try {
    const state = await ipc.setWindowMaterial(wanted);
    if (request !== latestRequest) return;
    useWindowMaterialStore.setState({ supported: state.supported });
    markDocument(state.active);
  } catch {
    if (request === latestRequest) markDocument(false);
  }
}

export function setWindowTranslucent(translucent: boolean): void {
  try {
    window.localStorage.setItem(WINDOW_TRANSLUCENT_STORAGE_KEY, translucent ? 'on' : 'off');
  } catch {
    // Ignore storage errors in restricted environments
  }
  useWindowMaterialStore.setState({ translucent });
  void syncWindowMaterial();
}

/** Re-sync when the OS accessibility settings change. Returns the unsubscribe function. */
export function watchSystemTransparency(): () => void {
  if (typeof window.matchMedia !== 'function') return () => {};
  const queries = OPAQUE_MEDIA_QUERIES.map((query) => window.matchMedia(query));
  const onChange = () => void syncWindowMaterial();
  for (const query of queries) query.addEventListener('change', onChange);
  return () => {
    for (const query of queries) query.removeEventListener('change', onChange);
  };
}
