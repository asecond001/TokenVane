import {
  jsonResponse,
  LiveRelay,
  SyncHubCore,
  verifyBearerToken,
  type SqlAdapter,
} from './hub.js';

export interface WorkerEnv {
  SYNC_TOKEN?: string;
  SYNC_HUB: CfDurableObjectNamespace;
}

class CfSqlStorageAdapter implements SqlAdapter {
  private readonly sql: CfSqlStorage;

  constructor(sql: CfSqlStorage) {
    this.sql = sql;
  }

  exec<T extends Record<string, unknown> = Record<string, unknown>>(
    query: string,
    ...bindings: Array<string | number | null>
  ): T[] {
    return this.sql.exec<T>(query, ...bindings).toArray();
  }
}

export class SyncHubDO {
  private readonly state: CfDurableObjectState;
  private readonly relay: LiveRelay;
  private readonly hub: SyncHubCore;

  constructor(state: CfDurableObjectState, _env: WorkerEnv) {
    this.state = state;
    this.relay = new LiveRelay(() => state.getWebSockets());
    this.hub = new SyncHubCore(new CfSqlStorageAdapter(state.storage.sql), (event) =>
      this.relay.announce(event)
    );
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === '/v1/sync/live') {
      return this.openLive(request, url.searchParams.get('device_id')?.trim() ?? '');
    }
    return this.hub.handleHubRequest(request);
  }

  private openLive(request: Request, deviceId: string): Response {
    if (request.headers.get('Upgrade')?.toLowerCase() !== 'websocket' || !deviceId) {
      return jsonResponse(
        { ok: false, error: 'UPGRADE_REQUIRED', message: 'Expected a WebSocket with device_id' },
        426
      );
    }
    const pair = new WebSocketPair();
    // Accepted this way the object may hibernate between messages, and keepalives do not wake it.
    this.state.acceptWebSocket(pair[1]);
    this.state.setWebSocketAutoResponse(new WebSocketRequestResponsePair('ping', 'pong'));
    this.relay.join(pair[1], deviceId);
    return new Response(null, { status: 101, webSocket: pair[0] } as ResponseInit);
  }

  webSocketMessage(socket: CfServerWebSocket, message: string | ArrayBuffer): void {
    this.relay.message(socket, message);
  }

  webSocketClose(socket: CfServerWebSocket): void {
    this.relay.leave(socket);
    socket.close(1000);
  }

  webSocketError(socket: CfServerWebSocket): void {
    this.relay.leave(socket);
  }
}

export async function handleWorkerFetch(
  request: Request,
  env: WorkerEnv
): Promise<Response> {
  const url = new URL(request.url);

  if (request.method === 'GET' && url.pathname === '/healthz') {
    return jsonResponse(
      {
        ok: true,
        service: 'tokenvane-sync-worker',
        protocol_version: 1,
      },
      200
    );
  }

  if (url.pathname.startsWith('/v1/sync/')) {
    const auth = await verifyBearerToken(
      request.headers.get('Authorization'),
      env.SYNC_TOKEN
    );
    if (!auth.ok) {
      return jsonResponse(
        {
          ok: false,
          error: auth.status === 503 ? 'SERVER_MISCONFIGURED' : 'UNAUTHORIZED',
          message: auth.message,
        },
        auth.status
      );
    }

    const stub = env.SYNC_HUB.get(env.SYNC_HUB.idFromName('global-sync-hub'));
    return stub.fetch(request);
  }

  return jsonResponse({ ok: false, error: 'NOT_FOUND', message: 'Not found' }, 404);
}

export default {
  fetch(request: Request, env: WorkerEnv, _ctx: CfExecutionContext): Promise<Response> {
    return handleWorkerFetch(request, env);
  },
};
