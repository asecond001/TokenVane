export interface SqlAdapter {
  exec<T extends Record<string, unknown> = Record<string, unknown>>(
    query: string,
    ...bindings: Array<string | number | null>
  ): T[];
}

export interface SyncHourlyDelta {
  provider_id: string;
  model_id: string;
  bucket_start_ms: number;
  request_count: number;
  observable_step_count: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  reasoning_tokens: number;
  estimated_cost_micro_usd: number;
  cache_saved_micro_usd: number;
  total_duration_ms: number;
  tps_sample_count: number;
  tps_sum: number;
  max_output_tps: number;
  updated_at_ms: number;
}

export interface SyncSubscriptionSnapshot {
  plan_id: string;
  provider_id: string;
  plan_name: string;
  window_id: string;
  window_label: string;
  used_percent: number;
  resets_at_ms: number | null;
  source: string;
  monthly_fee_micro_usd?: number;
  account_key?: string | null;
  observed_at_ms?: number | null;
  changed_at_ms?: number | null;
}

export interface SyncPaygSnapshot {
  account_id: string;
  provider_id: string;
  account_name: string;
  enabled: boolean;
  currency: string | null;
  total_balance_micro: number | null;
  granted_balance_micro: number | null;
  topped_up_balance_micro: number | null;
  remaining_manual_balance_micro_usd: number | null;
  monthly_budget_micro_usd: number | null;
  today_cost_micro_usd: number;
  month_cost_micro_usd: number;
  fetched_at_ms: number | null;
  updated_at_ms: number;
  account_key?: string | null;
  device_scoped_spend?: boolean;
  cycle_reset_ms?: number | null;
}

export interface SyncDeletedHourlyBucket {
  provider_id: string;
  model_id: string;
  bucket_start_ms: number;
  deleted_at_ms: number;
}

export interface SyncEnvelopeV1 {
  schema_version: number;
  device_id: string;
  device_display_name: string;
  generated_at_ms: number;
  since_watermark_ms: number;
  hourly_deltas: SyncHourlyDelta[];
  deleted_hourly_buckets?: SyncDeletedHourlyBucket[];
  replace_all_rollups?: boolean;
  subscription_snapshots: SyncSubscriptionSnapshot[];
  payg_snapshots?: SyncPaygSnapshot[];
}

export interface EncryptedSyncEnvelopeV1 {
  schema_version: number;
  device_id: string;
  seq_ms: number;
  kdf_salt_hex: string;
  nonce_hex: string;
  ciphertext_b64: string;
}

export interface SyncPushRequestV1 {
  mode: 'plaintext' | 'e2ee';
  envelope?: SyncEnvelopeV1 | null;
  encrypted_envelope?: EncryptedSyncEnvelopeV1 | null;
  replace_device_rollups?: boolean;
  /**
   * Other devices may have seen other snapshots live since the last upload. Store and announce
   * this one even if it equals the stored one, so that they return to it.
   */
  refresh_snapshots?: boolean;
}

export interface SyncPullItemV1 {
  mode: 'plaintext' | 'e2ee';
  seq_ms: number;
  device_id: string;
  envelope: SyncEnvelopeV1 | null;
  encrypted_envelope: EncryptedSyncEnvelopeV1 | null;
}

export interface SyncPullResponseV1 {
  ok: true;
  server_seq_ms: number;
  next_since_ms: number;
  has_more: boolean;
  items: SyncPullItemV1[];
}

export interface SyncPushResponseV1 {
  ok: true;
  device_id: string;
  mode: 'plaintext' | 'e2ee';
  server_seq_ms: number;
  hourly_deltas_stored: number;
  subscriptions_stored: number;
  rollup_replace_supported?: boolean;
}

const MAX_PUSH_BYTES = 1_048_576; // 1 MiB
const MAX_E2EE_ENVELOPES_PER_DEVICE = 500;
const SSE_HEARTBEAT_MS = 25_000;
const MAX_LIVE_MESSAGE_CHARS = 262_144;
const FORBIDDEN_KEYS = new Set([
  'session_id',
  'prompt',
  'messages',
  'file_path',
  'source_path',
  'project_label',
  'api_key',
  'passphrase',
  'sync_token',
]);

const textEncoder = new TextEncoder();

export function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      'Content-Type': 'application/json; charset=utf-8',
      'Cache-Control': 'no-store',
    },
  });
}

export function findForbiddenComplianceKey(value: unknown, depth = 0): string | null {
  if (depth > 16 || value === null || typeof value !== 'object') {
    return null;
  }
  if (Array.isArray(value)) {
    for (const item of value) {
      const hit = findForbiddenComplianceKey(item, depth + 1);
      if (hit) return hit;
    }
    return null;
  }
  const record = value as Record<string, unknown>;
  for (const [key, nested] of Object.entries(record)) {
    const normalized = key.trim().toLowerCase();
    if (FORBIDDEN_KEYS.has(normalized)) {
      return normalized;
    }
    const hit = findForbiddenComplianceKey(nested, depth + 1);
    if (hit) return hit;
  }
  return null;
}

export async function verifyBearerToken(
  authHeader: string | null,
  expectedToken: string | undefined
): Promise<{ ok: true } | { ok: false; status: number; message: string }> {
  const cleanExpected = expectedToken?.trim() ?? '';
  if (!cleanExpected) {
    return {
      ok: false,
      status: 503,
      message: 'Worker SYNC_TOKEN secret is not configured',
    };
  }
  if (!authHeader) {
    return { ok: false, status: 401, message: 'Missing Authorization Bearer header' };
  }
  const match = /^Bearer\s+(.+)$/i.exec(authHeader.trim());
  const presented = match?.[1]?.trim() ?? '';
  if (!presented) {
    return { ok: false, status: 401, message: 'Invalid Authorization Bearer scheme' };
  }

  const [expectedDigest, presentedDigest] = await Promise.all([
    crypto.subtle.digest('SHA-256', textEncoder.encode(cleanExpected)),
    crypto.subtle.digest('SHA-256', textEncoder.encode(presented)),
  ]);
  const a = new Uint8Array(expectedDigest);
  const b = new Uint8Array(presentedDigest);
  let diff = a.length ^ b.length;
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    diff |= a[i] ^ b[i];
  }
  if (diff !== 0) {
    return { ok: false, status: 401, message: 'Invalid sync Bearer token' };
  }
  return { ok: true };
}

interface SyncUpdateEvent {
  seq_ms: number;
  device_id: string;
  mode: 'plaintext' | 'e2ee';
}

/** The part of a server WebSocket that `LiveRelay` needs. Attachments survive hibernation. */
export interface LiveSocket {
  send(data: string): void;
  close(code?: number, reason?: string): void;
  serializeAttachment(value: unknown): void;
  deserializeAttachment(): unknown;
}

interface LivePeer {
  device_id: string;
  watching: boolean;
}

/**
 * Passes fresh numbers between connected devices while somebody is looking at them. Nothing here
 * touches the database: the regular, slower uploads keep the durable copy, and they also cover
 * whatever a device misses here.
 *
 * Client to server: `ping`, `{type:'watch',on}` and `{type:'usage',payload}` with a push request.
 * Server to client: `pong`, `{type:'viewers',count}` (other devices watching),
 * `{type:'usage',item}` with a pull item, and `{type:'sync_update',...}` after a stored upload.
 */
export class LiveRelay {
  private readonly sockets: () => LiveSocket[];

  constructor(sockets: () => LiveSocket[]) {
    this.sockets = sockets;
  }

  public join(socket: LiveSocket, deviceId: string): void {
    socket.serializeAttachment({ device_id: deviceId, watching: false } satisfies LivePeer);
    // A device that reconnects may have left a dead connection behind.
    for (const other of this.sockets()) {
      if (other !== socket && peerOf(other)?.device_id === deviceId) {
        other.serializeAttachment(null);
        other.close(1000, 'replaced');
      }
    }
    this.sendViewerCounts();
  }

  public leave(socket: LiveSocket): void {
    const wasWatching = peerOf(socket)?.watching;
    socket.serializeAttachment(null);
    if (wasWatching) this.sendViewerCounts();
  }

  public message(socket: LiveSocket, raw: unknown): void {
    const peer = peerOf(socket);
    if (!peer || typeof raw !== 'string' || raw.length > MAX_LIVE_MESSAGE_CHARS) return;
    if (raw === 'ping') {
      trySend(socket, 'pong');
      return;
    }
    let msg: { type?: unknown; on?: unknown; payload?: SyncPushRequestV1 | null } | null;
    try {
      msg = JSON.parse(raw);
    } catch {
      return;
    }
    if (msg?.type === 'watch') {
      const watching = msg.on === true;
      if (watching === peer.watching) return;
      socket.serializeAttachment({ ...peer, watching } satisfies LivePeer);
      this.sendViewerCounts();
    } else if (msg?.type === 'usage' && msg.payload) {
      const { mode, envelope = null, encrypted_envelope = null } = msg.payload;
      const content = mode === 'plaintext' ? envelope : mode === 'e2ee' ? encrypted_envelope : null;
      if (
        content?.schema_version !== 1 ||
        content.device_id !== peer.device_id ||
        (mode === 'plaintext' && envelope?.replace_all_rollups) ||
        findForbiddenComplianceKey(content)
      ) {
        return;
      }
      const item: SyncPullItemV1 = {
        mode,
        seq_ms: Date.now(),
        device_id: peer.device_id,
        envelope: mode === 'plaintext' ? envelope : null,
        encrypted_envelope: mode === 'e2ee' ? encrypted_envelope : null,
      };
      const frame = JSON.stringify({ type: 'usage', item });
      for (const other of this.sockets()) {
        const target = peerOf(other);
        if (target?.watching && target.device_id !== peer.device_id) trySend(other, frame);
      }
    }
  }

  public announce(event: SyncUpdateEvent): void {
    const frame = JSON.stringify({ type: 'sync_update', ...event });
    for (const socket of this.sockets()) {
      if (peerOf(socket)) trySend(socket, frame);
    }
  }

  private sendViewerCounts(): void {
    const sockets = this.sockets();
    const watching = new Set(
      sockets.map(peerOf).flatMap((peer) => (peer?.watching ? [peer.device_id] : []))
    );
    for (const socket of sockets) {
      const peer = peerOf(socket);
      if (!peer) continue;
      const count = watching.size - (watching.has(peer.device_id) ? 1 : 0);
      trySend(socket, JSON.stringify({ type: 'viewers', count }));
    }
  }
}

function peerOf(socket: LiveSocket): LivePeer | null {
  return (socket.deserializeAttachment() ?? null) as LivePeer | null;
}

function trySend(socket: LiveSocket, data: string): void {
  try {
    socket.send(data);
  } catch {
    // Already closed; its close handler tidies up.
  }
}

interface SseSubscriber {
  send: (frame: string) => void;
  close: () => void;
}

const HOURLY_COLUMNS = [
  'request_count',
  'observable_step_count',
  'input_tokens',
  'output_tokens',
  'cache_read_tokens',
  'cache_write_tokens',
  'reasoning_tokens',
  'estimated_cost_micro_usd',
  'cache_saved_micro_usd',
  'total_duration_ms',
  'tps_sample_count',
  'tps_sum',
  'max_output_tps',
  'updated_at_ms',
] as const satisfies ReadonlyArray<keyof SyncHourlyDelta>;

type SnapshotTable = 'device_subscriptions' | 'device_payg_snapshots';
type SnapshotRow = Record<string, string | number | null>;

interface SnapshotDiff {
  changed: SnapshotRow[];
  removed: SnapshotRow[];
}

function hasRowChanges(diff: SnapshotDiff): boolean {
  return diff.changed.length > 0 || diff.removed.length > 0;
}

function subscriptionRow(snap: SyncSubscriptionSnapshot): SnapshotRow {
  return {
    plan_id: snap.plan_id,
    window_id: snap.window_id,
    provider_id: snap.provider_id,
    plan_name: snap.plan_name,
    window_label: snap.window_label,
    used_percent: snap.used_percent,
    resets_at_ms: snap.resets_at_ms ?? null,
    source: snap.source,
    monthly_fee_micro_usd:
      typeof snap.monthly_fee_micro_usd === 'number' && Number.isFinite(snap.monthly_fee_micro_usd)
        ? Math.round(snap.monthly_fee_micro_usd)
        : 0,
    account_key: snap.account_key ?? null,
    observed_at_ms: snap.observed_at_ms ?? null,
    changed_at_ms:
      typeof snap.changed_at_ms === 'number' && Number.isFinite(snap.changed_at_ms)
        ? Math.round(snap.changed_at_ms)
        : null,
  };
}

function paygRow(payg: SyncPaygSnapshot): SnapshotRow {
  return {
    account_id: payg.account_id,
    provider_id: payg.provider_id,
    account_name: payg.account_name,
    enabled: payg.enabled ? 1 : 0,
    currency: payg.currency ?? null,
    total_balance_micro: payg.total_balance_micro ?? null,
    granted_balance_micro: payg.granted_balance_micro ?? null,
    topped_up_balance_micro: payg.topped_up_balance_micro ?? null,
    remaining_manual_balance_micro_usd: payg.remaining_manual_balance_micro_usd ?? null,
    monthly_budget_micro_usd: payg.monthly_budget_micro_usd ?? null,
    today_cost_micro_usd: payg.today_cost_micro_usd ?? 0,
    month_cost_micro_usd: payg.month_cost_micro_usd ?? 0,
    fetched_at_ms: payg.fetched_at_ms ?? null,
    updated_at_ms: payg.updated_at_ms,
    account_key: payg.account_key ?? null,
    device_scoped_spend: payg.device_scoped_spend ? 1 : 0,
    cycle_reset_ms: payg.cycle_reset_ms ?? null,
  };
}

export class SyncHubCore {
  private readonly sql: SqlAdapter;
  private initialized = false;
  private readonly subscribers = new Set<SseSubscriber>();

  private readonly onStored: ((event: SyncUpdateEvent) => void) | undefined;

  constructor(sql: SqlAdapter, onStored?: (event: SyncUpdateEvent) => void) {
    this.sql = sql;
    this.onStored = onStored;
  }

  private ensureSchema(): void {
    if (this.initialized) return;
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS sync_meta (
        key TEXT PRIMARY KEY,
        value_text TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS devices (
        device_id TEXT PRIMARY KEY,
        device_display_name TEXT NOT NULL,
        mode TEXT NOT NULL,
        last_seq_ms INTEGER NOT NULL,
        full_replace_seq_ms INTEGER NOT NULL DEFAULT 0,
        updated_at_ms INTEGER NOT NULL,
        generated_at_ms INTEGER NOT NULL DEFAULT 0
      );
      CREATE TABLE IF NOT EXISTS device_hourly_rollups (
        device_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        model_id TEXT NOT NULL,
        bucket_start_ms INTEGER NOT NULL,
        request_count INTEGER NOT NULL,
        observable_step_count INTEGER NOT NULL,
        input_tokens INTEGER NOT NULL,
        output_tokens INTEGER NOT NULL,
        cache_read_tokens INTEGER NOT NULL,
        cache_write_tokens INTEGER NOT NULL,
        reasoning_tokens INTEGER NOT NULL,
        estimated_cost_micro_usd INTEGER NOT NULL,
        cache_saved_micro_usd INTEGER NOT NULL,
        total_duration_ms INTEGER NOT NULL,
        tps_sample_count INTEGER NOT NULL,
        tps_sum REAL NOT NULL,
        max_output_tps REAL NOT NULL,
        updated_at_ms INTEGER NOT NULL,
        server_seq_ms INTEGER NOT NULL,
        PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms)
      );
      CREATE INDEX IF NOT EXISTS idx_hub_rollups_seq
        ON device_hourly_rollups (server_seq_ms ASC, device_id);
      CREATE TABLE IF NOT EXISTS device_deleted_hourly_rollups (
        device_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        model_id TEXT NOT NULL,
        bucket_start_ms INTEGER NOT NULL,
        deleted_at_ms INTEGER NOT NULL,
        server_seq_ms INTEGER NOT NULL,
        PRIMARY KEY (device_id, provider_id, model_id, bucket_start_ms)
      );
      CREATE INDEX IF NOT EXISTS idx_hub_deleted_rollups_seq
        ON device_deleted_hourly_rollups (device_id, server_seq_ms ASC);
      CREATE TABLE IF NOT EXISTS device_subscriptions (
        device_id TEXT NOT NULL,
        plan_id TEXT NOT NULL,
        window_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        plan_name TEXT NOT NULL,
        window_label TEXT NOT NULL,
        used_percent REAL NOT NULL,
        resets_at_ms INTEGER,
        source TEXT NOT NULL,
        monthly_fee_micro_usd INTEGER NOT NULL DEFAULT 0,
        account_key TEXT,
        observed_at_ms INTEGER,
        changed_at_ms INTEGER,
        server_seq_ms INTEGER NOT NULL,
        PRIMARY KEY (device_id, plan_id, window_id)
      );
      CREATE TABLE IF NOT EXISTS device_payg_snapshots (
        device_id TEXT NOT NULL,
        account_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        account_name TEXT NOT NULL,
        enabled INTEGER NOT NULL DEFAULT 1,
        currency TEXT,
        total_balance_micro INTEGER,
        granted_balance_micro INTEGER,
        topped_up_balance_micro INTEGER,
        remaining_manual_balance_micro_usd INTEGER,
        monthly_budget_micro_usd INTEGER,
        today_cost_micro_usd INTEGER NOT NULL DEFAULT 0,
        month_cost_micro_usd INTEGER NOT NULL DEFAULT 0,
        fetched_at_ms INTEGER,
        updated_at_ms INTEGER NOT NULL,
        account_key TEXT,
        device_scoped_spend INTEGER NOT NULL DEFAULT 0,
        cycle_reset_ms INTEGER,
        server_seq_ms INTEGER NOT NULL,
        PRIMARY KEY (device_id, account_id)
      );
      CREATE TABLE IF NOT EXISTS e2ee_envelopes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        device_id TEXT NOT NULL,
        server_seq_ms INTEGER NOT NULL,
        payload_json TEXT NOT NULL,
        created_at_ms INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS idx_hub_e2ee_seq
        ON e2ee_envelopes (server_seq_ms ASC, device_id);
      CREATE INDEX IF NOT EXISTS idx_hub_e2ee_device
        ON e2ee_envelopes (device_id, server_seq_ms);
    `);
    const deviceCols = this.sql.exec<{ name: string }>('PRAGMA table_info(devices)');
    for (const name of ['full_replace_seq_ms', 'generated_at_ms']) {
      if (!deviceCols.some((c) => c.name.toLowerCase() === name)) {
        this.sql.exec(`ALTER TABLE devices ADD COLUMN ${name} INTEGER NOT NULL DEFAULT 0`);
      }
    }
    const subCols = this.sql.exec<{ name: string }>('PRAGMA table_info(device_subscriptions)');
    if (!subCols.some((c) => c.name.toLowerCase() === 'monthly_fee_micro_usd')) {
      this.sql.exec(
        'ALTER TABLE device_subscriptions ADD COLUMN monthly_fee_micro_usd INTEGER NOT NULL DEFAULT 0'
      );
    }
    for (const [name, type] of [
      ['account_key', 'TEXT'],
      ['observed_at_ms', 'INTEGER'],
      ['changed_at_ms', 'INTEGER'],
    ]) {
      if (!subCols.some((c) => c.name.toLowerCase() === name)) {
        this.sql.exec(`ALTER TABLE device_subscriptions ADD COLUMN ${name} ${type}`);
      }
    }
    const paygCols = this.sql.exec<{ name: string }>('PRAGMA table_info(device_payg_snapshots)');
    if (!paygCols.some((c) => c.name.toLowerCase() === 'account_key')) {
      this.sql.exec('ALTER TABLE device_payg_snapshots ADD COLUMN account_key TEXT');
    }
    if (!paygCols.some((c) => c.name.toLowerCase() === 'device_scoped_spend')) {
      this.sql.exec(
        'ALTER TABLE device_payg_snapshots ADD COLUMN device_scoped_spend INTEGER NOT NULL DEFAULT 0'
      );
    }
    if (!paygCols.some((c) => c.name.toLowerCase() === 'cycle_reset_ms')) {
      this.sql.exec('ALTER TABLE device_payg_snapshots ADD COLUMN cycle_reset_ms INTEGER');
    }
    this.initialized = true;
  }

  private getLastServerSeqMs(): number {
    this.ensureSchema();
    const rows = this.sql.exec<{ value_text: string }>(
      "SELECT value_text FROM sync_meta WHERE key = 'last_server_seq_ms'"
    );
    if (rows.length === 0) return 0;
    const parsed = Number(rows[0].value_text);
    return Number.isFinite(parsed) ? parsed : 0;
  }

  private allocateServerSeqMs(): number {
    const prev = this.getLastServerSeqMs();
    const next = Math.max(Date.now(), prev + 1);
    this.sql.exec(
      `INSERT INTO sync_meta (key, value_text) VALUES ('last_server_seq_ms', ?1)
       ON CONFLICT(key) DO UPDATE SET value_text = excluded.value_text`,
      String(next)
    );
    return next;
  }

  private broadcastSyncUpdate(event: SyncUpdateEvent): void {
    this.onStored?.(event);
    const frame = `event: sync_update\ndata: ${JSON.stringify(event)}\n\n`;
    for (const sub of this.subscribers) {
      try {
        sub.send(frame);
      } catch {
        this.subscribers.delete(sub);
      }
    }
  }

  public get activeSseCount(): number {
    return this.subscribers.size;
  }

  public push(payload: SyncPushRequestV1): SyncPushResponseV1 {
    this.ensureSchema();
    const nowMs = Date.now();

    if (payload.mode === 'plaintext') {
      const env = payload.envelope;
      if (!env || env.schema_version !== 1) {
        throw new HubValidationError(400, 'Plaintext push requires schema_version = 1 envelope');
      }
      const deviceId = env.device_id?.trim();
      if (!deviceId) {
        throw new HubValidationError(400, 'device_id cannot be empty');
      }
      const displayName = env.device_display_name?.trim() || deviceId;
      const replaceAll = Boolean(env.replace_all_rollups);
      const subscriptions = this.diffDeviceRows(
        'device_subscriptions',
        ['plan_id', 'window_id'],
        deviceId,
        (env.subscription_snapshots ?? []).map(subscriptionRow)
      );
      const payg = this.diffDeviceRows(
        'device_payg_snapshots',
        ['account_id'],
        deviceId,
        (env.payg_snapshots ?? []).map(paygRow)
      );
      // An app that never got the answer to an upload sends the same buckets again.
      const deltas = replaceAll
        ? (env.hourly_deltas ?? [])
        : (env.hourly_deltas ?? []).filter((d) => !this.hasBucket(deviceId, d));
      const deletions = replaceAll
        ? []
        : (env.deleted_hourly_buckets ?? []).filter((d) => !this.hasTombstone(deviceId, d));
      const response = (serverSeqMs: number): SyncPushResponseV1 => ({
        ok: true,
        device_id: deviceId,
        mode: 'plaintext',
        server_seq_ms: serverSeqMs,
        hourly_deltas_stored: env.hourly_deltas?.length ?? 0,
        subscriptions_stored: env.subscription_snapshots?.length ?? 0,
        rollup_replace_supported: true,
      });

      const [known] = this.sql.exec<{ device_display_name: string; mode: string }>(
        'SELECT device_display_name, mode FROM devices WHERE device_id = ?1',
        deviceId
      );
      if (
        !replaceAll &&
        !payload.refresh_snapshots &&
        deltas.length === 0 &&
        deletions.length === 0 &&
        !hasRowChanges(subscriptions) &&
        !hasRowChanges(payg) &&
        known?.mode === 'plaintext' &&
        known.device_display_name === displayName
      ) {
        // Nothing new: write nothing and wake nobody. Apps up to 0.5.18 upload after every
        // notification, so announcing this would keep two of them answering each other forever.
        return response(this.getLastServerSeqMs());
      }
      const serverSeqMs = this.allocateServerSeqMs();

      this.sql.exec(
        `INSERT INTO devices (device_id, device_display_name, mode, last_seq_ms, full_replace_seq_ms, updated_at_ms, generated_at_ms)
         VALUES (?1, ?2, 'plaintext', ?3, CASE WHEN ?5 = 1 THEN ?3 ELSE 0 END, ?4, ?6)
         ON CONFLICT(device_id) DO UPDATE SET
           device_display_name = excluded.device_display_name,
           mode = 'plaintext',
           last_seq_ms = excluded.last_seq_ms,
           full_replace_seq_ms = CASE WHEN ?5 = 1 THEN excluded.full_replace_seq_ms ELSE devices.full_replace_seq_ms END,
           updated_at_ms = excluded.updated_at_ms,
           generated_at_ms = excluded.generated_at_ms`,
        deviceId,
        displayName,
        serverSeqMs,
        nowMs,
        replaceAll ? 1 : 0,
        Number.isSafeInteger(env.generated_at_ms) ? env.generated_at_ms : 0
      );

      this.sql.exec('DELETE FROM e2ee_envelopes WHERE device_id = ?1', deviceId);

      if (replaceAll) {
        this.sql.exec('DELETE FROM device_hourly_rollups WHERE device_id = ?1', deviceId);
        this.sql.exec('DELETE FROM device_deleted_hourly_rollups WHERE device_id = ?1', deviceId);
      }

      for (const delta of deltas) {
        this.sql.exec(
          `INSERT INTO device_hourly_rollups (
             device_id, provider_id, model_id, bucket_start_ms,
             request_count, observable_step_count, input_tokens, output_tokens,
             cache_read_tokens, cache_write_tokens, reasoning_tokens,
             estimated_cost_micro_usd, cache_saved_micro_usd, total_duration_ms,
             tps_sample_count, tps_sum, max_output_tps, updated_at_ms, server_seq_ms
           ) VALUES (
             ?1, ?2, ?3, ?4,
             ?5, ?6, ?7, ?8,
             ?9, ?10, ?11,
             ?12, ?13, ?14,
             ?15, ?16, ?17, ?18, ?19
           )
           ON CONFLICT(device_id, provider_id, model_id, bucket_start_ms) DO UPDATE SET
             request_count = excluded.request_count,
             observable_step_count = excluded.observable_step_count,
             input_tokens = excluded.input_tokens,
             output_tokens = excluded.output_tokens,
             cache_read_tokens = excluded.cache_read_tokens,
             cache_write_tokens = excluded.cache_write_tokens,
             reasoning_tokens = excluded.reasoning_tokens,
             estimated_cost_micro_usd = excluded.estimated_cost_micro_usd,
             cache_saved_micro_usd = excluded.cache_saved_micro_usd,
             total_duration_ms = excluded.total_duration_ms,
             tps_sample_count = excluded.tps_sample_count,
             tps_sum = excluded.tps_sum,
             max_output_tps = excluded.max_output_tps,
             updated_at_ms = excluded.updated_at_ms,
             server_seq_ms = excluded.server_seq_ms`,
          deviceId,
          delta.provider_id,
          delta.model_id,
          delta.bucket_start_ms,
          delta.request_count,
          delta.observable_step_count,
          delta.input_tokens,
          delta.output_tokens,
          delta.cache_read_tokens,
          delta.cache_write_tokens,
          delta.reasoning_tokens,
          delta.estimated_cost_micro_usd,
          delta.cache_saved_micro_usd,
          delta.total_duration_ms,
          delta.tps_sample_count,
          delta.tps_sum,
          delta.max_output_tps,
          delta.updated_at_ms,
          serverSeqMs
        );
        if (!replaceAll) {
          this.sql.exec(
            `DELETE FROM device_deleted_hourly_rollups
             WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4`,
            deviceId,
            delta.provider_id,
            delta.model_id,
            delta.bucket_start_ms
          );
        }
      }

      if (!replaceAll) {
        for (const del of deletions) {
          this.sql.exec(
            `DELETE FROM device_hourly_rollups
             WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3
               AND bucket_start_ms = ?4 AND updated_at_ms <= ?5`,
            deviceId,
            del.provider_id,
            del.model_id,
            del.bucket_start_ms,
            del.deleted_at_ms
          );
          this.sql.exec(
            `INSERT INTO device_deleted_hourly_rollups (
               device_id, provider_id, model_id, bucket_start_ms, deleted_at_ms, server_seq_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(device_id, provider_id, model_id, bucket_start_ms) DO UPDATE SET
               deleted_at_ms = excluded.deleted_at_ms,
               server_seq_ms = excluded.server_seq_ms
             WHERE excluded.deleted_at_ms >= device_deleted_hourly_rollups.deleted_at_ms`,
            deviceId,
            del.provider_id,
            del.model_id,
            del.bucket_start_ms,
            del.deleted_at_ms,
            serverSeqMs
          );
        }
      }

      this.applyDeviceRows('device_subscriptions', ['plan_id', 'window_id'], deviceId, serverSeqMs, subscriptions);
      this.applyDeviceRows('device_payg_snapshots', ['account_id'], deviceId, serverSeqMs, payg);

      this.broadcastSyncUpdate({
        seq_ms: serverSeqMs,
        device_id: deviceId,
        mode: 'plaintext',
      });

      return response(serverSeqMs);
    }

    if (payload.mode === 'e2ee') {
      const enc = payload.encrypted_envelope;
      if (!enc || enc.schema_version !== 1) {
        throw new HubValidationError(400, 'E2EE push requires schema_version = 1 encrypted_envelope');
      }
      const deviceId = enc.device_id?.trim();
      if (!deviceId || !enc.kdf_salt_hex?.trim() || !enc.nonce_hex?.trim() || !enc.ciphertext_b64?.trim()) {
        throw new HubValidationError(400, 'EncryptedSyncEnvelopeV1 has empty required fields');
      }
      const serverSeqMs = this.allocateServerSeqMs();

      this.sql.exec(
        `INSERT INTO devices (device_id, device_display_name, mode, last_seq_ms, full_replace_seq_ms, updated_at_ms)
         VALUES (?1, ?1, 'e2ee', ?2, 0, ?3)
         ON CONFLICT(device_id) DO UPDATE SET
           mode = 'e2ee',
           last_seq_ms = excluded.last_seq_ms,
           full_replace_seq_ms = 0,
           updated_at_ms = excluded.updated_at_ms`,
        deviceId,
        serverSeqMs,
        nowMs
      );

      this.sql.exec('DELETE FROM device_hourly_rollups WHERE device_id = ?1', deviceId);
      this.sql.exec('DELETE FROM device_deleted_hourly_rollups WHERE device_id = ?1', deviceId);
      this.sql.exec('DELETE FROM device_subscriptions WHERE device_id = ?1', deviceId);
      this.sql.exec('DELETE FROM device_payg_snapshots WHERE device_id = ?1', deviceId);

      if (Boolean(payload.replace_device_rollups)) {
        this.sql.exec('DELETE FROM e2ee_envelopes WHERE device_id = ?1', deviceId);
      }

      this.sql.exec(
        `INSERT INTO e2ee_envelopes (device_id, server_seq_ms, payload_json, created_at_ms)
         VALUES (?1, ?2, ?3, ?4)`,
        deviceId,
        serverSeqMs,
        JSON.stringify(enc),
        nowMs
      );

      this.sql.exec(
        `DELETE FROM e2ee_envelopes
         WHERE device_id = ?1 AND server_seq_ms <= (
           SELECT server_seq_ms FROM e2ee_envelopes
           WHERE device_id = ?1
           ORDER BY server_seq_ms DESC
           LIMIT 1 OFFSET ?2
         )`,
        deviceId,
        MAX_E2EE_ENVELOPES_PER_DEVICE
      );

      this.broadcastSyncUpdate({
        seq_ms: serverSeqMs,
        device_id: deviceId,
        mode: 'e2ee',
      });

      return {
        ok: true,
        device_id: deviceId,
        mode: 'e2ee',
        server_seq_ms: serverSeqMs,
        hourly_deltas_stored: 0,
        subscriptions_stored: 0,
        rollup_replace_supported: true,
      };
    }

    throw new HubValidationError(400, 'Unsupported sync push mode');
  }

  private hasBucket(deviceId: string, delta: SyncHourlyDelta): boolean {
    const [row] = this.sql.exec<SnapshotRow>(
      `SELECT ${HOURLY_COLUMNS.join(', ')} FROM device_hourly_rollups
       WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4`,
      deviceId,
      delta.provider_id,
      delta.model_id,
      delta.bucket_start_ms
    );
    return row !== undefined && HOURLY_COLUMNS.every((c) => row[c] === delta[c]);
  }

  private hasTombstone(deviceId: string, del: SyncDeletedHourlyBucket): boolean {
    const [row] = this.sql.exec<{ deleted_at_ms: number }>(
      `SELECT deleted_at_ms FROM device_deleted_hourly_rollups
       WHERE device_id = ?1 AND provider_id = ?2 AND model_id = ?3 AND bucket_start_ms = ?4`,
      deviceId,
      del.provider_id,
      del.model_id,
      del.bucket_start_ms
    );
    return row !== undefined && row.deleted_at_ms >= del.deleted_at_ms;
  }

  /** Compares a device's uploaded rows with the stored ones; every stored row costs a write. */
  private diffDeviceRows(
    table: SnapshotTable,
    keyColumns: string[],
    deviceId: string,
    incoming: SnapshotRow[]
  ): SnapshotDiff {
    const rowKey = (row: SnapshotRow) => JSON.stringify(keyColumns.map((c) => row[c]));
    const stored = new Map(
      this.sql
        .exec<SnapshotRow>(`SELECT * FROM ${table} WHERE device_id = ?1`, deviceId)
        .map((row) => [rowKey(row), row])
    );
    const wanted = new Map(incoming.map((row) => [rowKey(row), row]));
    return {
      changed: [...wanted].flatMap(([key, row]) => {
        const old = stored.get(key);
        return old && Object.keys(row).every((c) => old[c] === row[c]) ? [] : [row];
      }),
      removed: [...stored].flatMap(([key, row]) => (wanted.has(key) ? [] : [row])),
    };
  }

  private applyDeviceRows(
    table: SnapshotTable,
    keyColumns: string[],
    deviceId: string,
    serverSeqMs: number,
    diff: SnapshotDiff
  ): void {
    for (const row of diff.removed) {
      this.sql.exec(
        `DELETE FROM ${table}
         WHERE device_id = ?1 AND ${keyColumns.map((c, i) => `${c} = ?${i + 2}`).join(' AND ')}`,
        deviceId,
        ...keyColumns.map((c) => row[c])
      );
    }
    for (const row of diff.changed) {
      const columns = Object.keys(row);
      const updates = [...columns.filter((c) => !keyColumns.includes(c)), 'server_seq_ms'];
      this.sql.exec(
        `INSERT INTO ${table} (device_id, server_seq_ms, ${columns.join(', ')})
         VALUES (?1, ?2, ${columns.map((_, i) => `?${i + 3}`).join(', ')})
         ON CONFLICT(device_id, ${keyColumns.join(', ')}) DO UPDATE SET
           ${updates.map((c) => `${c} = excluded.${c}`).join(', ')}`,
        deviceId,
        serverSeqMs,
        ...columns.map((c) => row[c])
      );
    }
  }

  public pull(
    sinceSeqMs: number,
    excludeDeviceId: string | null,
    limit = 100,
    historySinceSeqMs?: number
  ): SyncPullResponseV1 {
    this.ensureSchema();
    const safeSince = Number.isFinite(sinceSeqMs) ? Math.max(0, Math.floor(sinceSeqMs)) : 0;
    const safeHistorySince =
      historySinceSeqMs !== undefined && Number.isFinite(historySinceSeqMs)
        ? Math.min(safeSince, Math.max(0, Math.floor(historySinceSeqMs)))
        : safeSince;
    const clampedLimit = Math.min(200, Math.max(1, Math.floor(limit)));
    const exclude = excludeDeviceId?.trim() || null;
    const maxSeqMs = this.getLastServerSeqMs();

    const items: SyncPullItemV1[] = [];

    const plaintextDevices = this.sql.exec<{
      device_id: string;
      device_display_name: string;
      last_seq_ms: number;
      full_replace_seq_ms: number;
      generated_at_ms: number;
    }>(
      exclude
        ? `SELECT device_id, device_display_name, last_seq_ms, full_replace_seq_ms, generated_at_ms
           FROM devices
           WHERE mode = 'plaintext' AND last_seq_ms > ?1 AND device_id != ?2
           ORDER BY last_seq_ms ASC`
        : `SELECT device_id, device_display_name, last_seq_ms, full_replace_seq_ms, generated_at_ms
           FROM devices
           WHERE mode = 'plaintext' AND last_seq_ms > ?1
           ORDER BY last_seq_ms ASC`,
      ...(exclude ? [safeSince, exclude] : [safeSince])
    );

    for (const dev of plaintextDevices) {
      const shouldReplace = Number(dev.full_replace_seq_ms ?? 0) > safeHistorySince;
      const readWholeHistory = shouldReplace || safeHistorySince === 0;

      // The unary plus keeps SQLite off the primary key, which would read every bucket the device
      // ever uploaded. With idx_hub_rollups_seq only the new ones count against the daily quota.
      const hourlyRows = this.sql.exec<{
        provider_id: string;
        model_id: string;
        bucket_start_ms: number;
        request_count: number;
        observable_step_count: number;
        input_tokens: number;
        output_tokens: number;
        cache_read_tokens: number;
        cache_write_tokens: number;
        reasoning_tokens: number;
        estimated_cost_micro_usd: number;
        cache_saved_micro_usd: number;
        total_duration_ms: number;
        tps_sample_count: number;
        tps_sum: number;
        max_output_tps: number;
        updated_at_ms: number;
      }>(
        readWholeHistory
          ? `SELECT provider_id, model_id, bucket_start_ms,
                    request_count, observable_step_count, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, reasoning_tokens,
                    estimated_cost_micro_usd, cache_saved_micro_usd, total_duration_ms,
                    tps_sample_count, tps_sum, max_output_tps, updated_at_ms
             FROM device_hourly_rollups
             WHERE device_id = ?1
             ORDER BY bucket_start_ms ASC`
          : `SELECT provider_id, model_id, bucket_start_ms,
                    request_count, observable_step_count, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, reasoning_tokens,
                    estimated_cost_micro_usd, cache_saved_micro_usd, total_duration_ms,
                    tps_sample_count, tps_sum, max_output_tps, updated_at_ms
             FROM device_hourly_rollups
             WHERE +device_id = ?1 AND server_seq_ms > ?2
             ORDER BY bucket_start_ms ASC`,
        ...(readWholeHistory ? [dev.device_id] : [dev.device_id, safeHistorySince])
      );

      const deletedRows = shouldReplace
        ? []
        : this.sql.exec<{
            provider_id: string;
            model_id: string;
            bucket_start_ms: number;
            deleted_at_ms: number;
          }>(
            `SELECT provider_id, model_id, bucket_start_ms, deleted_at_ms
             FROM device_deleted_hourly_rollups
             WHERE device_id = ?1 AND server_seq_ms > ?2
             ORDER BY bucket_start_ms ASC`,
            dev.device_id,
            safeHistorySince
          );

      const subRows = this.sql.exec<{
        plan_id: string;
        provider_id: string;
        plan_name: string;
        window_id: string;
        window_label: string;
        used_percent: number;
        resets_at_ms: number | null;
        source: string;
        monthly_fee_micro_usd: number;
        account_key: string | null;
        observed_at_ms: number | null;
        changed_at_ms: number | null;
      }>(
        `SELECT plan_id, provider_id, plan_name, window_id, window_label,
                used_percent, resets_at_ms, source, monthly_fee_micro_usd,
                account_key, observed_at_ms, changed_at_ms
         FROM device_subscriptions
         WHERE device_id = ?1
         ORDER BY provider_id ASC, window_id ASC`,
        dev.device_id
      );

      const paygRows = this.sql.exec<{
        account_id: string;
        provider_id: string;
        account_name: string;
        enabled: number;
        currency: string | null;
        total_balance_micro: number | null;
        granted_balance_micro: number | null;
        topped_up_balance_micro: number | null;
        remaining_manual_balance_micro_usd: number | null;
        monthly_budget_micro_usd: number | null;
        today_cost_micro_usd: number;
        month_cost_micro_usd: number;
        fetched_at_ms: number | null;
        updated_at_ms: number;
        account_key: string | null;
        device_scoped_spend: number;
        cycle_reset_ms: number | null;
      }>(
        `SELECT account_id, provider_id, account_name, enabled,
                currency, total_balance_micro, granted_balance_micro, topped_up_balance_micro,
                remaining_manual_balance_micro_usd, monthly_budget_micro_usd,
                today_cost_micro_usd, month_cost_micro_usd, fetched_at_ms, updated_at_ms,
                account_key, device_scoped_spend, cycle_reset_ms
         FROM device_payg_snapshots
         WHERE device_id = ?1
         ORDER BY provider_id ASC, account_id ASC`,
        dev.device_id
      );

      items.push({
        mode: 'plaintext',
        seq_ms: Number(dev.last_seq_ms),
        device_id: dev.device_id,
        envelope: {
          schema_version: 1,
          device_id: dev.device_id,
          device_display_name: dev.device_display_name,
          // By the device's own clock, so receivers can order it against its live messages.
          generated_at_ms: Number(dev.generated_at_ms) || Number(dev.last_seq_ms),
          since_watermark_ms: readWholeHistory ? 0 : safeHistorySince,
          hourly_deltas: hourlyRows.map((r) => ({
            provider_id: r.provider_id,
            model_id: r.model_id,
            bucket_start_ms: Number(r.bucket_start_ms),
            request_count: Number(r.request_count),
            observable_step_count: Number(r.observable_step_count),
            input_tokens: Number(r.input_tokens),
            output_tokens: Number(r.output_tokens),
            cache_read_tokens: Number(r.cache_read_tokens),
            cache_write_tokens: Number(r.cache_write_tokens),
            reasoning_tokens: Number(r.reasoning_tokens),
            estimated_cost_micro_usd: Number(r.estimated_cost_micro_usd),
            cache_saved_micro_usd: Number(r.cache_saved_micro_usd),
            total_duration_ms: Number(r.total_duration_ms),
            tps_sample_count: Number(r.tps_sample_count),
            tps_sum: Number(r.tps_sum),
            max_output_tps: Number(r.max_output_tps),
            updated_at_ms: Number(r.updated_at_ms),
          })),
          ...(deletedRows.length > 0
            ? {
                deleted_hourly_buckets: deletedRows.map((d) => ({
                  provider_id: d.provider_id,
                  model_id: d.model_id,
                  bucket_start_ms: Number(d.bucket_start_ms),
                  deleted_at_ms: Number(d.deleted_at_ms),
                })),
              }
            : {}),
          ...(shouldReplace ? { replace_all_rollups: true } : {}),
          subscription_snapshots: subRows.map((s) => ({
            plan_id: s.plan_id,
            provider_id: s.provider_id,
            plan_name: s.plan_name,
            window_id: s.window_id,
            window_label: s.window_label,
            used_percent: Number(s.used_percent),
            resets_at_ms: s.resets_at_ms === null ? null : Number(s.resets_at_ms),
            source: s.source,
            monthly_fee_micro_usd: Number(s.monthly_fee_micro_usd ?? 0),
            ...(s.account_key === null ? {} : { account_key: s.account_key }),
            ...(s.observed_at_ms === null ? {} : { observed_at_ms: Number(s.observed_at_ms) }),
            ...(s.changed_at_ms === null ? {} : { changed_at_ms: Number(s.changed_at_ms) }),
          })),
          payg_snapshots: paygRows.map((p) => ({
            account_id: p.account_id,
            provider_id: p.provider_id,
            account_name: p.account_name,
            enabled: Number(p.enabled) !== 0,
            currency: p.currency,
            total_balance_micro:
              p.total_balance_micro === null ? null : Number(p.total_balance_micro),
            granted_balance_micro:
              p.granted_balance_micro === null ? null : Number(p.granted_balance_micro),
            topped_up_balance_micro:
              p.topped_up_balance_micro === null ? null : Number(p.topped_up_balance_micro),
            remaining_manual_balance_micro_usd:
              p.remaining_manual_balance_micro_usd === null
                ? null
                : Number(p.remaining_manual_balance_micro_usd),
            monthly_budget_micro_usd:
              p.monthly_budget_micro_usd === null ? null : Number(p.monthly_budget_micro_usd),
            today_cost_micro_usd: Number(p.today_cost_micro_usd ?? 0),
            month_cost_micro_usd: Number(p.month_cost_micro_usd ?? 0),
            fetched_at_ms: p.fetched_at_ms === null ? null : Number(p.fetched_at_ms),
            updated_at_ms: Number(p.updated_at_ms),
            ...(p.account_key === null ? {} : { account_key: p.account_key }),
            ...(Number(p.device_scoped_spend ?? 0) !== 0 ? { device_scoped_spend: true } : {}),
            ...(p.cycle_reset_ms === null || p.cycle_reset_ms === undefined
              ? {}
              : { cycle_reset_ms: Number(p.cycle_reset_ms) }),
          })),
        },
        encrypted_envelope: null,
      });
    }

    const e2eeRows = this.sql.exec<{
      device_id: string;
      server_seq_ms: number;
      payload_json: string;
    }>(
      exclude
        ? `SELECT device_id, server_seq_ms, payload_json
           FROM e2ee_envelopes
           WHERE server_seq_ms > ?1 AND device_id != ?2
           ORDER BY server_seq_ms ASC
           LIMIT ?3`
        : `SELECT device_id, server_seq_ms, payload_json
           FROM e2ee_envelopes
           WHERE server_seq_ms > ?1
           ORDER BY server_seq_ms ASC
           LIMIT ?2`,
      ...(exclude
        ? [safeSince, exclude, clampedLimit + 1]
        : [safeSince, clampedLimit + 1])
    );

    for (const row of e2eeRows) {
      const parsed = JSON.parse(row.payload_json) as EncryptedSyncEnvelopeV1;
      items.push({
        mode: 'e2ee',
        seq_ms: Number(row.server_seq_ms),
        device_id: row.device_id,
        envelope: null,
        encrypted_envelope: parsed,
      });
    }

    items.sort((a, b) => a.seq_ms - b.seq_ms);
    const hasMore = items.length > clampedLimit;
    const page = items.slice(0, clampedLimit);
    const nextSinceMs = hasMore
      ? page[page.length - 1].seq_ms
      : Math.max(safeSince, maxSeqMs);

    return {
      ok: true,
      server_seq_ms: maxSeqMs,
      next_since_ms: nextSinceMs,
      has_more: hasMore,
      items: page,
    };
  }

  public createSseResponse(heartbeatMs = SSE_HEARTBEAT_MS): Response {
    let sub: SseSubscriber | null = null;
    let timer: ReturnType<typeof setInterval> | null = null;
    const subscribers = this.subscribers;

    const cleanup = () => {
      if (timer !== null) {
        clearInterval(timer);
        timer = null;
      }
      if (sub !== null) {
        subscribers.delete(sub);
        sub = null;
      }
    };

    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        const send = (frame: string) => {
          controller.enqueue(textEncoder.encode(frame));
        };
        const close = () => {
          cleanup();
          try {
            controller.close();
          } catch {
            // Stream already closed
          }
        };
        sub = { send, close };
        subscribers.add(sub);
        send(': connected\n\n');
        timer = setInterval(() => {
          try {
            send(': keepalive\n\n');
          } catch {
            cleanup();
          }
        }, heartbeatMs);
      },
      cancel() {
        cleanup();
      },
    });

    return new Response(stream, {
      status: 200,
      headers: {
        'Content-Type': 'text/event-stream; charset=utf-8',
        'Cache-Control': 'no-cache, no-transform',
        Connection: 'keep-alive',
      },
    });
  }

  public async handleHubRequest(request: Request): Promise<Response> {
    const url = new URL(request.url);

    if (request.method === 'POST' && url.pathname === '/v1/sync/push') {
      const contentLengthHeader = request.headers.get('content-length');
      if (contentLengthHeader) {
        const declared = Number(contentLengthHeader);
        if (Number.isFinite(declared) && declared > MAX_PUSH_BYTES) {
          return jsonResponse(
            { ok: false, error: 'PAYLOAD_TOO_LARGE', message: 'Sync payload exceeds 1 MiB limit' },
            413
          );
        }
      }
      const rawText = await request.text();
      if (textEncoder.encode(rawText).byteLength > MAX_PUSH_BYTES) {
        return jsonResponse(
          { ok: false, error: 'PAYLOAD_TOO_LARGE', message: 'Sync payload exceeds 1 MiB limit' },
          413
        );
      }

      let parsed: unknown;
      try {
        parsed = JSON.parse(rawText);
      } catch {
        return jsonResponse({ ok: false, error: 'INVALID_JSON', message: 'Malformed JSON body' }, 400);
      }

      const forbiddenKey = findForbiddenComplianceKey(parsed);
      if (forbiddenKey) {
        return jsonResponse(
          {
            ok: false,
            error: 'COMPLIANCE_VIOLATION',
            message: `Forbidden sensitive field "${forbiddenKey}" rejected from cloud sync payload`,
          },
          400
        );
      }

      try {
        const result = this.push(parsed as SyncPushRequestV1);
        return jsonResponse(result, 200);
      } catch (err) {
        if (err instanceof HubValidationError) {
          return jsonResponse({ ok: false, error: 'VALIDATION_ERROR', message: err.message }, err.status);
        }
        const message = err instanceof Error ? err.message : 'Sync push failed';
        return jsonResponse({ ok: false, error: 'INTERNAL_ERROR', message }, 500);
      }
    }

    if (request.method === 'GET' && url.pathname === '/v1/sync/pull') {
      const sinceRaw = url.searchParams.get('since') ?? '0';
      const since = Number(sinceRaw);
      const historySinceRaw = url.searchParams.get('history_since');
      const historySince =
        historySinceRaw !== null && historySinceRaw !== '' ? Number(historySinceRaw) : undefined;
      const excludeDevice = url.searchParams.get('exclude_device');
      const limitRaw = Number(url.searchParams.get('limit') ?? '100');
      const result = this.pull(
        since,
        excludeDevice,
        Number.isFinite(limitRaw) ? limitRaw : 100,
        historySince !== undefined && Number.isFinite(historySince) ? historySince : undefined
      );
      return jsonResponse(result, 200);
    }

    if (request.method === 'GET' && url.pathname === '/v1/sync/events') {
      return this.createSseResponse();
    }

    return jsonResponse({ ok: false, error: 'NOT_FOUND', message: 'Route not found' }, 404);
  }
}

export class HubValidationError extends Error {
  public readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}
