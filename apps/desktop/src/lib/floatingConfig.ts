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
  /** Vertical root padding (top + bottom) for regular / tight windows. */
  padding: 24,
  paddingTight: 20,
  /** Stat strip vertical padding, added once when any stat row shows. */
  statStripPadding: 12,
  statRow: 52,
  /** Panel chrome: top/bottom padding + title + spacing. */
  panelChrome: 30,
  listRow: 26,
  /** A session takes two lines. */
  sessionRow: 34,
  /** Quota title row, provider header and window row. */
  quotaChrome: 26,
  quotaGroup: 23,
  quotaWindow: 19,
  /** Room for a provider with two windows; the list scrolls beyond that. */
  quotaRoom: 87,
  /** A short window still shows one quota. */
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

function minRowHeight(row: ReadonlyArray<FloatingModuleId>): number {
  const L = FLOATING_LAYOUT;
  return L.panelChrome + (row.includes('sessions') ? L.sessionRow : L.listRow);
}

/** What the quota list wants to show without scrolling. */
export interface QuotaContentSize {
  groups: number;
  windows: number;
}

/**
 * Decides which modules fit the current window size. Quotas get their room first, then the other
 * modules in the user's order; those that no longer fit are dropped from the end, so a small window
 * shows fewer modules at full legibility instead of squashing all of them into unreadable slivers.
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
  const available = height - L.header - (tight ? L.paddingTight : L.padding);
  const quotaReserve = panelIds.includes('quotas') ? L.quotaRoom : 0;

  const statsPerRow = floatingStatsPerRow(width, statIds.length);
  const statRowsNeeded = Math.ceil(statIds.length / statsPerRow);
  // The first stat row always shows (it is the point of the window); more rows only when they fit
  // next to the quotas.
  const statRowsFit = Math.min(
    statRowsNeeded,
    Math.max(1, Math.floor((available - quotaReserve - L.statStripPadding) / L.statRow))
  );
  const stats = statIds.slice(0, statRowsFit * statsPerRow);
  const statsHeight = statRowsFit > 0 ? L.statStripPadding + statRowsFit * L.statRow : 0;

  let spare = Math.max(0, available - statsHeight);
  const candidates = panelRows(panelIds, floatingPanelColumns(width));
  const quotaHeight = spare >= L.quotaMin ? Math.min(quotaReserve, spare) : 0;
  spare -= quotaHeight;
  let full = false;
  const rows: FloatingPanelRow[] = [];
  for (const panels of candidates) {
    if (panels.includes('quotas')) {
      if (quotaHeight > 0) rows.push({ panels, height: quotaHeight });
      continue;
    }
    const rowHeight = minRowHeight(panels);
    if (!full && spare >= rowHeight) {
      rows.push({ panels, height: rowHeight });
      spare -= rowHeight;
    } else {
      full = true;
    }
  }

  // Quotas grow until everything is visible, the other rows share what is left.
  const quotaRow = rows.find((row) => row.panels.includes('quotas'));
  const others = rows.filter((row) => row !== quotaRow);
  if (quotaRow) {
    const natural = L.quotaChrome + quota.groups * L.quotaGroup + quota.windows * L.quotaWindow;
    const extra =
      others.length === 0 ? spare : Math.min(spare, Math.max(0, natural - quotaRow.height));
    quotaRow.height += extra;
    spare -= extra;
  }
  for (const row of others) row.height += spare / others.length;

  return { statsPerRow, stats, rows, tight };
}

export function computeFloatingDimensions(
  cfg: FloatingWindowConfig,
  currentWidth = 304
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
  for (const row of panelRows(panels, floatingPanelColumns(width))) {
    height += row.includes('quotas') ? 150 : 92;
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
