import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  AnalyticsFilter,
  AppPreferences,
  BalanceRefreshOutcome,
  BootstrapState,
  CatalogSyncResult,
  CliLoginSessionStatus,
  CloudSyncProvisionInput,
  CloudSyncProvisionResult,
  CloudSyncProvisionStep,
  CustomProviderRule,
  CustomRuleTestResult,
  DeviceRecord,
  ExportReportResult,
  IngestionCursor,
  ModelPricingEntry,
  ModelStatsReport,
  MonthlyQuery,
  MonthlyReport,
  ObservedRateLimitWindow,
  OfficialApiReconcileResult,
  OverviewReport,
  PaygAccount,
  PaygAccountStatus,
  ProviderBalanceSnapshot,
  ProviderConfig,
  MergedSubscriptionSnapshot,
  RemoteSubscriptionSnapshot,
  ScanReport,
  SpeedLatencyReport,
  SubscriptionPlan,
  SubscriptionPlanStatus,
  SubscriptionPlanTemplate,
  SyncEnvelopeV1,
  SyncPairingBundle,
  SyncPairingConnectResult,
  SyncPairingPreview,
  SyncRunReport,
  SyncStatusView,
  TraySummary,
  TrendsQuery,
  TrendsReport,
  WindowMaterialState,
} from '../types/ipc';

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && Boolean(window.__TAURI_INTERNALS__);
}

/** Rust `IpcError { code, message }` surfaced as a real `Error` so UI handlers can read `.message`. */
export class IpcCallError extends Error {
  readonly code: string;
  readonly command: string;

  constructor(command: string, code: string, message: string) {
    super(message);
    this.name = 'IpcCallError';
    this.code = code;
    this.command = command;
  }
}

export function toIpcCallError(command: string, raw: unknown): Error {
  if (raw instanceof Error) {
    return raw;
  }
  if (typeof raw === 'string' && raw.trim()) {
    return new IpcCallError(command, 'IPC_ERROR', raw.trim());
  }
  if (raw !== null && typeof raw === 'object') {
    const record = raw as Record<string, unknown>;
    const message = typeof record.message === 'string' ? record.message.trim() : '';
    const code = typeof record.code === 'string' ? record.code : 'IPC_ERROR';
    if (message) {
      return new IpcCallError(command, code, message);
    }
    return new IpcCallError(command, code, `${command} 调用异常（${code}）`);
  }
  return new IpcCallError(command, 'IPC_ERROR', `${command} 调用异常`);
}

async function callIpc<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauriRuntime()) {
    const { buildPreviewFallback } = await import('./ipcPreviewFallback');
    return buildPreviewFallback<T>(command, args);
  }
  try {
    return await invoke<T>(command, args);
  } catch (raw: unknown) {
    throw toIpcCallError(command, raw);
  }
}

/** Subscribe to the floating monitor being shown / hidden (no-op outside Tauri). */
export async function onFloatingVisibilityChanged(
  handler: (visible: boolean) => void
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<boolean>('floating-visibility-changed', (event) => {
    handler(event.payload === true);
  });
}

/** Subscribe to the main window being shown / hidden / minimized (no-op outside Tauri). */
export async function onMainVisibilityChanged(
  handler: (visible: boolean) => void
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<boolean>('main-visibility-changed', (event) => {
    handler(event.payload === true);
  });
}

/** Subscribe to macOS accessibility changes that affect the window material (no-op outside Tauri). */
export async function onWindowMaterialSettingsChanged(handler: () => void): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen('window-material-settings-changed', () => handler());
}

/** Subscribe to the tray popup being shown / hidden (no-op outside Tauri). */
export async function onTrayVisibilityChanged(
  handler: (visible: boolean) => void
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<boolean>('tray-visibility-changed', (event) => {
    handler(event.payload === true);
  });
}

/** Subscribe to one-click Worker provisioning progress (no-op outside Tauri). */
export async function onCloudSyncProvisionProgress(
  handler: (step: CloudSyncProvisionStep) => void
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) {
    return () => {};
  }
  return listen<CloudSyncProvisionStep>('cloud-sync-provision-progress', (event) => {
    handler(event.payload);
  });
}

export const ipc = {
  getBootstrapState: (): Promise<BootstrapState> => callIpc('get_bootstrap_state'),

  getOverview: (filter: AnalyticsFilter): Promise<OverviewReport> =>
    callIpc('get_overview', { filter }),

  getTrends: (query: TrendsQuery): Promise<TrendsReport> =>
    callIpc('get_trends', { query }),

  getMonthly: (query: MonthlyQuery): Promise<MonthlyReport> =>
    callIpc('get_monthly', { query }),

  getModelsPricing: (filter: AnalyticsFilter): Promise<ModelStatsReport> =>
    callIpc('get_models_pricing', { filter }),

  upsertModelPricingOverride: (
    entry: ModelPricingEntry,
    recomputeHistory: boolean
  ): Promise<number> =>
    callIpc('upsert_model_pricing_override', {
      entry,
      recomputeHistory,
    }),

  deleteModelPricingOverride: (
    modelPattern: string,
    recomputeHistory: boolean
  ): Promise<number> =>
    callIpc('delete_model_pricing_override', {
      modelPattern,
      recomputeHistory,
    }),

  recomputeAllCosts: (): Promise<number> => callIpc('recompute_all_costs'),

  syncPricingAndRate: (force = false): Promise<CatalogSyncResult> =>
    callIpc('sync_pricing_and_rate', { force }),

  getSubscriptions: (): Promise<SubscriptionPlanStatus[]> => callIpc('get_subscriptions'),

  upsertSubscriptionPlan: (plan: SubscriptionPlan): Promise<void> =>
    callIpc('upsert_subscription_plan', { plan }),

  setSubscriptionPlanEnabled: (planId: string, enabled: boolean): Promise<void> =>
    callIpc('set_subscription_plan_enabled', { planId, enabled }),

  deleteSubscriptionPlan: (planId: string): Promise<void> =>
    callIpc('delete_subscription_plan', { planId }),

  getSubscriptionTemplates: (): Promise<SubscriptionPlanTemplate[]> =>
    callIpc('get_subscription_templates'),

  getObservedRateLimits: (): Promise<ObservedRateLimitWindow[]> =>
    callIpc('get_observed_rate_limits'),

  getSpeedLatency: (filter: AnalyticsFilter): Promise<SpeedLatencyReport> =>
    callIpc('get_speed_latency', { filter }),

  getTraySummary: (tzOffsetMinutes: number): Promise<TraySummary> =>
    callIpc('get_tray_summary', { tzOffsetMinutes }),

  getProviderConfigs: (): Promise<ProviderConfig[]> => callIpc('get_provider_configs'),

  updateProviderConfig: (config: ProviderConfig): Promise<void> =>
    callIpc('update_provider_config', { config }),

  getIngestionCursors: (): Promise<IngestionCursor[]> => callIpc('get_ingestion_cursors'),

  triggerScanNow: (): Promise<ScanReport> => callIpc('trigger_scan_now'),

  setProviderApiKey: (
    providerId: string,
    apiKey: string,
    verifyImmediately?: boolean
  ): Promise<void> =>
    callIpc('set_provider_api_key', { providerId, apiKey, verifyImmediately }),

  deleteProviderApiKey: (providerId: string): Promise<void> =>
    callIpc('delete_provider_api_key', { providerId }),

  reconcileProviderOfficialApi: (
    providerId: string,
    lookbackDays: number
  ): Promise<OfficialApiReconcileResult> =>
    callIpc('reconcile_provider_official_api', { providerId, lookbackDays }),

  getPreferences: (): Promise<AppPreferences> => callIpc('get_preferences'),

  updatePreferences: (prefs: AppPreferences): Promise<AppPreferences> =>
    callIpc('update_preferences', { prefs }),

  /** Stores the cropped picture and makes it the workspace background. */
  saveBackgroundImage: (bytes: Uint8Array): Promise<AppPreferences> =>
    callIpc('save_background_image', { bytes: Array.from(bytes) }),

  clearBackgroundImage: (): Promise<AppPreferences> => callIpc('clear_background_image'),

  getBackgroundImageDataUrl: (): Promise<string | null> =>
    callIpc('get_background_image_data_url'),

  exportMonthlyReport: (
    query: MonthlyQuery,
    format: 'csv' | 'json',
    savePath?: string | null
  ): Promise<ExportReportResult> =>
    callIpc('export_monthly_report', {
      query,
      format,
      savePath: savePath ?? null,
    }),

  /** Writes a user-chosen PNG (share receipt) to `savePath`; returns bytes written. */
  saveShareImage: (savePath: string, bytes: number[]): Promise<number> =>
    callIpc('save_share_image', { savePath, bytes }),

  previewSyncEnvelopeV1: (sinceWatermarkMs: number): Promise<SyncEnvelopeV1> =>
    callIpc('preview_sync_envelope_v1', { sinceWatermarkMs }),

  listCustomProviderRules: (): Promise<CustomProviderRule[]> =>
    callIpc('list_custom_provider_rules'),

  upsertCustomProviderRule: (rule: CustomProviderRule): Promise<CustomProviderRule[]> =>
    callIpc('upsert_custom_provider_rule', { rule }),

  deleteCustomProviderRule: (ruleId: string): Promise<CustomProviderRule[]> =>
    callIpc('delete_custom_provider_rule', { ruleId }),

  testCustomProviderSampleLine: (
    rule: CustomProviderRule,
    sampleLine: string
  ): Promise<CustomRuleTestResult> =>
    callIpc('test_custom_provider_sample_line', { rule, sampleLine }),

  getProviderBalances: (): Promise<ProviderBalanceSnapshot[]> =>
    callIpc('get_provider_balances'),

  refreshProviderBalance: (providerId: string): Promise<BalanceRefreshOutcome> =>
    callIpc('refresh_provider_balance', { providerId }),

  launchProviderCliLogin: (providerId: string): Promise<string> =>
    callIpc('launch_provider_cli_login', { providerId }),

  startProviderCliLogin: (providerId: string): Promise<CliLoginSessionStatus> =>
    callIpc('start_provider_cli_login', { providerId }),

  pollProviderCliLogin: (
    providerId: string,
    sessionId: string
  ): Promise<CliLoginSessionStatus> =>
    callIpc('poll_provider_cli_login', { providerId, sessionId }),

  submitProviderCliLoginCode: (
    providerId: string,
    sessionId: string,
    code: string
  ): Promise<CliLoginSessionStatus> =>
    callIpc('submit_provider_cli_login_code', { providerId, sessionId, code }),

  openProviderCliLoginUrl: (providerId: string): Promise<string> =>
    callIpc('open_provider_cli_login_url', { providerId }),

  cancelProviderCliLogin: (providerId?: string): Promise<void> =>
    callIpc('cancel_provider_cli_login', { providerId: providerId ?? null }),

  checkCodexCliAuth: (): Promise<boolean> => callIpc('check_codex_cli_auth'),

  getPaygAccounts: (tzOffsetMinutes?: number): Promise<PaygAccountStatus[]> =>
    callIpc('get_payg_accounts', {
      tzOffsetMinutes: tzOffsetMinutes ?? -new Date().getTimezoneOffset(),
    }),

  upsertPaygAccount: (account: PaygAccount): Promise<void> =>
    callIpc('upsert_payg_account', { account }),

  deletePaygAccount: (accountId: string): Promise<void> =>
    callIpc('delete_payg_account', { accountId }),

  listDevices: (): Promise<DeviceRecord[]> => callIpc('list_devices'),

  getSyncStatus: (): Promise<SyncStatusView> => callIpc('get_sync_status'),

  clearSyncCredentials: (): Promise<SyncStatusView> => callIpc('clear_sync_credentials'),

  saveCloudSyncSetup: (
    enabled: boolean,
    workerUrl: string | null,
    bearerToken: string | null,
    e2eeEnabled: boolean,
    e2eePassphrase: string | null
  ): Promise<SyncStatusView> =>
    callIpc('save_cloud_sync_setup', {
      enabled,
      workerUrl,
      bearerToken,
      e2eeEnabled,
      e2eePassphrase,
    }),

  provisionCloudSyncWorker: (
    input: CloudSyncProvisionInput
  ): Promise<CloudSyncProvisionResult> =>
    callIpc('provision_cloud_sync_worker', { input }),

  getSyncPairingBundle: (includePassphrase: boolean): Promise<SyncPairingBundle> =>
    callIpc('get_sync_pairing_bundle', { includePassphrase }),

  /** Validate a pairing link; `null` reads it from the system clipboard. */
  inspectSyncPairingLink: (link: string | null): Promise<SyncPairingPreview> =>
    callIpc('inspect_sync_pairing_link', { link }),

  connectSyncPairingLink: (link: string): Promise<SyncPairingConnectResult> =>
    callIpc('connect_sync_pairing_link', { link }),

  triggerCloudSyncNow: (): Promise<SyncRunReport> => callIpc('trigger_cloud_sync_now'),

  getRemoteSubscriptionSnapshots: (): Promise<RemoteSubscriptionSnapshot[]> =>
    callIpc('get_remote_subscription_snapshots'),
  getOtherAccountSubscriptions: (): Promise<MergedSubscriptionSnapshot[]> =>
    callIpc('get_other_account_subscriptions'),

  openMainWorkspace: (page?: string, providerId?: string | null): Promise<void> =>
    callIpc('open_main_workspace', {
      page: page ?? null,
      providerId: providerId ?? null,
    }),

  quitApplication: (): Promise<void> => callIpc('quit_application'),

  toggleFloatingWindow: (): Promise<boolean> => callIpc('toggle_floating_window'),

  getFloatingWindowVisible: (): Promise<boolean> => callIpc('get_floating_window_visible'),

  setFloatingWindowCompact: (
    compact: boolean,
    width?: number,
    height?: number
  ): Promise<void> =>
    callIpc(
      'set_floating_window_compact',
      width !== undefined && height !== undefined ? { compact, width, height } : { compact }
    ),

  revealMainWindow: (): Promise<void> => callIpc('reveal_main_window'),

  setWindowMaterial: (enabled: boolean): Promise<WindowMaterialState> =>
    callIpc('set_window_material', { enabled }),
};
