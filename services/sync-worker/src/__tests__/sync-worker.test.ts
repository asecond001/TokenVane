import { DatabaseSync } from 'node:sqlite';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  LiveRelay,
  SyncHubCore,
  type LiveSocket,
  type SqlAdapter,
  type SyncEnvelopeV1,
  type SyncPullResponseV1,
  type SyncPushResponseV1,
} from '../hub.js';
import { handleWorkerFetch, type WorkerEnv } from '../index.js';

class NodeSqliteAdapter implements SqlAdapter {
  private readonly db: DatabaseSync;

  constructor(db: DatabaseSync) {
    this.db = db;
  }

  exec<T extends Record<string, unknown> = Record<string, unknown>>(
    query: string,
    ...bindings: Array<string | number | null>
  ): T[] {
    const trimmed = query.trim();
    const upper = trimmed.toUpperCase();
    if (bindings.length === 0 && trimmed.includes(';')) {
      this.db.exec(trimmed);
      return [];
    }
    const stmt = this.db.prepare(trimmed);
    if (upper.startsWith('SELECT') || upper.startsWith('PRAGMA') || upper.startsWith('WITH')) {
      return stmt.all(...bindings) as T[];
    }
    stmt.run(...bindings);
    return [];
  }
}

function makeTestEnv(hub: SyncHubCore, token = 'super-secret-sync-token-2026'): WorkerEnv {
  return {
    SYNC_TOKEN: token,
    SYNC_HUB: {
      idFromName: (name: string) => ({ toString: () => name }),
      get: () => ({
        fetch: (input: RequestInfo | URL, init?: RequestInit) => {
          const req = input instanceof Request ? input : new Request(input, init);
          return hub.handleHubRequest(req);
        },
      }),
    },
  };
}

function makeEnvelope(deviceId: string, displayName: string, tokens: number): SyncEnvelopeV1 {
  return {
    schema_version: 1,
    device_id: deviceId,
    device_display_name: displayName,
    generated_at_ms: 1_776_000_000_000,
    since_watermark_ms: 0,
    hourly_deltas: [
      {
        provider_id: 'claude_code',
        model_id: 'claude-sonnet-4-5',
        bucket_start_ms: 1_776_000_000_000,
        request_count: 3,
        observable_step_count: 3,
        input_tokens: tokens,
        output_tokens: 450,
        cache_read_tokens: 200,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        estimated_cost_micro_usd: 15_000,
        cache_saved_micro_usd: 540,
        total_duration_ms: 4_200,
        tps_sample_count: 3,
        tps_sum: 180.0,
        max_output_tps: 72.5,
        updated_at_ms: 1_776_000_000_500,
      },
    ],
    subscription_snapshots: [
      {
        plan_id: 'plan-claude-pro',
        provider_id: 'claude_code',
        plan_name: 'Claude Pro',
        window_id: '5h',
        window_label: '5 小时窗口',
        used_percent: 42.5,
        resets_at_ms: 1_776_018_000_000,
        source: 'local_estimate',
        monthly_fee_micro_usd: 20_000_000,
      },
    ],
    payg_snapshots: [
      {
        account_id: 'auto_deepseek_harness',
        provider_id: 'deepseek_harness',
        account_name: 'DeepSeek 官方账户余额',
        enabled: true,
        currency: 'CNY',
        total_balance_micro: 48_500_000,
        granted_balance_micro: 10_000_000,
        topped_up_balance_micro: 38_500_000,
        remaining_manual_balance_micro_usd: null,
        monthly_budget_micro_usd: 50_000_000,
        today_cost_micro_usd: 120_000,
        month_cost_micro_usd: 1_500_000,
        fetched_at_ms: 1_776_000_000_000,
        updated_at_ms: 1_776_000_000_500,
        account_key: 'v1:ds-shared-account',
      },
    ],
  };
}

describe('tokenvane-sync-worker SQLite Durable Object hub', () => {
  let db: DatabaseSync;
  let hub: SyncHubCore;
  let env: WorkerEnv;

  beforeEach(() => {
    db = new DatabaseSync(':memory:');
    hub = new SyncHubCore(new NodeSqliteAdapter(db));
    env = makeTestEnv(hub);
  });

  afterEach(() => {
    db.close();
  });

  it('serves /healthz publicly and enforces constant-time Bearer auth on /v1/sync/*', async () => {
    const healthRes = await handleWorkerFetch(
      new Request('https://sync.example.com/healthz'),
      env
    );
    expect(healthRes.status).toBe(200);
    const healthJson = (await healthRes.json()) as { ok: boolean; protocol_version: number };
    expect(healthJson.ok).toBe(true);
    expect(healthJson.protocol_version).toBe(1);

    const noAuth = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/pull?since=0'),
      env
    );
    expect(noAuth.status).toBe(401);

    const badAuth = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/pull?since=0', {
        headers: { Authorization: 'Bearer wrong-token' },
      }),
      env
    );
    expect(badAuth.status).toBe(401);
  });

  it('supports idempotent two-device plaintext push/pull and subscription snapshots', async () => {
    const authHeaders = {
      Authorization: 'Bearer super-secret-sync-token-2026',
      'Content-Type': 'application/json',
    };

    const pushA1 = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: makeEnvelope('dev-a', 'Workstation A', 1000),
        }),
      }),
      env
    );
    expect(pushA1.status).toBe(200);

    // Re-push same PK(device_id, provider_id, model_id, bucket_start_ms) with updated token count
    const pushA2 = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: makeEnvelope('dev-a', 'Workstation A', 1800),
        }),
      }),
      env
    );
    expect(pushA2.status).toBe(200);

    // Device B pulls excluding itself
    const pullForB = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/pull?since=0&exclude_device=dev-b', {
        headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
      }),
      env
    );
    expect(pullForB.status).toBe(200);
    const pullData = (await pullForB.json()) as SyncPullResponseV1;
    expect(pullData.items).toHaveLength(1);
    expect(pullData.items[0].mode).toBe('plaintext');
    expect(pullData.items[0].envelope?.hourly_deltas).toHaveLength(1);
    expect(pullData.items[0].envelope?.hourly_deltas[0].input_tokens).toBe(1800);
    expect(pullData.items[0].envelope?.subscription_snapshots).toHaveLength(1);
    expect(pullData.items[0].envelope?.subscription_snapshots[0].monthly_fee_micro_usd).toBe(
      20_000_000
    );
    expect(pullData.items[0].envelope?.payg_snapshots).toHaveLength(1);
    expect(pullData.items[0].envelope?.payg_snapshots?.[0].total_balance_micro).toBe(48_500_000);
    expect(pullData.items[0].envelope?.payg_snapshots?.[0].account_key).toBe(
      'v1:ds-shared-account'
    );

    // Device A pulls excluding itself -> 0 remote items
    const pullForA = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/pull?since=0&exclude_device=dev-a', {
        headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
      }),
      env
    );
    const pullAData = (await pullForA.json()) as SyncPullResponseV1;
    expect(pullAData.items).toHaveLength(0);
  });

  it('purges stale model buckets on replace_all_rollups push and propagates authoritative snapshot even after incremental follow-ups', async () => {
    const authHeaders = {
      Authorization: 'Bearer super-secret-sync-token-2026',
      'Content-Type': 'application/json',
    };

    const legacyEnv: SyncEnvelopeV1 = {
      ...makeEnvelope('dev-a', 'Workstation A', 1000),
      hourly_deltas: [
        {
          provider_id: 'antigravity',
          model_id: 'gemini-flash-worker',
          bucket_start_ms: 1_776_000_000_000,
          request_count: 5,
          observable_step_count: 5,
          input_tokens: 1000,
          output_tokens: 200,
          cache_read_tokens: 300,
          cache_write_tokens: 0,
          reasoning_tokens: 0,
          estimated_cost_micro_usd: 1_115,
          cache_saved_micro_usd: 450,
          total_duration_ms: 2_000,
          tps_sample_count: 1,
          tps_sum: 60.0,
          max_output_tps: 60.0,
          updated_at_ms: 1_776_000_000_500,
        },
        {
          provider_id: 'antigravity',
          model_id: 'orchestrator-neon',
          bucket_start_ms: 1_776_000_000_000,
          request_count: 2,
          observable_step_count: 2,
          input_tokens: 500,
          output_tokens: 100,
          cache_read_tokens: 0,
          cache_write_tokens: 0,
          reasoning_tokens: 0,
          estimated_cost_micro_usd: 2_200,
          cache_saved_micro_usd: 0,
          total_duration_ms: 1_000,
          tps_sample_count: 1,
          tps_sum: 50.0,
          max_output_tps: 50.0,
          updated_at_ms: 1_776_000_000_500,
        },
      ],
    };

    const firstPushRes = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({ mode: 'plaintext', envelope: legacyEnv }),
      }),
      env
    );
    expect(firstPushRes.status).toBe(200);
    const firstPush = (await firstPushRes.json()) as SyncPushResponseV1;
    expect(firstPush.rollup_replace_supported).toBe(true);
    const seqBeforeReplace = firstPush.server_seq_ms;

    // Device A runs local migration & sends replace_all_rollups snapshot with canonical models
    const replaceEnv: SyncEnvelopeV1 = {
      ...makeEnvelope('dev-a', 'Workstation A', 2000),
      replace_all_rollups: true,
      hourly_deltas: [
        {
          provider_id: 'antigravity',
          model_id: 'gemini-4-hydrogen',
          bucket_start_ms: 1_776_000_000_000,
          request_count: 5,
          observable_step_count: 5,
          input_tokens: 1000,
          output_tokens: 200,
          cache_read_tokens: 300,
          cache_write_tokens: 0,
          reasoning_tokens: 0,
          estimated_cost_micro_usd: 3_023,
          cache_saved_micro_usd: 428,
          total_duration_ms: 2_000,
          tps_sample_count: 1,
          tps_sum: 60.0,
          max_output_tps: 60.0,
          updated_at_ms: 1_776_000_005_000,
        },
      ],
    };
    const replacePushRes = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({ mode: 'plaintext', envelope: replaceEnv }),
      }),
      env
    );
    expect(replacePushRes.status).toBe(200);
    const replacePush = (await replacePushRes.json()) as SyncPushResponseV1;
    expect(replacePush.rollup_replace_supported).toBe(true);

    // Follow-up incremental push from Device A after replace_all_rollups
    const followUpRes = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: {
            ...makeEnvelope('dev-a', 'Workstation A', 500),
            hourly_deltas: [
              {
                provider_id: 'antigravity',
                model_id: 'gemini-4-neon',
                bucket_start_ms: 1_776_003_600_000,
                request_count: 1,
                observable_step_count: 1,
                input_tokens: 500,
                output_tokens: 100,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 3_000,
                cache_saved_micro_usd: 0,
                total_duration_ms: 1_000,
                tps_sample_count: 1,
                tps_sum: 50.0,
                max_output_tps: 50.0,
                updated_at_ms: 1_776_003_600_500,
              },
            ],
          },
        }),
      }),
      env
    );
    expect(followUpRes.status).toBe(200);
    const followUpPush = (await followUpRes.json()) as SyncPushResponseV1;

    // Both incremental puller (since=seqBeforeReplace) and fresh puller (since=0) must receive replace_all_rollups=true and zero legacy rows
    for (const since of [seqBeforeReplace, 0]) {
      const pullRes = await handleWorkerFetch(
        new Request(`https://sync.example.com/v1/sync/pull?since=${since}&exclude_device=dev-b`, {
          headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
        }),
        env
      );
      expect(pullRes.status).toBe(200);
      const pull = (await pullRes.json()) as SyncPullResponseV1;
      expect(pull.items).toHaveLength(1);
      const pulledEnv = pull.items[0].envelope!;
      expect(pulledEnv.replace_all_rollups).toBe(true);
      expect(pulledEnv.deleted_hourly_buckets).toBeUndefined();
      expect(pulledEnv.hourly_deltas.map((d) => d.model_id).sort()).toEqual([
        'gemini-4-hydrogen',
        'gemini-4-neon',
      ]);
    }

    // Subsequent incremental pull after followUpPush.server_seq_ms returns empty & next incremental stays non-replace
    const incPushRes = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: makeEnvelope('dev-a', 'Workstation A', 300),
        }),
      }),
      env
    );
    expect(incPushRes.status).toBe(200);

    const incPullRes = await handleWorkerFetch(
      new Request(
        `https://sync.example.com/v1/sync/pull?since=${followUpPush.server_seq_ms}&exclude_device=dev-b`,
        { headers: { Authorization: 'Bearer super-secret-sync-token-2026' } }
      ),
      env
    );
    const incPull = (await incPullRes.json()) as SyncPullResponseV1;
    expect(incPull.items).toHaveLength(1);
    expect(incPull.items[0].envelope?.replace_all_rollups).toBeUndefined();
    expect(incPull.items[0].envelope?.hourly_deltas.map((d) => d.model_id)).toEqual([
      'claude-sonnet-4-5',
    ]);
  });

  it('applies incremental deleted_hourly_buckets tombstones with LWW timestamp guard and clears on resurrection', async () => {
    const authHeaders = {
      Authorization: 'Bearer super-secret-sync-token-2026',
      'Content-Type': 'application/json',
    };

    const push1 = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: {
            ...makeEnvelope('dev-a', 'Workstation A', 100),
            hourly_deltas: [
              {
                provider_id: 'codex',
                model_id: 'codex-unknown',
                bucket_start_ms: 1_776_000_000_000,
                request_count: 1,
                observable_step_count: 0,
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 625,
                cache_saved_micro_usd: 0,
                total_duration_ms: 500,
                tps_sample_count: 1,
                tps_sum: 40.0,
                max_output_tps: 40.0,
                updated_at_ms: 1_776_000_001_000,
              },
              {
                provider_id: 'antigravity',
                model_id: 'antigravity-planner',
                bucket_start_ms: 1_776_000_000_000,
                request_count: 1,
                observable_step_count: 0,
                input_tokens: 200,
                output_tokens: 50,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 750,
                cache_saved_micro_usd: 0,
                total_duration_ms: 500,
                tps_sample_count: 1,
                tps_sum: 40.0,
                max_output_tps: 40.0,
                updated_at_ms: 1_776_000_010_000,
              },
            ],
          },
        }),
      }),
      env
    );
    const seq1 = ((await push1.json()) as SyncPushResponseV1).server_seq_ms;

    // Delete codex-unknown (deleted_at_ms >= updated_at_ms) AND attempt stale delete on antigravity-planner (deleted_at_ms < updated_at_ms)
    const pushDel = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: {
            ...makeEnvelope('dev-a', 'Workstation A', 200),
            hourly_deltas: [
              {
                provider_id: 'codex',
                model_id: 'gpt-5.3-codex',
                bucket_start_ms: 1_776_000_000_000,
                request_count: 1,
                observable_step_count: 0,
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 1_000,
                cache_saved_micro_usd: 0,
                total_duration_ms: 500,
                tps_sample_count: 1,
                tps_sum: 40.0,
                max_output_tps: 40.0,
                updated_at_ms: 1_776_000_002_000,
              },
            ],
            deleted_hourly_buckets: [
              {
                provider_id: 'codex',
                model_id: 'codex-unknown',
                bucket_start_ms: 1_776_000_000_000,
                deleted_at_ms: 1_776_000_002_000,
              },
              {
                provider_id: 'antigravity',
                model_id: 'antigravity-planner',
                bucket_start_ms: 1_776_000_000_000,
                deleted_at_ms: 1_776_000_005_000, // older than 1_776_000_010_000 -> must NOT delete row
              },
            ],
          },
        }),
      }),
      env
    );
    const seq2 = ((await pushDel.json()) as SyncPushResponseV1).server_seq_ms;

    // Incremental pull since seq1 should see gpt-5.3-codex and both tombstones
    const pullInc = await (
      await handleWorkerFetch(
        new Request(`https://sync.example.com/v1/sync/pull?since=${seq1}&exclude_device=dev-b`, {
          headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
        }),
        env
      )
    ).json() as SyncPullResponseV1;
    expect(pullInc.items[0].envelope?.hourly_deltas.map((d) => d.model_id)).toEqual(['gpt-5.3-codex']);
    expect(pullInc.items[0].envelope?.deleted_hourly_buckets).toHaveLength(2);

    // Full pull since=0 shows codex-unknown was deleted while antigravity-planner survived LWW
    const pullFull = await (
      await handleWorkerFetch(
        new Request('https://sync.example.com/v1/sync/pull?since=0&exclude_device=dev-b', {
          headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
        }),
        env
      )
    ).json() as SyncPullResponseV1;
    expect(pullFull.items[0].envelope?.hourly_deltas.map((d) => d.model_id).sort()).toEqual([
      'antigravity-planner',
      'gpt-5.3-codex',
    ]);

    // Resurrect codex-unknown -> clears its tombstone
    await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: {
            ...makeEnvelope('dev-a', 'Workstation A', 300),
            hourly_deltas: [
              {
                provider_id: 'codex',
                model_id: 'codex-unknown',
                bucket_start_ms: 1_776_000_000_000,
                request_count: 1,
                observable_step_count: 0,
                input_tokens: 100,
                output_tokens: 50,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated_cost_micro_usd: 625,
                cache_saved_micro_usd: 0,
                total_duration_ms: 500,
                tps_sample_count: 1,
                tps_sum: 40.0,
                max_output_tps: 40.0,
                updated_at_ms: 1_776_000_009_000,
              },
            ],
          },
        }),
      }),
      env
    );

    const pullAfterResurrect = await (
      await handleWorkerFetch(
        new Request(`https://sync.example.com/v1/sync/pull?since=${seq2}&exclude_device=dev-b`, {
          headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
        }),
        env
      )
    ).json() as SyncPullResponseV1;
    expect(pullAfterResurrect.items[0].envelope?.deleted_hourly_buckets).toBeUndefined();
    expect(pullAfterResurrect.items[0].envelope?.hourly_deltas.map((d) => d.model_id)).toEqual([
      'codex-unknown',
    ]);
  });

  it('prunes prior E2EE envelopes on replace_device_rollups=true while keeping continuation chunks', async () => {
    const authHeaders = {
      Authorization: 'Bearer super-secret-sync-token-2026',
      'Content-Type': 'application/json',
    };

    const postE2ee = async (seqMs: number, ciphertext: string, replaceDeviceRollups?: boolean) =>
      handleWorkerFetch(
        new Request('https://sync.example.com/v1/sync/push', {
          method: 'POST',
          headers: authHeaders,
          body: JSON.stringify({
            mode: 'e2ee',
            ...(replaceDeviceRollups !== undefined ? { replace_device_rollups: replaceDeviceRollups } : {}),
            encrypted_envelope: {
              schema_version: 1,
              device_id: 'dev-e2ee',
              seq_ms: seqMs,
              kdf_salt_hex: '00112233445566778899aabbccddeeff',
              nonce_hex: 'aabbccddeeff001122334455',
              ciphertext_b64: ciphertext,
            },
          }),
        }),
        env
      );

    await postE2ee(100, 'b2xkLTE=');
    await postE2ee(200, 'b2xkLTI=');
    // Replace batch 0
    const replaceResp = await (await postE2ee(300, 'bmV3LTA=', true)).json() as SyncPushResponseV1;
    expect(replaceResp.rollup_replace_supported).toBe(true);
    // Continuation batch 1
    await postE2ee(400, 'bmV3LTE=', false);

    const pull = await (
      await handleWorkerFetch(
        new Request('https://sync.example.com/v1/sync/pull?since=0&exclude_device=dev-b', {
          headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
        }),
        env
      )
    ).json() as SyncPullResponseV1;
    expect(pull.items.map((item) => item.encrypted_envelope?.ciphertext_b64)).toEqual([
      'bmV3LTA=',
      'bmV3LTE=',
    ]);
  });

  it('migrates legacy devices table missing full_replace_seq_ms cleanly', () => {
    const legacyDb = new DatabaseSync(':memory:');
    legacyDb.exec(`
      CREATE TABLE devices (
        device_id TEXT PRIMARY KEY,
        device_display_name TEXT NOT NULL,
        mode TEXT NOT NULL,
        last_seq_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
      );
      INSERT INTO devices (device_id, device_display_name, mode, last_seq_ms, updated_at_ms)
      VALUES ('dev-legacy-1', 'Legacy Box', 'plaintext', 500, 1776000000000);
    `);
    const legacyHub = new SyncHubCore(new NodeSqliteAdapter(legacyDb));
    const pushResp = legacyHub.push({
      mode: 'plaintext',
      envelope: {
        ...makeEnvelope('dev-legacy-1', 'Legacy Box', 700),
        replace_all_rollups: true,
      },
    });
    expect(pushResp.rollup_replace_supported).toBe(true);
    const pulled = legacyHub.pull(0, null, 10);
    expect(pulled.items).toHaveLength(1);
    expect(pulled.items[0].envelope?.replace_all_rollups).toBe(true);
    legacyDb.close();
  });

  it('stores and streams opaque E2EE envelopes without server inspection while preserving seq_ms AAD', async () => {
    const authHeaders = {
      Authorization: 'Bearer super-secret-sync-token-2026',
      'Content-Type': 'application/json',
    };

    const pushE2ee = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          mode: 'e2ee',
          encrypted_envelope: {
            schema_version: 1,
            device_id: 'dev-a',
            seq_ms: 1_776_000_123_456,
            kdf_salt_hex: '00112233445566778899aabbccddeeff',
            nonce_hex: 'aabbccddeeff001122334455',
            ciphertext_b64: 'ZmFrZV9jaXBoZXJ0ZXh0X2Zvcl90ZXN0',
          },
        }),
      }),
      env
    );
    expect(pushE2ee.status).toBe(200);

    const pullRes = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/pull?since=0&exclude_device=dev-b', {
        headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
      }),
      env
    );
    const pullData = (await pullRes.json()) as SyncPullResponseV1;
    expect(pullData.items).toHaveLength(1);
    expect(pullData.items[0].mode).toBe('e2ee');
    expect(pullData.items[0].encrypted_envelope?.seq_ms).toBe(1_776_000_123_456);
    expect(pullData.items[0].encrypted_envelope?.ciphertext_b64).toBe(
      'ZmFrZV9jaXBoZXJ0ZXh0X2Zvcl90ZXN0'
    );
  });

  it('rejects any push payload containing forbidden compliance fields (session_id, prompt, file_path)', async () => {
    const res = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: {
          Authorization: 'Bearer super-secret-sync-token-2026',
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: {
            ...makeEnvelope('dev-a', 'Workstation A', 100),
            session_id: 'secret-session-123',
          },
        }),
      }),
      env
    );
    expect(res.status).toBe(400);
    const body = (await res.json()) as { error: string };
    expect(body.error).toBe('COMPLIANCE_VIOLATION');
  });

  it('broadcasts real-time SSE sync_update events when another device pushes', async () => {
    const sseRes = await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/events', {
        headers: { Authorization: 'Bearer super-secret-sync-token-2026' },
      }),
      env
    );
    expect(sseRes.status).toBe(200);
    expect(sseRes.headers.get('content-type')).toContain('text/event-stream');

    const reader = sseRes.body?.getReader();
    expect(reader).toBeDefined();
    const decoder = new TextDecoder();

    const firstChunk = await reader!.read();
    expect(decoder.decode(firstChunk.value)).toContain(': connected');

    await handleWorkerFetch(
      new Request('https://sync.example.com/v1/sync/push', {
        method: 'POST',
        headers: {
          Authorization: 'Bearer super-secret-sync-token-2026',
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: makeEnvelope('dev-a', 'Workstation A', 500),
        }),
      }),
      env
    );

    const updateChunk = await reader!.read();
    const updateText = decoder.decode(updateChunk.value);
    expect(updateText).toContain('event: sync_update');
    expect(updateText).toContain('"device_id":"dev-a"');

    await reader!.cancel();
    expect(hub.activeSseCount).toBe(0);
  });

  it('pre-compiled bundle/index.js serves /healthz and handles push/pull identically to TS source', async () => {
    const bundleUrl = new URL('../../bundle/index.js', import.meta.url).href;
    const bundleMod = (await import(bundleUrl)) as {
      default: {
        fetch: (request: Request, env: WorkerEnv, ctx: CfExecutionContext) => Promise<Response>;
      };
      SyncHubDO: new (
        state: CfDurableObjectState,
        env: WorkerEnv
      ) => {
        fetch: (request: Request) => Promise<Response>;
      };
    };

    const adapter = new NodeSqliteAdapter(db);
    const bundledDo = new bundleMod.SyncHubDO(
      {
        storage: {
          sql: {
            exec: <T extends Record<string, unknown>>(
              query: string,
              ...bindings: Array<string | number | null>
            ) => ({
              toArray: () => adapter.exec<T>(query, ...bindings),
            }),
          },
        },
        acceptWebSocket: () => {},
        getWebSockets: () => [],
        setWebSocketAutoResponse: () => {},
      },
      {} as WorkerEnv
    );
    const bundledEnv: WorkerEnv = {
      SYNC_TOKEN: 'bundle-test-token',
      SYNC_HUB: {
        idFromName: (name: string) => ({ toString: () => name }),
        get: () => ({
          fetch: (input: RequestInfo | URL, init?: RequestInit) => {
            const req = input instanceof Request ? input : new Request(input, init);
            return bundledDo.fetch(req);
          },
        }),
      },
    };
    const dummyCtx: CfExecutionContext = {
      waitUntil: () => {},
      passThroughOnException: () => {},
    };

    const healthRes = await bundleMod.default.fetch(
      new Request('https://bundle.example.workers.dev/healthz'),
      bundledEnv,
      dummyCtx
    );
    expect(healthRes.status).toBe(200);
    const health = (await healthRes.json()) as { ok: boolean; service: string; protocol_version: number };
    expect(health).toEqual({ ok: true, service: 'tokenvane-sync-worker', protocol_version: 1 });

    const pushRes = await bundleMod.default.fetch(
      new Request('https://bundle.example.workers.dev/v1/sync/push', {
        method: 'POST',
        headers: {
          Authorization: 'Bearer bundle-test-token',
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          mode: 'plaintext',
          envelope: {
            ...makeEnvelope('dev-bundle-a', 'Bundle PC', 2400),
            replace_all_rollups: true,
          },
        }),
      }),
      bundledEnv,
      dummyCtx
    );
    expect(pushRes.status).toBe(200);
    const pushBody = (await pushRes.json()) as SyncPushResponseV1;
    expect(pushBody.rollup_replace_supported).toBe(true);

    const pullRes = await bundleMod.default.fetch(
      new Request('https://bundle.example.workers.dev/v1/sync/pull?since=0&exclude_device=dev-bundle-b', {
        headers: { Authorization: 'Bearer bundle-test-token' },
      }),
      bundledEnv,
      dummyCtx
    );
    expect(pullRes.status).toBe(200);
    const pullBody = (await pullRes.json()) as SyncPullResponseV1;
    expect(pullBody.items).toHaveLength(1);
    expect(pullBody.items[0].envelope?.replace_all_rollups).toBe(true);
    expect(pullBody.items[0].envelope?.hourly_deltas[0].input_tokens).toBe(2400);
    expect(pullBody.items[0].envelope?.subscription_snapshots[0].monthly_fee_micro_usd).toBe(
      20_000_000
    );
    expect(pullBody.items[0].envelope?.payg_snapshots).toHaveLength(1);
  });

  it('round-trips account fingerprints and observation times', () => {
    const db = new DatabaseSync(':memory:');
    const hub = new SyncHubCore(new NodeSqliteAdapter(db));
    const envelope = makeEnvelope('dev-a', 'Mac', 100);
    const [plain] = envelope.subscription_snapshots;
    envelope.subscription_snapshots = [
      { ...plain, account_key: 'v1:abc', observed_at_ms: 1_776_000_000_000 },
      { ...plain, window_id: '7d' },
    ];
    envelope.payg_snapshots = [
      {
        account_id: 'auto_codex',
        provider_id: 'codex',
        account_name: 'Codex Credits',
        enabled: true,
        currency: 'CREDITS',
        total_balance_micro: 120_000_000,
        granted_balance_micro: null,
        topped_up_balance_micro: null,
        remaining_manual_balance_micro_usd: null,
        monthly_budget_micro_usd: null,
        today_cost_micro_usd: 50_000,
        month_cost_micro_usd: 250_000,
        fetched_at_ms: 1_776_000_000_000,
        updated_at_ms: 1_776_000_000_000,
        device_scoped_spend: true,
        cycle_reset_ms: 1_776_500_051_000,
      },
    ];
    hub.push({ mode: 'plaintext', envelope });

    const pulledEnv = hub.pull(0, null, 10).items[0].envelope!;
    const [keyed, legacy] = pulledEnv.subscription_snapshots;
    expect(keyed).toMatchObject({ account_key: 'v1:abc', observed_at_ms: 1_776_000_000_000 });
    expect(legacy).not.toHaveProperty('account_key');
    expect(legacy).not.toHaveProperty('observed_at_ms');
    expect(pulledEnv.payg_snapshots?.[0]).toMatchObject({
      device_scoped_spend: true,
      cycle_reset_ms: 1_776_500_051_000,
    });
    db.close();
  });

  it('migrates legacy device_subscriptions table without monthly_fee_micro_usd cleanly', () => {
    const legacyDb = new DatabaseSync(':memory:');
    legacyDb.exec(`
      CREATE TABLE device_subscriptions (
        device_id TEXT NOT NULL,
        plan_id TEXT NOT NULL,
        window_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        plan_name TEXT NOT NULL,
        window_label TEXT NOT NULL,
        used_percent REAL NOT NULL,
        resets_at_ms INTEGER,
        source TEXT NOT NULL,
        server_seq_ms INTEGER NOT NULL,
        PRIMARY KEY (device_id, plan_id, window_id)
      );
    `);
    const legacyHub = new SyncHubCore(new NodeSqliteAdapter(legacyDb));
    const pushResp = legacyHub.push({
      mode: 'plaintext',
      envelope: makeEnvelope('dev-legacy', 'Legacy PC', 900),
    });
    expect(pushResp.subscriptions_stored).toBe(1);
    const pulled = legacyHub.pull(0, null, 10);
    expect(pulled.items[0].envelope?.subscription_snapshots[0].monthly_fee_micro_usd).toBe(
      20_000_000
    );
    expect(pulled.items[0].envelope?.payg_snapshots?.[0].account_id).toBe(
      'auto_deepseek_harness'
    );
    legacyDb.close();
  });

  it('reads only new hourly buckets on an incremental pull, however long the history is', () => {
    const queries: Array<[string, Array<string | number | null>]> = [];
    const inner = new NodeSqliteAdapter(db);
    const recording = new SyncHubCore({
      exec: (query, ...bindings) => {
        queries.push([query, bindings]);
        return inner.exec(query, ...bindings);
      },
    });
    const envelope = makeEnvelope('dev-a', 'Workstation A', 100);
    const [delta] = envelope.hourly_deltas;
    const bucket = (i: number) => ({ ...delta, bucket_start_ms: i * 3_600_000 });
    recording.push({
      mode: 'plaintext',
      envelope: { ...envelope, hourly_deltas: Array.from({ length: 300 }, (_, i) => bucket(i)) },
    });
    const { server_seq_ms: seq } = recording.push({
      mode: 'plaintext',
      envelope: { ...envelope, hourly_deltas: [bucket(300)] },
    });

    queries.length = 0;
    const pulled = recording.pull(seq - 1, 'dev-b');
    expect(pulled.items[0].envelope?.hourly_deltas.map((d) => d.bucket_start_ms)).toEqual([
      300 * 3_600_000,
    ]);
    const [query, bindings] = queries.find(([q]) => q.includes('FROM device_hourly_rollups'))!;
    const plan = db.prepare(`EXPLAIN QUERY PLAN ${query}`).all(...bindings) as Array<{
      detail: string;
    }>;
    expect(plan.map((p) => p.detail).join('\n')).toContain('idx_hub_rollups_seq (server_seq_ms>?)');

    expect(recording.pull(0, 'dev-b').items[0].envelope?.hourly_deltas).toHaveLength(301);
  });

  it('writes only quota rows that changed', () => {
    const base = makeEnvelope('dev-a', 'Workstation A', 100);
    const [sub] = base.subscription_snapshots;
    const windows = (percents: Record<string, number>) =>
      Object.entries(percents).map(([window_id, used_percent]) => ({
        ...sub,
        window_id,
        used_percent,
      }));
    const push = (percents: Record<string, number>) =>
      hub.push({
        mode: 'plaintext',
        envelope: { ...base, hourly_deltas: [], subscription_snapshots: windows(percents) },
      }).server_seq_ms;
    const storedSeqs = () =>
      Object.fromEntries(
        (
          db.prepare('SELECT window_id, server_seq_ms FROM device_subscriptions').all() as Array<{
            window_id: string;
            server_seq_ms: number;
          }>
        ).map((r) => [r.window_id, r.server_seq_ms])
      );

    const first = push({ '5h': 10, '7d': 20, opus: 30 });
    const second = push({ '5h': 11, '7d': 20 });
    expect(second).toBeGreaterThan(first);
    expect(storedSeqs()).toEqual({ '5h': second, '7d': first });
    const payg = db.prepare('SELECT server_seq_ms FROM device_payg_snapshots').all()[0];
    expect(payg).toEqual({ server_seq_ms: first });

    // A device that pulls after the change still receives the complete set.
    const snapshots = hub.pull(first, 'dev-b').items[0].envelope!.subscription_snapshots;
    expect(snapshots.map((s) => [s.window_id, s.used_percent])).toEqual([
      ['5h', 11],
      ['7d', 20],
    ]);
  });

  it('ignores an upload without changes instead of writing and announcing it', async () => {
    const envelope = { ...makeEnvelope('dev-a', 'Workstation A', 100), hourly_deltas: [] };
    const first = hub.push({ mode: 'plaintext', envelope });

    const reader = hub.createSseResponse().body!.getReader();
    await reader.read(); // ": connected"
    const changesBefore = db.prepare('SELECT total_changes() AS n').all()[0];
    const repeat = hub.push({ mode: 'plaintext', envelope });
    expect(repeat).toEqual(first);
    expect(db.prepare('SELECT total_changes() AS n').all()[0]).toEqual(changesBefore);
    expect(hub.pull(first.server_seq_ms, 'dev-b').items).toHaveLength(0);

    // The next frame subscribers see belongs to the rename, not to the repeated upload.
    const renamed = hub.push({
      mode: 'plaintext',
      envelope: { ...envelope, device_display_name: 'Renamed' },
    });
    const frame = new TextDecoder().decode((await reader.read()).value);
    expect(frame).toContain(`"seq_ms":${renamed.server_seq_ms}`);
    await reader.cancel();
  });

  it('ignores buckets and deletions it already stored, as after a lost answer', () => {
    const base = makeEnvelope('dev-a', 'Workstation A', 100);
    const [delta] = base.hourly_deltas;
    const envelope = {
      ...base,
      hourly_deltas: [delta],
      deleted_hourly_buckets: [
        {
          provider_id: delta.provider_id,
          model_id: 'gone',
          bucket_start_ms: delta.bucket_start_ms,
          deleted_at_ms: 5,
        },
      ],
    };
    const first = hub.push({ mode: 'plaintext', envelope });
    const changes = () => db.prepare('SELECT total_changes() AS n').all()[0].n;
    const before = changes();
    expect(hub.push({ mode: 'plaintext', envelope })).toEqual(first);
    expect(changes()).toBe(before);

    const updated = hub.push({
      mode: 'plaintext',
      envelope: { ...envelope, hourly_deltas: [{ ...delta, input_tokens: 101 }] },
    });
    expect(updated.server_seq_ms).toBeGreaterThan(first.server_seq_ms);
  });

  it('keeps the newest 500 encrypted envelopes per device', () => {
    const push = (device_id: string, seq_ms: number) =>
      hub.push({
        mode: 'e2ee',
        encrypted_envelope: {
          schema_version: 1,
          device_id,
          seq_ms,
          kdf_salt_hex: '00',
          nonce_hex: '00',
          ciphertext_b64: 'AA==',
        },
      });
    push('dev-b', 1);
    for (let i = 1; i <= 503; i++) push('dev-a', i);
    const rows = db
      .prepare('SELECT device_id, payload_json FROM e2ee_envelopes ORDER BY id')
      .all() as Array<{ device_id: string; payload_json: string }>;
    const ofA = rows.filter((r) => r.device_id === 'dev-a');
    expect(rows).toHaveLength(501);
    expect(JSON.parse(ofA[0].payload_json).seq_ms).toBe(4);
    expect(JSON.parse(ofA[499].payload_json).seq_ms).toBe(503);
  });
});

describe('live relay', () => {
  class FakeSocket implements LiveSocket {
    received: Array<Record<string, unknown>> = [];
    closed = false;
    private attachment: unknown = null;

    send(data: string): void {
      this.received.push(JSON.parse(data));
    }
    close(): void {
      this.closed = true;
    }
    serializeAttachment(value: unknown): void {
      this.attachment = structuredClone(value);
    }
    deserializeAttachment(): unknown {
      return structuredClone(this.attachment);
    }
    take(): Array<Record<string, unknown>> {
      return this.received.splice(0);
    }
  }

  let sockets: FakeSocket[];
  let relay: LiveRelay;
  const join = (deviceId: string) => {
    const socket = new FakeSocket();
    sockets.push(socket);
    relay.join(socket, deviceId);
    return socket;
  };
  const watch = (socket: FakeSocket, on: boolean) =>
    relay.message(socket, JSON.stringify({ type: 'watch', on }));
  const usage = (deviceId: string, extra: object = {}) =>
    JSON.stringify({
      type: 'usage',
      payload: {
        mode: 'plaintext',
        envelope: { ...makeEnvelope(deviceId, deviceId, 1234), ...extra },
      },
    });

  beforeEach(() => {
    sockets = [];
    relay = new LiveRelay(() => sockets);
  });

  it('tells devices how many others are watching and relays usage only to those', () => {
    const [mac, pc, phone] = ['mac', 'pc', 'phone'].map(join);
    sockets.forEach((s) => s.take());

    watch(phone, true);
    expect(mac.take()).toEqual([{ type: 'viewers', count: 1 }]);
    expect(phone.take()).toEqual([{ type: 'viewers', count: 0 }]);
    pc.take();

    relay.message(mac, usage('mac'));
    expect(mac.take()).toEqual([]);
    expect(pc.take()).toEqual([]);
    const [frame] = phone.take() as Array<{ type: string; item: SyncPullResponseV1['items'][0] }>;
    expect(frame.type).toBe('usage');
    expect(frame.item).toMatchObject({ mode: 'plaintext', device_id: 'mac' });
    expect(frame.item.envelope?.hourly_deltas[0].input_tokens).toBe(1234);

    watch(phone, false);
    expect(mac.take()).toEqual([{ type: 'viewers', count: 0 }]);
  });

  it('counts a watching device once across a reconnect and forgets it when it leaves', () => {
    const mac = join('mac');
    const stale = join('phone');
    watch(stale, true);
    const phone = join('phone');
    expect(stale.closed).toBe(true);
    watch(phone, true);
    expect(mac.take().at(-1)).toEqual({ type: 'viewers', count: 1 });

    relay.leave(stale); // The close event of the replaced connection arrives late.
    expect(mac.take()).toEqual([]);
    relay.leave(phone);
    expect(mac.take()).toEqual([{ type: 'viewers', count: 0 }]);
  });

  it('drops malformed, foreign and sensitive messages', () => {
    const mac = join('mac');
    const phone = join('phone');
    watch(phone, true);
    sockets.forEach((s) => s.take());
    for (const raw of [
      'not json',
      'null',
      new ArrayBuffer(4),
      usage('pc'),
      usage('mac', { session_id: 'secret' }),
      usage('mac', { replace_all_rollups: true }),
      usage('mac', { device_display_name: 'x'.repeat(300_000) }),
      JSON.stringify({ type: 'usage', payload: { mode: 'other' } }),
    ]) {
      relay.message(mac, raw);
    }
    expect(phone.take()).toEqual([]);
  });

  it('stores an unchanged upload again when other devices may have seen other numbers live', () => {
    const db = new DatabaseSync(':memory:');
    const hub = new SyncHubCore(new NodeSqliteAdapter(db));
    const upload = { mode: 'plaintext' as const, envelope: makeEnvelope('mac', 'Mac', 1) };
    const first = hub.push(upload).server_seq_ms;
    expect(hub.push(upload).server_seq_ms).toBe(first);

    const envelope = { ...upload.envelope, generated_at_ms: upload.envelope.generated_at_ms + 5 };
    const again = hub.push({ ...upload, envelope, refresh_snapshots: true }).server_seq_ms;
    expect(again).toBeGreaterThan(first);
    const [item] = hub.pull(first, null).items;
    expect(item.envelope?.hourly_deltas).toEqual([]);
    expect(item.envelope?.subscription_snapshots).toHaveLength(1);
    expect(item.envelope?.generated_at_ms).toBe(envelope.generated_at_ms);
    db.close();
  });

  it('announces stored uploads to every connected device', () => {
    const db = new DatabaseSync(':memory:');
    const hub = new SyncHubCore(new NodeSqliteAdapter(db), (event) => relay.announce(event));
    const phone = join('phone');
    phone.take();
    const { server_seq_ms } = hub.push({
      mode: 'plaintext',
      envelope: makeEnvelope('mac', 'Mac', 1),
    });
    expect(phone.take()).toEqual([
      { type: 'sync_update', seq_ms: server_seq_ms, device_id: 'mac', mode: 'plaintext' },
    ]);
    db.close();
  });

  it('persists and returns subscription changed_at_ms across plaintext push/pull and older schemas', () => {
    const db = new DatabaseSync(':memory:');
    // Simulate a pre-upgrade device_subscriptions table without changed_at_ms.
    db.exec(`
      CREATE TABLE device_subscriptions (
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
        server_seq_ms INTEGER NOT NULL,
        PRIMARY KEY (device_id, plan_id, window_id)
      );
    `);
    const hub = new SyncHubCore(new NodeSqliteAdapter(db));
    const t = 1_770_000_000_000;
    const baseEnv = makeEnvelope('mac', 'Mac', 1);
    const envelope = {
      ...baseEnv,
      subscription_snapshots: [
        {
          ...baseEnv.subscription_snapshots[0],
          observed_at_ms: t,
          changed_at_ms: t - 10_000_000,
        },
      ],
    };
    hub.push({ mode: 'plaintext', envelope });
    const [pulled] = hub.pull(0, null).items;
    expect(pulled.envelope?.subscription_snapshots[0]).toMatchObject({
      observed_at_ms: t,
      changed_at_ms: t - 10_000_000,
    });
    db.close();
  });

  it('preserves full plaintext history lower bound across mixed-mode paginated pulls via history_since', async () => {
    const db = new DatabaseSync(':memory:');
    const hub = new SyncHubCore(new NodeSqliteAdapter(db));
    const baseEnv = makeEnvelope('mac', 'Mac', 10);
    const janBucket = { ...baseEnv.hourly_deltas[0], bucket_start_ms: 1_767_225_600_000, request_count: 10 };
    const febBucket = { ...baseEnv.hourly_deltas[0], bucket_start_ms: 1_769_904_000_000, request_count: 2 };

    // 1. Plaintext Mac does a full replacement early (seq 1).
    hub.push({
      mode: 'plaintext',
      envelope: { ...baseEnv, replace_all_rollups: true, hourly_deltas: [janBucket] },
    });
    // 2. Encrypted peer pushes 12 items (pushing Mac past a 10-item first page).
    for (let i = 0; i < 12; i += 1) {
      hub.push({
        mode: 'e2ee',
        encrypted_envelope: {
          schema_version: 1,
          device_id: 'enc-phone',
          kdf: 'pbkdf2-hmac-sha256',
          kdf_iterations: 600_000,
          kdf_salt_hex: '01'.repeat(16),
          cipher: 'aes-256-gcm',
          nonce_hex: '02'.repeat(12),
          ciphertext_b64: 'YWJjZA==',
        },
      });
    }
    // 3. Plaintext Mac pushes an incremental update later (last_seq_ms > all 12 E2EE items).
    hub.push({
      mode: 'plaintext',
      envelope: { ...baseEnv, since_watermark_ms: 10, hourly_deltas: [febBucket] },
    });

    const r1 = await hub.handleHubRequest(new Request('https://sync.local/v1/sync/pull?since=0&limit=10'));
    const p1 = (await r1.json()) as { has_more: boolean; next_since_ms: number; items: Array<{ device_id: string }> };
    expect(p1.has_more).toBe(true);
    expect(p1.items.every((i) => i.device_id === 'enc-phone')).toBe(true);

    const r2 = await hub.handleHubRequest(
      new Request(`https://sync.local/v1/sync/pull?since=${p1.next_since_ms}&history_since=0&limit=10`)
    );
    const p2 = (await r2.json()) as {
      has_more: boolean;
      items: Array<{ device_id: string; envelope: { since_watermark_ms: number; replace_all_rollups?: boolean; hourly_deltas: Array<{ request_count: number }> } | null }>;
    };
    expect(p2.has_more).toBe(false);
    const macItem = p2.items.find((i) => i.device_id === 'mac')!;
    expect(macItem.envelope?.since_watermark_ms).toBe(0);
    expect(macItem.envelope?.replace_all_rollups).toBe(true);
    expect(macItem.envelope?.hourly_deltas.map((d) => d.request_count)).toEqual([10, 2]);
    db.close();
  });
});
