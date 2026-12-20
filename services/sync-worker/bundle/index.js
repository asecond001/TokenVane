import { jsonResponse, LiveRelay, SyncHubCore, verifyBearerToken, } from './hub.js';
class CfSqlStorageAdapter {
    sql;
    constructor(sql) {
        this.sql = sql;
    }
    exec(query, ...bindings) {
        return this.sql.exec(query, ...bindings).toArray();
    }
}
export class SyncHubDO {
    state;
    relay;
    hub;
    constructor(state, _env) {
        this.state = state;
        this.relay = new LiveRelay(() => state.getWebSockets());
        this.hub = new SyncHubCore(new CfSqlStorageAdapter(state.storage.sql), (event) => this.relay.announce(event));
    }
    async fetch(request) {
        const url = new URL(request.url);
        if (url.pathname === '/v1/sync/live') {
            return this.openLive(request, url.searchParams.get('device_id')?.trim() ?? '');
        }
        return this.hub.handleHubRequest(request);
    }
    openLive(request, deviceId) {
        if (request.headers.get('Upgrade')?.toLowerCase() !== 'websocket' || !deviceId) {
            return jsonResponse({ ok: false, error: 'UPGRADE_REQUIRED', message: 'Expected a WebSocket with device_id' }, 426);
        }
        const pair = new WebSocketPair();
        this.state.acceptWebSocket(pair[1]);
        this.state.setWebSocketAutoResponse(new WebSocketRequestResponsePair('ping', 'pong'));
        this.relay.join(pair[1], deviceId);
        return new Response(null, { status: 101, webSocket: pair[0] });
    }
    webSocketMessage(socket, message) {
        this.relay.message(socket, message);
    }
    webSocketClose(socket) {
        this.relay.leave(socket);
        socket.close(1000);
    }
    webSocketError(socket) {
        this.relay.leave(socket);
    }
}
export async function handleWorkerFetch(request, env) {
    const url = new URL(request.url);
    if (request.method === 'GET' && url.pathname === '/healthz') {
        return jsonResponse({
            ok: true,
            service: 'tokenvane-sync-worker',
            protocol_version: 1,
        }, 200);
    }
    if (url.pathname.startsWith('/v1/sync/')) {
        const auth = await verifyBearerToken(request.headers.get('Authorization'), env.SYNC_TOKEN);
        if (!auth.ok) {
            return jsonResponse({
                ok: false,
                error: auth.status === 503 ? 'SERVER_MISCONFIGURED' : 'UNAUTHORIZED',
                message: auth.message,
            }, auth.status);
        }
        const stub = env.SYNC_HUB.get(env.SYNC_HUB.idFromName('global-sync-hub'));
        return stub.fetch(request);
    }
    return jsonResponse({ ok: false, error: 'NOT_FOUND', message: 'Not found' }, 404);
}
export default {
    fetch(request, env, _ctx) {
        return handleWorkerFetch(request, env);
    },
};
