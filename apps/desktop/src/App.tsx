import { Suspense, lazy, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { type QueryClient, useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { type EventCallback, listen } from '@tauri-apps/api/event';
import { useShallow } from 'zustand/react/shallow';
import { AmbientGlow } from './components/AmbientGlow';
import { CliAuthAlertBar } from './components/CliAuthAlertBar';
import { Sidebar } from './components/Sidebar';
import { TitleBar } from './components/TitleBar';
import { WorkspaceBackdrop, useBackgroundImage } from './components/WorkspaceBackdrop';
import {
  computeBackdropSurfaceVars,
  useBackdropConfig,
} from './lib/backdropConfig';
import {
  ipc,
  isTauriRuntime,
  onFloatingVisibilityChanged,
  onMainVisibilityChanged,
  onTrayVisibilityChanged,
} from './lib/ipc';
import { CLOCK_REFRESH_MS, createUsageRefresher, type UsageRefresher } from './lib/liveRefresh';
import { TRAY_SUMMARY_QUERY_KEY } from './lib/queryKeys';
import {
  DEFAULT_THEME_ACCENT_HEX,
  THEME_ACCENT_STORAGE_KEY,
  applyThemeAccentToDocument,
} from './lib/themeAccent';
import { checkForUpdates } from './lib/updater';
import { syncWindowMaterial, watchSystemTransparency } from './lib/windowMaterial';

// Secondary pages, modals, and the auxiliary tray / floating windows are split
// into their own chunks so each webview only downloads the code it renders.
const ProviderAuthModal = lazy(() =>
  import('./components/ProviderAuthModal').then((m) => ({ default: m.ProviderAuthModal }))
);
const OverviewPage = lazy(() =>
  import('./pages/OverviewPage').then((m) => ({ default: m.OverviewPage }))
);
const TrendsPage = lazy(() => import('./pages/TrendsPage').then((m) => ({ default: m.TrendsPage })));
const MonthlyPage = lazy(() =>
  import('./pages/MonthlyPage').then((m) => ({ default: m.MonthlyPage }))
);
const ModelsComparePage = lazy(() =>
  import('./pages/ModelsComparePage').then((m) => ({ default: m.ModelsComparePage }))
);
const SubscriptionsPage = lazy(() =>
  import('./pages/SubscriptionsPage').then((m) => ({ default: m.SubscriptionsPage }))
);
const DataSourcesPage = lazy(() =>
  import('./pages/DataSourcesPage').then((m) => ({ default: m.DataSourcesPage }))
);
const PreferencesPage = lazy(() =>
  import('./pages/PreferencesPage').then((m) => ({ default: m.PreferencesPage }))
);
const TrayPopupPage = lazy(() =>
  import('./pages/TrayPopupPage').then((m) => ({ default: m.TrayPopupPage }))
);
const FloatingMonitorPage = lazy(() =>
  import('./pages/FloatingMonitorPage').then((m) => ({ default: m.FloatingMonitorPage }))
);
import {
  THEME_MODE_STORAGE_KEY,
  type NavPage,
  hydrateThemeFromBackend,
  syncDocumentAndNativeTheme,
  useWorkspaceStore,
} from './stores/workspaceStore';
import type {
  AppPreferences,
  BootstrapState,
  CurrencyCode,
  DeviceRecord,
  ThemeMode,
  TraySummary,
  WorkspaceNavigatePayload,
} from './types/ipc';

const VALID_NAV_PAGES: ReadonlyArray<NavPage> = [
  'overview',
  'trends',
  'monthly',
  'models',
  'subscriptions',
  'sources',
  'preferences',
];

function normalizeThemeMode(raw: string | undefined | null): ThemeMode {
  return raw === 'light' || raw === 'dark' || raw === 'system' ? raw : 'dark';
}

function updateTraySummaryCurrencyCache(
  queryClient: QueryClient,
  currency: CurrencyCode,
  usdToCnyRate: string
): void {
  const patchTray = (prev: TraySummary | undefined): TraySummary | undefined =>
    prev
      ? {
          ...prev,
          currency,
          usd_to_cny_rate: usdToCnyRate,
        }
      : prev;

  queryClient.setQueriesData<TraySummary>({ queryKey: [TRAY_SUMMARY_QUERY_KEY] }, patchTray);
}

function syncDeviceNameInCaches(queryClient: QueryClient, deviceName: string): void {
  const trimmed = deviceName.trim();
  if (!trimmed) return;

  const localDeviceId = queryClient.getQueryData<BootstrapState>(['bootstrap'])?.device.device_id;
  queryClient.setQueryData<BootstrapState>(['bootstrap'], (prev) =>
    prev
      ? {
          ...prev,
          device: {
            ...prev.device,
            device_name: trimmed,
          },
        }
      : prev
  );
  queryClient.setQueryData<DeviceRecord[]>(['devices'], (prev) => {
    if (!Array.isArray(prev) || prev.length === 0) return prev;
    let updated = false;
    const next = prev.map((dev, index) => {
      if ((localDeviceId && dev.device_id === localDeviceId) || (!localDeviceId && index === 0)) {
        updated = true;
        return { ...dev, device_name: trimmed };
      }
      return dev;
    });
    return updated ? next : prev;
  });
}

function applyPreferencesToStoreAndCaches(
  queryClient: QueryClient,
  prefs: AppPreferences
): void {
  const { setCurrency, setUsdToCnyRate, setTheme } = useWorkspaceStore.getState();
  const normalizedTheme = normalizeThemeMode(prefs.theme);

  setCurrency(prefs.currency);
  setUsdToCnyRate(prefs.usd_to_cny_rate);
  setTheme(normalizedTheme);
  syncDocumentAndNativeTheme(normalizedTheme);

  queryClient.setQueryData<AppPreferences>(['preferences'], prefs);
  queryClient.setQueryData<BootstrapState>(['bootstrap'], (prev) =>
    prev ? { ...prev, preferences: prefs } : prev
  );
  syncDeviceNameInCaches(queryClient, prefs.device_display_name);
  updateTraySummaryCurrencyCache(queryClient, prefs.currency, prefs.usd_to_cny_rate);
}

function useSharedThemeAndStorageSync() {
  const { theme, resolvedTheme, themeAccentHex, setThemeAccentHex } = useWorkspaceStore(
    useShallow((s) => ({
      theme: s.theme,
      resolvedTheme: s.resolvedTheme,
      themeAccentHex: s.themeAccentHex,
      setThemeAccentHex: s.setThemeAccentHex,
    }))
  );

  // Sync theme accent CSS tokens on load and across main/tray/floating windows
  useEffect(() => {
    applyThemeAccentToDocument(themeAccentHex, resolvedTheme);
  }, [themeAccentHex, resolvedTheme]);

  useEffect(() => {
    if (typeof window === 'undefined') return;
    const onStorage = (event: StorageEvent) => {
      if (event.key === THEME_ACCENT_STORAGE_KEY) {
        setThemeAccentHex(event.newValue ?? DEFAULT_THEME_ACCENT_HEX);
      } else if (event.key === THEME_MODE_STORAGE_KEY) {
        const nextMode: ThemeMode =
          event.newValue === 'light' || event.newValue === 'dark' ? event.newValue : 'system';
        hydrateThemeFromBackend(nextMode);
      }
    };
    window.addEventListener('storage', onStorage);
    return () => window.removeEventListener('storage', onStorage);
  }, [setThemeAccentHex]);

  // Keep resolvedTheme + DOM + native window theme synced with OS preference changes when theme === 'system'
  useEffect(() => {
    syncDocumentAndNativeTheme(theme, { syncNative: false });
    if (
      theme !== 'system' ||
      typeof window === 'undefined' ||
      typeof window.matchMedia !== 'function'
    ) {
      return;
    }
    const mq = window.matchMedia('(prefers-color-scheme: light)');
    const onChange = () => {
      syncDocumentAndNativeTheme('system');
    };
    mq.addEventListener('change', onChange);
    return () => mq.removeEventListener('change', onChange);
  }, [theme]);
}

function AuxViewShell({ view }: { view: 'tray' | 'floating' }) {
  const isFloatingView = view === 'floating';
  const queryClient = useQueryClient();
  useSharedThemeAndStorageSync();

  const [windowVisible, setWindowVisible] = useState(() =>
    isFloatingView ? !isTauriRuntime() : true
  );
  const windowVisibleRef = useRef(windowVisible);
  windowVisibleRef.current = windowVisible;
  const usageRefresherRef = useRef<UsageRefresher | null>(null);

  useEffect(() => {
    if (typeof document === 'undefined') return;
    document.documentElement.dataset.windowHidden = windowVisible ? 'false' : 'true';
    useWorkspaceStore.getState().setWindowVisible(windowVisible);
    if (windowVisible) {
      usageRefresherRef.current?.notifyVisible();
    }
  }, [windowVisible]);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    const onVis = (visible: boolean) => {
      if (disposed) return;
      windowVisibleRef.current = visible;
      setWindowVisible(visible);
    };
    const subPromise = isFloatingView
      ? onFloatingVisibilityChanged(onVis)
      : onTrayVisibilityChanged(onVis);
    void subPromise.then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    if (isFloatingView) {
      void ipc
        .getFloatingWindowVisible()
        .then((visible) => {
          if (!disposed) onVis(visible);
        })
        .catch(() => {
          if (!disposed) onVis(true);
        });
    }
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [isFloatingView]);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const usageRefresher = createUsageRefresher(queryClient, {
      isHidden: () =>
        !windowVisibleRef.current ||
        (typeof document !== 'undefined' && document.visibilityState === 'hidden'),
    });
    usageRefresherRef.current = usageRefresher;
    unlisteners.push(() => {
      usageRefresherRef.current = null;
      usageRefresher.dispose();
    });

    const subscribe = <T,>(event: string, handler: EventCallback<T>) => {
      void listen<T>(event, handler)
        .then((unlisten) => {
          if (disposed) {
            unlisten();
          } else {
            unlisteners.push(unlisten);
          }
        })
        .catch(() => {});
    };

    subscribe('usage-updated', () => {
      usageRefresher.schedule();
    });

    subscribe<AppPreferences>('preferences-updated', (event) => {
      const incoming = event.payload;
      if (!incoming) return;
      applyPreferencesToStoreAndCaches(queryClient, incoming);
    });

    return () => {
      disposed = true;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, [queryClient]);

  return (
    <Suspense fallback={null}>
      {isFloatingView ? <FloatingMonitorPage /> : <TrayPopupPage />}
    </Suspense>
  );
}

export function App() {
  const viewParam =
    typeof window !== 'undefined' ? new URLSearchParams(window.location.search).get('view') : null;
  if (viewParam === 'tray') {
    return <AuxViewShell view="tray" />;
  }
  if (viewParam === 'floating') {
    return <AuxViewShell view="floating" />;
  }
  return <MainWorkspaceApp />;
}

function MainWorkspaceApp() {
  const queryClient = useQueryClient();
  useSharedThemeAndStorageSync();
  const {
    activePage,
    resolvedTheme,
    tzOffsetMinutes,
    authModalProviderId,
    setActivePage,
    setProviderFilter,
    setCurrency,
    setUsdToCnyRate,
    setTheme,
    openAuthModal,
    closeAuthModal,
  } = useWorkspaceStore(
    useShallow((s) => ({
      activePage: s.activePage,
      resolvedTheme: s.resolvedTheme,
      tzOffsetMinutes: s.tzOffsetMinutes,
      authModalProviderId: s.authModalProviderId,
      setActivePage: s.setActivePage,
      setProviderFilter: s.setProviderFilter,
      setCurrency: s.setCurrency,
      setUsdToCnyRate: s.setUsdToCnyRate,
      setTheme: s.setTheme,
      openAuthModal: s.openAuthModal,
      closeAuthModal: s.closeAuthModal,
    }))
  );

  const hydratedPrefsRef = useRef(false);
  const revealedMainRef = useRef(false);
  const inFlightPrefsWritesRef = useRef(0);
  const mainRef = useRef<HTMLElement>(null);
  const latestPrefsWriteIdRef = useRef(0);
  const nativeVisibleRef = useRef(true);
  const domVisibleRef = useRef(
    typeof document === 'undefined' ? true : document.visibilityState !== 'hidden'
  );
  const [windowVisible, setWindowVisible] = useState(
    () => nativeVisibleRef.current && domVisibleRef.current
  );
  const windowVisibleRef = useRef(windowVisible);
  windowVisibleRef.current = windowVisible;
  const usageRefresherRef = useRef<UsageRefresher | null>(null);

  useEffect(() => {
    if (typeof document === 'undefined') return;
    document.documentElement.dataset.windowHidden = windowVisible ? 'false' : 'true';
    useWorkspaceStore.getState().setWindowVisible(windowVisible);
    if (windowVisible) {
      usageRefresherRef.current?.notifyVisible();
    }
  }, [windowVisible]);

  useEffect(() => {
    if (typeof document === 'undefined') return;
    const onDocVis = () => {
      domVisibleRef.current = document.visibilityState !== 'hidden';
      const next = nativeVisibleRef.current && domVisibleRef.current;
      windowVisibleRef.current = next;
      setWindowVisible(next);
      if (next) {
        usageRefresherRef.current?.notifyVisible();
      }
    };
    document.addEventListener('visibilitychange', onDocVis);
    return () => document.removeEventListener('visibilitychange', onDocVis);
  }, []);

  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    const onVis = (visible: boolean) => {
      if (disposed) return;
      nativeVisibleRef.current = visible;
      const next = nativeVisibleRef.current && domVisibleRef.current;
      windowVisibleRef.current = next;
      setWindowVisible(next);
      if (next) {
        usageRefresherRef.current?.notifyVisible();
      }
    };
    void onMainVisibilityChanged(onVis).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const { data: bootstrap, isError: bootstrapError } = useQuery({
    queryKey: ['bootstrap'],
    queryFn: () => ipc.getBootstrapState(),
    refetchInterval: windowVisible ? CLOCK_REFRESH_MS : false,
  });

  // `bootstrap` already delivers persisted preferences and seeds `['preferences']`;
  // only query `get_preferences` directly as a fallback if bootstrap fails.
  const { data: preferences } = useQuery({
    queryKey: ['preferences'],
    queryFn: () => ipc.getPreferences(),
    enabled: bootstrapError,
  });

  const { data: traySummary } = useQuery({
    queryKey: [TRAY_SUMMARY_QUERY_KEY, tzOffsetMinutes],
    queryFn: () => ipc.getTraySummary(tzOffsetMinutes),
    refetchInterval: windowVisible ? CLOCK_REFRESH_MS : false,
  });

  // Sync persisted preferences once on bootstrap, then reveal the hidden main window
  useEffect(() => {
    if (!bootstrap?.preferences || hydratedPrefsRef.current) return;
    hydratedPrefsRef.current = true;
    const p = bootstrap.preferences;
    setCurrency(p.currency);
    setUsdToCnyRate(p.usd_to_cny_rate);
    const savedTheme = normalizeThemeMode(p.theme);
    hydrateThemeFromBackend(savedTheme);
    queryClient.setQueryData<AppPreferences>(['preferences'], (prev) => prev ?? p);
  }, [bootstrap, queryClient, setCurrency, setUsdToCnyRate]);

  useEffect(() => {
    if (revealedMainRef.current) return;
    if (!bootstrap?.preferences && !bootstrapError) return;
    revealedMainRef.current = true;
    if (typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function') {
      const rafId = window.requestAnimationFrame(() => {
        void ipc.revealMainWindow();
      });
      return () => window.cancelAnimationFrame(rafId);
    }
    void ipc.revealMainWindow();
    return undefined;
  }, [bootstrap, bootstrapError]);

  // Put the translucent system material behind the workspace (the auxiliary windows keep theirs)
  useEffect(() => {
    if (!isTauriRuntime()) return;
    void syncWindowMaterial();
    return watchSystemTransparency();
  }, []);

  // Subscribe to backend live ingestion, preference sync, and navigation events
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const usageRefresher = createUsageRefresher(queryClient, {
      isHidden: () =>
        !windowVisibleRef.current ||
        (typeof document !== 'undefined' && document.visibilityState === 'hidden'),
    });
    usageRefresherRef.current = usageRefresher;
    unlisteners.push(() => {
      usageRefresherRef.current = null;
      usageRefresher.dispose();
    });

    // `listen` resolves asynchronously; if the effect is torn down first, drop
    // the late subscription immediately instead of leaking it.
    const subscribe = <T,>(event: string, handler: EventCallback<T>) => {
      void listen<T>(event, handler)
        .then((unlisten) => {
          if (disposed) {
            unlisten();
          } else {
            unlisteners.push(unlisten);
          }
        })
        .catch(() => {});
    };

    subscribe('usage-updated', () => {
      if (windowVisibleRef.current) {
        useWorkspaceStore.getState().bumpLivePulseSeq();
      }
      usageRefresher.schedule();
    });

    subscribe<AppPreferences>('preferences-updated', (event) => {
      const incoming = event.payload;
      if (!incoming) return;
      if (inFlightPrefsWritesRef.current > 0) {
        return;
      }
      hydratedPrefsRef.current = true;
      applyPreferencesToStoreAndCaches(queryClient, incoming);
    });

    subscribe<WorkspaceNavigatePayload>('navigate-workspace', (event) => {
      const payload = event.payload;
      if (!payload) return;
      // `speed` was merged into the 模型对比 page in v0.4.6.
      const requestedPage = payload.page === 'speed' ? 'models' : payload.page;
      if (requestedPage && VALID_NAV_PAGES.includes(requestedPage as NavPage)) {
        setActivePage(requestedPage as NavPage);
      }
      if (payload.provider_id !== undefined) {
        setProviderFilter(payload.provider_id || 'all');
      }
    });

    return () => {
      disposed = true;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, [queryClient, setActivePage, setProviderFilter]);

  const autoCheckUpdates =
    (preferences ?? bootstrap?.preferences)?.auto_check_updates ?? true;

  // Periodic quiet background check for signed desktop releases (offline-safe)
  useEffect(() => {
    if (!autoCheckUpdates || !isTauriRuntime()) {
      return;
    }
    const startupTimer = window.setTimeout(() => {
      void checkForUpdates(false);
    }, 10_000);
    const periodicTimer = window.setInterval(() => {
      void checkForUpdates(false);
    }, 12 * 60 * 60 * 1000);

    return () => {
      window.clearTimeout(startupTimer);
      window.clearInterval(periodicTimer);
    };
  }, [autoCheckUpdates]);

  const applyPreferencesOptimistically = useCallback(
    (patch: Partial<AppPreferences>): AppPreferences | null => {
      hydratedPrefsRef.current = true;
      latestPrefsWriteIdRef.current += 1;

      if (patch.theme !== undefined) {
        const normalized = normalizeThemeMode(patch.theme);
        setTheme(normalized);
        syncDocumentAndNativeTheme(normalized);
      }
      if (patch.currency !== undefined) {
        setCurrency(patch.currency);
      }
      if (patch.usd_to_cny_rate !== undefined) {
        setUsdToCnyRate(patch.usd_to_cny_rate);
      }

      void queryClient.cancelQueries({ queryKey: ['preferences'] });
      void queryClient.cancelQueries({ queryKey: ['bootstrap'] });

      const currentPrefs =
        queryClient.getQueryData<AppPreferences>(['preferences']) ??
        queryClient.getQueryData<BootstrapState>(['bootstrap'])?.preferences;

      if (!currentPrefs) {
        return null;
      }

      const nextPrefs: AppPreferences = {
        ...currentPrefs,
        ...patch,
        theme: patch.theme !== undefined ? normalizeThemeMode(patch.theme) : currentPrefs.theme,
      };

      queryClient.setQueryData<AppPreferences>(['preferences'], nextPrefs);
      queryClient.setQueryData<BootstrapState>(['bootstrap'], (prev) =>
        prev ? { ...prev, preferences: nextPrefs } : prev
      );
      if (patch.device_display_name !== undefined) {
        syncDeviceNameInCaches(queryClient, nextPrefs.device_display_name);
      }

      if (patch.currency !== undefined || patch.usd_to_cny_rate !== undefined) {
        updateTraySummaryCurrencyCache(queryClient, nextPrefs.currency, nextPrefs.usd_to_cny_rate);
      }

      return nextPrefs;
    },
    [queryClient, setCurrency, setTheme, setUsdToCnyRate]
  );

  const applyAndPersistPreferences = useCallback(
    async (patch: Partial<AppPreferences>): Promise<AppPreferences> => {
      let nextPrefs = applyPreferencesOptimistically(patch);
      if (!nextPrefs) {
        const fetched = await ipc.getPreferences();
        nextPrefs = {
          ...fetched,
          ...patch,
          theme: patch.theme !== undefined ? normalizeThemeMode(patch.theme) : fetched.theme,
        };
        applyPreferencesToStoreAndCaches(queryClient, nextPrefs);
        latestPrefsWriteIdRef.current += 1;
      }

      const writeId = latestPrefsWriteIdRef.current;
      inFlightPrefsWritesRef.current += 1;
      try {
        const saved = await ipc.updatePreferences(nextPrefs);
        if (writeId === latestPrefsWriteIdRef.current) {
          applyPreferencesToStoreAndCaches(queryClient, saved);
        }
        if (patch.device_display_name !== undefined) {
          void queryClient.invalidateQueries({ queryKey: ['devices'] });
        }
        return saved;
      } finally {
        inFlightPrefsWritesRef.current = Math.max(0, inFlightPrefsWritesRef.current - 1);
      }
    },
    [applyPreferencesOptimistically, queryClient]
  );

  const applyAndPersistTheme = useCallback(
    (nextTheme: ThemeMode) => {
      void applyAndPersistPreferences({ theme: nextTheme });
    },
    [applyAndPersistPreferences]
  );

  const applyAndPersistCurrency = useCallback(
    (nextCurrency: CurrencyCode) => {
      void applyAndPersistPreferences({ currency: nextCurrency });
    },
    [applyAndPersistPreferences]
  );

  // The scroll container outlives the page inside it, so each page has to start at the top.
  useLayoutEffect(() => {
    mainRef.current?.scrollTo?.({ top: 0 });
  }, [activePage]);

  const scanMutation = useMutation({
    mutationFn: () => ipc.triggerScanNow(),
    onSuccess: async () => {
      useWorkspaceStore.getState().bumpLivePulseSeq();
      await queryClient.invalidateQueries({
        predicate: (query) => query.queryKey[0] !== 'bg-image-data-url',
      });
    },
  });

  const activePreferences = preferences ?? bootstrap?.preferences ?? null;
  const backgroundImage = useBackgroundImage(activePreferences);
  const [backdropConfig] = useBackdropConfig();
  const activePresetId = !backgroundImage ? backdropConfig.presetId : null;
  const hasBackdrop = Boolean(backgroundImage || activePresetId);
  const backdropSurfaceVars = hasBackdrop
    ? computeBackdropSurfaceVars(resolvedTheme, backdropConfig.cardOpacity)
    : undefined;

  const renderPage = () => {
    switch (activePage) {
      case 'overview':
        return <OverviewPage />;
      case 'trends':
        return <TrendsPage />;
      case 'monthly':
        return <MonthlyPage />;
      case 'models':
        return <ModelsComparePage />;
      case 'subscriptions':
        return <SubscriptionsPage />;
      case 'sources':
        return <DataSourcesPage />;
      case 'preferences':
        return (
          <PreferencesPage
            onApplyTheme={applyAndPersistTheme}
            onPreviewPreferences={applyPreferencesOptimistically}
            onPersistPreferences={applyAndPersistPreferences}
          />
        );
    }
  };

  return (
    <div
      data-backdrop={hasBackdrop ? 'image' : undefined}
      className="relative h-screen w-screen flex flex-col overflow-hidden"
      style={{
        backgroundColor: 'var(--canvas-tint)',
        color: 'var(--text-primary)',
        ...backdropSurfaceVars,
      }}
    >
      {hasBackdrop ? (
        <WorkspaceBackdrop
          src={backgroundImage}
          presetId={activePresetId}
          config={backdropConfig}
        />
      ) : (
        backgroundImage === null && <AmbientGlow page={activePage} />
      )}

      <div className="relative z-10 flex flex-col flex-1 min-h-0">
        <TitleBar
          collectorWatching={bootstrap?.collector_watching ?? false}
          isScanning={scanMutation.isPending}
          floatingEnabled={activePreferences?.floating_window_enabled ?? false}
          onScanNow={() => scanMutation.mutate()}
          onPersistCurrency={applyAndPersistCurrency}
          onPersistTheme={applyAndPersistTheme}
        />

        <div className="flex flex-1 min-h-0">
          <Sidebar traySummary={traySummary} />
          <main ref={mainRef} className="content-sheet flex-1 min-w-0 mr-2.5 mb-2.5 overflow-y-auto pl-7 pr-6 pt-6 pb-8 [scrollbar-gutter:stable]">
            <CliAuthAlertBar
              providers={bootstrap?.providers ?? []}
              onRecoverAuth={openAuthModal}
            />
            <div key={activePage} className="page-transition-enter mx-auto max-w-[1480px]">
              <Suspense fallback={null}>{renderPage()}</Suspense>
            </div>
          </main>
        </div>
      </div>

      {authModalProviderId !== null && (
        <Suspense fallback={null}>
          <ProviderAuthModal
            providerId={authModalProviderId}
            onClose={closeAuthModal}
          />
        </Suspense>
      )}
    </div>
  );
}

export default App;
