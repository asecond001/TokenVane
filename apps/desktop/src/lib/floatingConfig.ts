import { useEffect, useState } from 'react';

/** Building blocks the floating monitor can show, in user-chosen order. */
export type FloatingModuleId =
  | 'tokens'
  | 'cost'
  | 'speed'
  | 'requests'
  | 'cache'
  | 'sessions'
  | 'quotas'
  | 'pulse'
  | 'providers'
  | 'models';

export type FloatingModuleKind = 'stat' | 'panel';

export interface FloatingModuleMeta {
  id: FloatingModuleId;
  label: string;
  /** `stat` modules render in the top metric strip; `panel` modules in the grid below. */
  kind: FloatingModuleKind;
  /** Whether the module needs the (heavier) today overview query. */
  needsOverview: boolean;
}

export const FLOATING_MODULES: ReadonlyArray<FloatingModuleMeta> = [
  { id: 'tokens', label: 'Token 用量', kind: 'stat', needsOverview: false },
  { id: 'cost', label: '等效费用', kind: 'stat', needsOverview: false },
  { id: 'speed', label: '生成速率', kind: 'stat', needsOverview: false },
  { id: 'requests', label: '请求次数', kind: 'stat', needsOverview: false },
  { id: 'cache', label: '缓存命中', kind: 'stat', needsOverview: true },
  { id: 'quotas', label: '订阅配额', kind: 'panel', needsOverview: false },
  { id: 'sessions', label: '活跃会话', kind: 'panel', needsOverview: false },
  { id: 'pulse', label: '今日脉搏', kind: 'panel', needsOverview: true },
  { id: 'providers', label: '提供商占比', kind: 'panel', needsOverview: false },
  { id: 'models', label: '主力模型', kind: 'panel', needsOverview: true },
];

const MODULE_IDS: ReadonlySet<string> = new Set(FLOATING_MODULES.map((m) => m.id));

export function floatingModuleMeta(id: FloatingModuleId): FloatingModuleMeta {
  return FLOATING_MODULES.find((m) => m.id === id) ?? FLOATING_MODULES[0];
}

export interface FloatingWindowConfig {
  /** Enabled modules, in display order. Never empty. */
  modules: FloatingModuleId[];
  opacity: number;
  compact: boolean;
}

const STORAGE_KEY = 'tokenvane.floating_config.v1';
const QUOTA_SIZE_STORAGE_KEY = 'tokenvane.floating_quota_size.v1';
const CUSTOM_EVENT_NAME = 'tokenvane:floating-config-changed';

export const DEFAULT_FLOATING_MODULES: ReadonlyArray<FloatingModuleId> = [
  'tokens',
  'cost',
  'speed',
  'requests',
  'quotas',
  'sessions',
  'pulse',
  'providers',
];

export const DEFAULT_FLOATING_CONFIG: FloatingWindowConfig = {
  modules: [...DEFAULT_FLOATING_MODULES],
  opacity: 0.88,
  compact: false,
};

/** Pre-0.4.6 boolean toggles, migrated into `modules`. */
interface LegacyFloatingFlags {
  showTokens?: boolean;
  showCost?: boolean;
  showSpeed?: boolean;
  showSession?: boolean;
  showSubscriptions?: boolean;
  sizePreset?: string;
}

type RawFloatingConfig = Partial<FloatingWindowConfig> & LegacyFloatingFlags;

/** Saved with the config since quotas come first; older saves are reordered once. */
const LAYOUT_VERSION = 2;

/** Moves enabled quotas in front of the other panels; the rest keeps the user's order. */
function putQuotasFirst(modules: ReadonlyArray<FloatingModuleId>): FloatingModuleId[] {
  if (!modules.includes('quotas')) return [...modules];
  const rest: FloatingModuleId[] = modules.filter((id) => id !== 'quotas');
  const firstPanel = rest.findIndex((id) => floatingModuleMeta(id).kind === 'panel');
  rest.splice(firstPanel < 0 ? rest.length : firstPanel, 0, 'quotas');
  return rest;
}

function migrateLegacyModules(raw: LegacyFloatingFlags): FloatingModuleId[] | null {
  const hasLegacy =
    raw.showTokens !== undefined ||
    raw.showCost !== undefined ||
    raw.showSpeed !== undefined ||
    raw.showSession !== undefined ||
    raw.showSubscriptions !== undefined;
  if (!hasLegacy) return null;
  const out: FloatingModuleId[] = [];
  if (raw.showTokens ?? true) out.push('tokens');
  if (raw.showCost ?? true) out.push('cost');
  if (raw.showSpeed ?? true) out.push('speed');
  if (raw.showSession ?? true) out.push('sessions');
  if (raw.showSubscriptions ?? true) out.push('quotas');
  return out;
}

export function normalizeFloatingConfig(
  raw: RawFloatingConfig | null | undefined
): FloatingWindowConfig {
  let modules: FloatingModuleId[];
  if (Array.isArray(raw?.modules)) {
    const seen = new Set<string>();
    modules = raw.modules.filter((id): id is FloatingModuleId => {
      if (typeof id !== 'string' || !MODULE_IDS.has(id) || seen.has(id)) return false;
      seen.add(id);
      return true;
    });
  } else {
    modules = (raw && migrateLegacyModules(raw)) ?? [...DEFAULT_FLOATING_MODULES];
  }
  // Ensure at least one module remains visible.
  if (modules.length === 0) modules = ['tokens'];

  const rawOpacity =
    typeof raw?.opacity === 'number' && Number.isFinite(raw.opacity)
      ? raw.opacity
      : DEFAULT_FLOATING_CONFIG.opacity;
  const opacity = Math.min(1, Math.max(0.55, rawOpacity));
  const compact = typeof raw?.compact === 'boolean' ? raw.compact : raw?.sizePreset === 'compact';

  return { modules, opacity, compact };
}

export function isModuleEnabled(cfg: FloatingWindowConfig, id: FloatingModuleId): boolean {
  return cfg.modules.includes(id);
}

/** Toggles a module on (appended at the end) or off; keeps at least one module. */
export function toggleFloatingModule(
  modules: ReadonlyArray<FloatingModuleId>,
  id: FloatingModuleId
): FloatingModuleId[] {
  if (modules.includes(id)) {
    const next = modules.filter((m) => m !== id);
    return next.length > 0 ? next : [...modules];
  }
  return [...modules, id];
}

/** Moves an enabled module one slot earlier (`-1`) or later (`+1`). */
export function moveFloatingModule(
  modules: ReadonlyArray<FloatingModuleId>,
  id: FloatingModuleId,
  delta: -1 | 1
): FloatingModuleId[] {
  const idx = modules.indexOf(id);
  const target = idx + delta;
  if (idx < 0 || target < 0 || target >= modules.length) return [...modules];
  const next = [...modules];
  [next[idx], next[target]] = [next[target], next[idx]];
  return next;
}

export function loadFloatingConfig(): FloatingWindowConfig {
  if (typeof window === 'undefined' || !window.localStorage) {
    return normalizeFloatingConfig(DEFAULT_FLOATING_CONFIG);
  }
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) {
      return normalizeFloatingConfig(DEFAULT_FLOATING_CONFIG);
    }
    const saved = JSON.parse(raw) as RawFloatingConfig & { layout?: number };
    const config = normalizeFloatingConfig(saved);
    return saved.layout === LAYOUT_VERSION
      ? config
      : { ...config, modules: putQuotasFirst(config.modules) };
  } catch {
    return normalizeFloatingConfig(DEFAULT_FLOATING_CONFIG);
  }
}

export function saveFloatingConfig(patch: Partial<FloatingWindowConfig>): FloatingWindowConfig {
  const current = loadFloatingConfig();
  const next = normalizeFloatingConfig({ ...current, ...patch });
  if (typeof window !== 'undefined' && window.localStorage) {
    try {
      window.localStorage.setItem(STORAGE_KEY, JSON.stringify({ ...next, layout: LAYOUT_VERSION }));
    } catch {
      // Ignore storage quota restrictions
    }
    window.dispatchEvent(new CustomEvent(CUSTOM_EVENT_NAME, { detail: next }));
  }
  return next;
}

/** Wide windows lay panels out in this many columns. */
export function floatingPanelColumns(width: number): number {
  if (width >= 760) return 3;
  if (width >= 470) return 2;
  return 1;
}

/** Metric cells per row in the top stat strip. */
export function floatingStatsPerRow(width: number, statCount: number): number {
  const perRow = width >= 380 ? 4 : width >= 300 ? 3 : width >= 190 ? 2 : 1;
  return Math.max(1, Math.min(Math.max(1, statCount), perRow));
}

/** Pixel budget of the expanded floating layout (kept in sync with the page markup). */
export const FLOATING_LAYOUT = {
  /** Header bar incl. bottom padding + hairline. */
  header: 28,
  /** Vertical root padding + 2px outer border for regular / tight windows. */
  padding: 26,
  paddingTight: 22,
  /** Stat strip vertical padding, added once when any stat row shows. */
  statStripPadding: 12,
  /** Stat row height (label + value + inter-row gap). */
  statRow: 44,
  /** Panel chrome: top/bottom padding + border + title + gap. */
  panelChrome: 30,
  /** Share/list row height incl. gap. */
  listRow: 25,
  /** A session takes two lines incl. padding + gap. */
  sessionRow: 37,
  /** Minimum height before active sessions appear below a full quota list. */
  sessionMinAfterQuotas: 96,
  /** Quota title row (incl. border + top padding), provider header and window row. */
  quotaChrome: 26,
  quotaGroup: 24,
  quotaWindow: 20,
  /** A short window still shows one quota (or the empty-quota hint). */
  quotaMin: 56,
} as const;

export interface FloatingPanelRow {
  /** Panels side by side, in user order. Quotas always have a row of their own. */
  panels: FloatingModuleId[];
  height: number;
}

export interface FloatingLayout {
  statsPerRow: number;
  /** Stat modules that fit, in user order. */
  stats: FloatingModuleId[];
  /** Panel rows that fit, in user order. */
  rows: FloatingPanelRow[];
  tight: boolean;
}

/** List entries that fit a panel of this height. */
export function floatingListRows(id: FloatingModuleId, height: number): number {
  const L = FLOATING_LAYOUT;
  const row = id === 'sessions' ? L.sessionRow : L.listRow;
  return Math.max(1, Math.min(10, Math.floor((height - L.panelChrome) / row)));
}

function panelRows(panelIds: ReadonlyArray<FloatingModuleId>, columns: number): FloatingModuleId[][] {
  const rows: FloatingModuleId[][] = [];
  let open: FloatingModuleId[] | null = null;
  for (const id of panelIds) {
    if (id === 'quotas') {
      rows.push([id]);
      open = null;
    } else if (open && open.length < columns) {
      open.push(id);
    } else {
      open = [id];
      rows.push(open);
    }
  }
  return rows;
}

function minRowHeight(row: ReadonlyArray<FloatingModuleId>, hasQuotas: boolean): number {
  const L = FLOATING_LAYOUT;
  if (row.includes('sessions')) {
    return hasQuotas ? L.sessionMinAfterQuotas : L.panelChrome + L.sessionRow;
  }
  return L.panelChrome + L.listRow;
}

/** What the quota list wants to show without scrolling. */
export interface QuotaContentSize {
  groups: number;
  windows: number;
  /** Measured intrinsic height of the rendered quota panel in CSS pixels, when known. */
  naturalHeight?: number;
}

/** Persists the floating monitor's latest quota size so Preferences can size toggles accurately. */
export function saveLastFloatingQuotaSize(quota: QuotaContentSize): void {
  if (typeof window === 'undefined' || !window.localStorage) return;
  try {
    window.localStorage.setItem(QUOTA_SIZE_STORAGE_KEY, JSON.stringify(quota));
  } catch {
    // Ignore storage quota restrictions
  }
}

export function loadLastFloatingQuotaSize(): QuotaContentSize | undefined {
  if (typeof window === 'undefined' || !window.localStorage) return undefined;
  try {
    const raw = window.localStorage.getItem(QUOTA_SIZE_STORAGE_KEY);
    if (!raw) return undefined;
    const parsed = JSON.parse(raw) as Partial<QuotaContentSize>;
    if (
      typeof parsed.groups === 'number' &&
      Number.isFinite(parsed.groups) &&
      typeof parsed.windows === 'number' &&
      Number.isFinite(parsed.windows)
    ) {
      const naturalHeight =
        typeof parsed.naturalHeight === 'number' &&
        Number.isFinite(parsed.naturalHeight) &&
        parsed.naturalHeight > 0
          ? parsed.naturalHeight
          : undefined;
      return { groups: parsed.groups, windows: parsed.windows, naturalHeight };
    }
  } catch {
    // Ignore malformed storage entries
  }
  return undefined;
}

/** Vertical room needed to display every current quota row without scrolling. */
export function quotaNaturalHeight(quota: QuotaContentSize = { groups: 0, windows: 0 }): number {
  const L = FLOATING_LAYOUT;
  if (
    typeof quota.naturalHeight === 'number' &&
    Number.isFinite(quota.naturalHeight) &&
    quota.naturalHeight > 0
  ) {
    return Math.max(L.quotaMin, Math.ceil(quota.naturalHeight));
  }
  if (quota.groups <= 0 && quota.windows <= 0) {
    return L.quotaMin;
  }
  return Math.max(
    L.quotaMin,
    L.quotaChrome + quota.groups * L.quotaGroup + quota.windows * L.quotaWindow
  );
}

/**
 * Decides which modules fit the current window size. Quotas get all the room they need to display
 * completely before additional stat rows or other panels are admitted, so a medium window never
 * clips the quota list just to squeeze active sessions below it; modules that do not fit are
 * dropped from the end instead of being squashed into unreadable slivers.
 */
export function computeFloatingLayout(
  modules: ReadonlyArray<FloatingModuleId>,
  width: number,
  height: number,
  quota: QuotaContentSize = { groups: 0, windows: 0 }
): FloatingLayout {
  const L = FLOATING_LAYOUT;
  const statIds = modules.filter((id) => floatingModuleMeta(id).kind === 'stat');
  const panelIds = modules.filter((id) => floatingModuleMeta(id).kind === 'panel');
  const tight = width < 255 || height < 185;
  const available = Math.max(0, height - L.header - (tight ? L.paddingTight : L.padding));
  const hasQuotas = panelIds.includes('quotas');
  const quotaTarget = hasQuotas ? quotaNaturalHeight(quota) : 0;

  const statsPerRow = floatingStatsPerRow(width, statIds.length);
  const statRowsNeeded = statIds.length > 0 ? Math.ceil(statIds.length / statsPerRow) : 0;
  // The first stat row always shows (it is the point of the window); further stat rows appear only
  // once they fit alongside the full quota list.
  const statRowsFit =
    statRowsNeeded === 0
      ? 0
      : Math.min(
          statRowsNeeded,
          Math.max(1, Math.floor((available - quotaTarget - L.statStripPadding) / L.statRow))
        );
  const stats = statIds.slice(0, statRowsFit * statsPerRow);
  const statsHeight = statRowsFit > 0 ? L.statStripPadding + statRowsFit * L.statRow : 0;

  let spare = Math.max(0, available - statsHeight);
  const candidates = panelRows(panelIds, floatingPanelColumns(width));
  // Reserve full natural height for quotas first; if quotas are enabled and cannot fit in full
  // (including when spare < quotaMin), do not admit any secondary panels until the window grows.
  const quotaHeight = hasQuotas && spare >= L.quotaMin ? Math.min(quotaTarget, spare) : 0;
  spare -= quotaHeight;
  let full = hasQuotas && quotaHeight < quotaTarget;
  const rows: FloatingPanelRow[] = [];
  for (const panels of candidates) {
    if (panels.includes('quotas')) {
      if (quotaHeight > 0) rows.push({ panels, height: quotaHeight });
      continue;
    }
    const rowHeight = minRowHeight(panels, hasQuotas);
    if (!full && spare >= rowHeight) {
      rows.push({ panels, height: rowHeight });
      spare -= rowHeight;
    } else {
      full = true;
    }
  }

  // If only quotas are shown, give them the full panel area; otherwise quotas already have their
  // complete natural height and the other rows share the remaining vertical space.
  const quotaRow = rows.find((row) => row.panels.includes('quotas'));
  const others = rows.filter((row) => row !== quotaRow);
  if (quotaRow && others.length === 0) {
    quotaRow.height += spare;
    spare = 0;
  } else if (others.length > 0) {
    for (const row of others) row.height += spare / others.length;
  }

  return { statsPerRow, stats, rows, tight };
}

export function computeFloatingDimensions(
  cfg: FloatingWindowConfig,
  currentWidth = 304,
  quota?: QuotaContentSize
): {
  width: number;
  height: number;
} {
  const width = Math.min(960, Math.max(220, Math.round(currentWidth || 304)));
  if (cfg.compact) {
    return { width: Math.max(260, width), height: 52 };
  }
  const stats = cfg.modules.filter((id) => floatingModuleMeta(id).kind === 'stat').length;
  const panels = cfg.modules.filter((id) => floatingModuleMeta(id).kind === 'panel');
  const L = FLOATING_LAYOUT;
  let height = L.header + L.padding;
  if (stats > 0) {
    height += L.statStripPadding + Math.ceil(stats / floatingStatsPerRow(width, stats)) * L.statRow;
  }
  const hasQuotas = panels.includes('quotas');
  const quotaSize = quota ? Math.max(120, quotaNaturalHeight(quota)) : 150;
  for (const row of panelRows(panels, floatingPanelColumns(width))) {
    height += row.includes('quotas') ? quotaSize : Math.max(92, minRowHeight(row, hasQuotas));
  }
  return { width, height: Math.min(900, Math.max(96, height)) };
}

export function useFloatingConfig(): [
  FloatingWindowConfig,
  (patch: Partial<FloatingWindowConfig>) => FloatingWindowConfig,
] {
  const [config, setConfig] = useState<FloatingWindowConfig>(() => loadFloatingConfig());

  useEffect(() => {
    if (typeof window === 'undefined') return;
    const onStorage = (e: StorageEvent) => {
      if (!e.key || e.key === STORAGE_KEY) {
        setConfig(loadFloatingConfig());
      }
    };
    const onCustom = (e: Event) => {
      const ce = e as CustomEvent<FloatingWindowConfig>;
      setConfig(ce.detail ? normalizeFloatingConfig(ce.detail) : loadFloatingConfig());
    };
    window.addEventListener('storage', onStorage);
    window.addEventListener(CUSTOM_EVENT_NAME, onCustom);
    return () => {
      window.removeEventListener('storage', onStorage);
      window.removeEventListener(CUSTOM_EVENT_NAME, onCustom);
    };
  }, []);

  const update = (patch: Partial<FloatingWindowConfig>) => {
    const saved = saveFloatingConfig(patch);
    setConfig(saved);
    return saved;
  };

  return [config, update];
}
