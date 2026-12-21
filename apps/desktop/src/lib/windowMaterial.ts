import { create } from 'zustand';
import { ipc, isTauriRuntime, onWindowMaterialSettingsChanged } from './ipc';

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

let dirty = false;
let running: Promise<void> | null = null;

async function applyCurrentChoice(): Promise<void> {
  const blockedBySystem = systemWantsOpaque();
  const wanted = useWindowMaterialStore.getState().translucent && !blockedBySystem;
  if (!wanted) markDocument(false);
  try {
    const state = await ipc.setWindowMaterial(wanted);
    useWindowMaterialStore.setState({
      supported: state.supported,
      blockedBySystem: blockedBySystem || state.blocked_by_system,
    });
    // A newer choice is about to be applied; it decides what the page shows.
    if (!dirty) markDocument(wanted && state.supported && state.active);
  } catch {
    markDocument(false);
  }
}

/**
 * Bring the native window and the page in line with the current choice. The page only turns
 * see-through after the native material is in place, and turns solid before it is removed.
 * Requests go out one at a time, so the native window always ends on the latest choice.
 */
export function syncWindowMaterial(): Promise<void> {
  if (!isTauriRuntime()) return Promise.resolve();
  dirty = true;
  running ??= (async () => {
    while (dirty) {
      dirty = false;
      await applyCurrentChoice();
    }
    running = null;
  })();
  return running;
}

export function setWindowTranslucent(translucent: boolean): void {
  try {
    window.localStorage.setItem(WINDOW_TRANSLUCENT_STORAGE_KEY, translucent ? 'on' : 'off');
  } catch {
    // Ignore storage errors in restricted environments
  }
  useWindowMaterialStore.setState({ translucent });
  if (!translucent) markDocument(false);
  void syncWindowMaterial();
}

/** Re-sync when the OS accessibility settings change. Returns the unsubscribe function. */
export function watchSystemTransparency(): () => void {
  const onChange = () => void syncWindowMaterial();
  const queries =
    typeof window.matchMedia === 'function'
      ? OPAQUE_MEDIA_QUERIES.map((query) => window.matchMedia(query))
      : [];
  for (const query of queries) query.addEventListener('change', onChange);
  const nativeListener = onWindowMaterialSettingsChanged(onChange);
  return () => {
    for (const query of queries) query.removeEventListener('change', onChange);
    void nativeListener.then((unlisten) => unlisten());
  };
}
