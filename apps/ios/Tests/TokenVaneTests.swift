import CommonCrypto
import CryptoKit
import Foundation
import Network
import SQLite3
import SwiftUI
import XCTest
@testable import TokenVane

private final class MockProtocolRegistry: @unchecked Sendable {
    static let shared = MockProtocolRegistry()
    private let lock = NSLock()
    private var handlers: [String: @Sendable (URLRequest) throws -> (HTTPURLResponse, Data)] = [:]

    func setHandler(
        id: String,
        handler: (@Sendable (URLRequest) throws -> (HTTPURLResponse, Data))?
    ) {
        lock.lock()
        defer { lock.unlock() }
        if let handler {
            handlers[id] = handler
        } else {
            handlers.removeValue(forKey: id)
        }
    }

    func handler(for id: String) -> (@Sendable (URLRequest) throws -> (HTTPURLResponse, Data))? {
        lock.lock()
        defer { lock.unlock() }
        return handlers[id]
    }
}

/// A WebSocket endpoint on this machine that plays the Worker's live channel.
private final class LiveServer: @unchecked Sendable {
    private let listener: NWListener
    private let queue = DispatchQueue(label: "tokenvane.test.live")
    private let lock = NSLock()
    private var connections: [NWConnection] = []
    private var texts: [String] = []

    var received: [String] { lock.withLock { texts } }
    var openConnections: Int { lock.withLock { connections.count } }

    init() throws {
        let options = NWProtocolWebSocket.Options()
        let parameters = NWParameters.tcp
        parameters.defaultProtocolStack.applicationProtocols.insert(options, at: 0)
        listener = try NWListener(using: parameters)
        options.setClientRequestHandler(queue) { _, _ in
            NWProtocolWebSocket.Response(status: .accept, subprotocol: nil)
        }
    }

    func start() async throws -> UInt16 {
        listener.newConnectionHandler = { [weak self] connection in
            guard let self else { return }
            connection.start(queue: self.queue)
            self.lock.withLock { self.connections.append(connection) }
            self.receive(on: connection)
        }
        listener.start(queue: queue)
        for _ in 0..<200 {
            if listener.state == .ready, let port = listener.port { return port.rawValue }
            try await Task.sleep(for: .milliseconds(10))
        }
        throw URLError(.cannotConnectToHost)
    }

    func send(_ text: String) {
        let context = NWConnection.ContentContext(
            identifier: "text", metadata: [NWProtocolWebSocket.Metadata(opcode: .text)]
        )
        for connection in lock.withLock({ connections }) {
            connection.send(content: Data(text.utf8), contentContext: context, completion: .idempotent)
        }
    }

    func stop() {
        listener.cancel()
        lock.withLock { connections }.forEach { $0.cancel() }
    }

    private func receive(on connection: NWConnection) {
        connection.receiveMessage { [weak self] data, context, _, error in
            guard let self else { return }
            let metadata = context?.protocolMetadata(definition: NWProtocolWebSocket.definition)
                as? NWProtocolWebSocket.Metadata
            if error != nil || metadata == nil || metadata?.opcode == .close {
                self.lock.withLock { self.connections.removeAll { $0 === connection } }
                connection.cancel()
                return
            }
            if let data, let text = String(data: data, encoding: .utf8) {
                self.lock.withLock { self.texts.append(text) }
            }
            self.receive(on: connection)
        }
    }
}

private final class MockURLProtocol: URLProtocol {
    override class func canInit(with request: URLRequest) -> Bool {
        request.url?.scheme?.hasPrefix("ws") != true
    }

    override class func canonicalRequest(for request: URLRequest) -> URLRequest {
        request
    }

    override func startLoading() {
        let id = request.value(forHTTPHeaderField: "X-Mock-Id") ?? ""
        guard let handler = MockProtocolRegistry.shared.handler(for: id) else {
            client?.urlProtocol(
                self,
                didFailWithError: NSError(
                    domain: "MockURLProtocol",
                    code: -1,
                    userInfo: [NSLocalizedDescriptionKey: "Missing handler for \(id)"]
                )
            )
            return
        }
        do {
            let (response, data) = try handler(request)
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: data)
            client?.urlProtocolDidFinishLoading(self)
        } catch {
            client?.urlProtocol(self, didFailWithError: error)
        }
    }

    override func stopLoading() {}
}

private final class AtomicCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var value = 0

    func incrementAndGet() -> Int {
        lock.lock()
        defer { lock.unlock() }
        value += 1
        return value
    }

    func get() -> Int {
        lock.lock()
        defer { lock.unlock() }
        return value
    }
}

final class TokenVaneTests: XCTestCase {
    private func makeTempDir() throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("tokenvane-ios-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func makeMockSession(id: String) -> URLSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [MockURLProtocol.self]
        config.httpAdditionalHeaders = ["X-Mock-Id": id]
        return URLSession(configuration: config)
    }

    func testPlaintextAndE2EEIngestRollupSpeedAndSnapshotIsolation() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let dbURL = tempDir.appendingPathComponent("test.sqlite")
        let snapshotURL = tempDir.appendingPathComponent("Snapshots/widget-dashboard.json")
        let actor = try CoreClientActor(dbPath: dbURL.path, localDeviceName: "iPhone-Test", snapshotURL: snapshotURL)

        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let hourMs: Int64 = 3_600_000
        let bucketStart = (nowMs / hourMs) * hourMs

        let innerEnvelope: [String: Any] = [
            "schema_version": 1,
            "device_id": "macbook-air-e2ee",
            "device_display_name": "MacBook-Air",
            "generated_at_ms": nowMs,
            "since_watermark_ms": 0,
            "hourly_deltas": [
                [
                    "provider_id": "claude_code",
                    "model_id": "claude-sonnet-4-5",
                    "bucket_start_ms": bucketStart,
                    "request_count": 4,
                    "observable_step_count": 0,
                    "input_tokens": 20_000,
                    "output_tokens": 5_000,
                    "cache_read_tokens": 10_000,
                    "cache_write_tokens": 0,
                    "reasoning_tokens": 0,
                    "estimated_cost_micro_usd": 240_000,
                    "cache_saved_micro_usd": 45_000,
                    "total_duration_ms": 12_000,
                    "tps_sample_count": 4,
                    "tps_sum": 260.0,
                    "max_output_tps": 74.0,
                    "updated_at_ms": nowMs
                ]
            ],
            "subscription_snapshots": [
                [
                    "plan_id": "claude_max_5x",
                    "provider_id": "claude_code",
                    "plan_name": "Claude Max 5x",
                    "window_id": "5h",
                    "window_label": "5h",
                    "used_percent": 55.5,
                    "resets_at_ms": nowMs + 7_200_000,
                    "source": "local_estimation"
                ]
            ]
        ]

        let passphrase = "ios-cross-platform-secret"
        let salt = Data((0..<16).map { UInt8($0 + 1) })
        let nonce = Data((0..<12).map { UInt8(100 + $0) })
        let seqMs: Int64 = 808
        let encryptedEnvelope = try encryptEnvelopeForTest(
            innerEnvelope: innerEnvelope,
            deviceId: "macbook-air-e2ee",
            seqMs: seqMs,
            passphrase: passphrase,
            salt: salt,
            nonce: nonce
        )

        let pullObj: [String: Any] = [
            "ok": true,
            "server_seq_ms": seqMs,
            "next_since_ms": seqMs + 1,
            "has_more": false,
            "items": [
                [
                    "mode": "e2ee",
                    "seq_ms": seqMs,
                    "device_id": "macbook-air-e2ee",
                    "encrypted_envelope": encryptedEnvelope
                ]
            ]
        ]
        let pullData = try JSONSerialization.data(withJSONObject: pullObj)
        let pullJSON = String(data: pullData, encoding: .utf8)!

        // Wrong passphrase must fail cleanly without advancing watermark
        do {
            _ = try await actor.ingestPullResponse(bodyJSON: pullJSON, e2eePassphrase: "wrong-passphrase")
            XCTFail("Expected wrong passphrase error")
        } catch {
            // Expected error
        }
        let bootAfterFail = try await actor.getBootstrap()
        XCTAssertEqual(bootAfterFail.syncConfig.lastPullWatermarkMs, 0)

        // Correct passphrase ingests atomically
        let outcome = try await actor.ingestPullResponse(bodyJSON: pullJSON, e2eePassphrase: passphrase)
        XCTAssertEqual(outcome.envelopesApplied, 1)
        XCTAssertEqual(outcome.hourlyBucketsApplied, 1)
        XCTAssertEqual(outcome.nextSinceMs, seqMs + 1)

        // Speed query must fallback to hourly rollups with fromHourlyRollups = true
        let filter = AnalyticsFilterDTO(startMs: bucketStart - hourMs, endMs: nowMs + hourMs)
        let speed = try await actor.querySpeedLatency(filter: filter)
        XCTAssertTrue(speed.fromHourlyRollups)
        XCTAssertEqual(speed.providers.count, 1)
        XCTAssertEqual(speed.providers.first?.meanTps ?? 0, 65.0, accuracy: 0.01)

        // Atomic widget snapshot must exist, include dayKey, and stay well below 8 KB
        XCTAssertTrue(FileManager.default.fileExists(atPath: snapshotURL.path))
        let snapData = try Data(contentsOf: snapshotURL)
        XCTAssertLessThan(snapData.count, 8192)
        let loaded = AppGroupPaths.loadWidgetSnapshot(from: snapshotURL)
        XCTAssertEqual(loaded?.todayTokens, 35_000)
        XCTAssertEqual(loaded?.primaryQuotas.count, 1)
        XCTAssertFalse(loaded?.dayKey?.isEmpty ?? true)
    }

    func testSSEFrameParserChunkedStream() {
        var parser = SSEFrameParser()
        let chunk1 = Data(": heartbeat\n\nevent: sync_up".utf8)
        let chunk2 = Data("date\ndata: {\"seq_ms\":123".utf8)
        let chunk3 = Data(",\"device_id\":\"win\"}\r\n\r\n".utf8)

        XCTAssertTrue(parser.feed(data: chunk1).isEmpty)
        XCTAssertTrue(parser.feed(data: chunk2).isEmpty)
        let frames = parser.feed(data: chunk3)
        XCTAssertEqual(frames.count, 1)
        XCTAssertEqual(frames.first?.event, "sync_update")
        XCTAssertEqual(frames.first?.data, "{\"seq_ms\":123,\"device_id\":\"win\"}")
    }

    func testPairingPayloadAndSecretStore() throws {
        let raw = "{\"v\":1,\"url\":\"https://sync.example.workers.dev/\",\"token\":\"secret-tok\",\"e2ee\":true}"
        let parsed = try DesktopPairingPayload.parse(raw)
        XCTAssertEqual(parsed.url, "https://sync.example.workers.dev")
        XCTAssertEqual(parsed.token, "secret-tok")
        XCTAssertTrue(parsed.e2ee)
        XCTAssertNil(parsed.key)

        let deepLink = "tokenvane://pair?v=1&url=https%3A%2F%2Fsync.example.workers.dev%2F&token=secret-tok&e2ee=1&key=my-pass"
        let parsedLink = try DesktopPairingPayload.parse(deepLink)
        XCTAssertEqual(parsedLink.url, "https://sync.example.workers.dev")
        XCTAssertEqual(parsedLink.token, "secret-tok")
        XCTAssertTrue(parsedLink.e2ee)
        XCTAssertEqual(parsedLink.key, "my-pass")

        XCTAssertThrowsError(try DesktopPairingPayload.parse("{\"v\":2,\"url\":\"https://x.com\",\"token\":\"t\",\"e2ee\":false}"))
        XCTAssertThrowsError(try DesktopPairingPayload.parse("{\"v\":1,\"url\":\"ftp://x.com\",\"token\":\"t\",\"e2ee\":false}"))

        let store = InMemorySecretStore()
        try store.saveSecret("tok-123", account: .syncBearerToken)
        XCTAssertEqual(try store.loadSecret(account: .syncBearerToken), "tok-123")
        try store.deleteSecret(account: .syncBearerToken)
        XCTAssertNil(try store.loadSecret(account: .syncBearerToken))
    }

    @MainActor
    func testSyncCoordinatorSingleFlightCoalescesConcurrentPullsAndFollowUp() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("sync-sf.sqlite").path,
            localDeviceName: "iPhone-SF",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        _ = try await actor.updateSyncConfig(
            enabled: true,
            workerURL: "https://mock-sf.tokenvane.local",
            e2eeEnabled: false
        )
        let secrets = InMemorySecretStore(initial: [.syncBearerToken: "tok-sf"])
        let mockId = "sf-\(UUID().uuidString)"
        let counter = AtomicCounter()

        let firstGate = DispatchSemaphore(value: 0)
        MockProtocolRegistry.shared.setHandler(id: mockId) { req in
            let count = counter.incrementAndGet()
            if count == 1 {
                // Hold the first request briefly until concurrent callers enqueue a follow-up.
                _ = firstGate.wait(timeout: .now() + 2.0)
            }
            let seq = Int64(count * 100)
            let payload: [String: Any] = [
                "ok": true,
                "server_seq_ms": seq,
                "next_since_ms": seq + 1,
                "has_more": false,
                "items": []
            ]
            let data = try JSONSerialization.data(withJSONObject: payload)
            let resp = HTTPURLResponse(url: req.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
            return (resp, data)
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }

        let coordinator = SyncCoordinator(core: actor, secrets: secrets, session: makeMockSession(id: mockId))

        async let pull1 = coordinator.pullIncremental()
        try await Task.sleep(for: .milliseconds(40))
        async let pull2 = coordinator.pullIncremental()
        async let pull3 = coordinator.pullIncremental()
        try await Task.sleep(for: .milliseconds(25))
        firstGate.signal()

        let results = await (pull1, pull2, pull3)
        XCTAssertTrue(results.0)
        XCTAssertTrue(results.1)
        XCTAssertTrue(results.2)
        // First pull + exactly one coalesced follow-up pass.
        XCTAssertEqual(counter.get(), 2)
        let boot = try await actor.getBootstrap()
        XCTAssertEqual(boot.syncConfig.lastPullWatermarkMs, 201)
    }

    /// Switching Workers while the previous one still has to answer: its position must not stick, or the new
    /// Worker's older records would never be pulled, and neither Worker may see the other's token.
    @MainActor
    func testSwitchingWorkersDuringPullKeepsPositionAndTokensApart() async throws {
        final class RequestLog: @unchecked Sendable {
            private let lock = NSLock()
            private var entries: [String] = []
            var all: [String] { lock.withLock { entries } }
            func add(_ entry: String) { lock.withLock { entries.append(entry) } }
        }
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let core = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("switch.sqlite").path,
            localDeviceName: "iPhone-Switch",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = InMemorySecretStore()
        func connect(_ url: String?, _ token: String) async throws {
            try await core.saveSyncConnection(
                enabled: true, workerURL: url, bearerToken: token, e2eeEnabled: false, passphrase: "", secrets: secrets
            )
        }
        try await connect("https://old.tokenvane.local", "old-tok")

        // A rejected configuration (no address) keeps the working pair.
        do {
            try await connect(nil, "new-tok")
            XCTFail("sync cannot be enabled without an address")
        } catch {
            XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "old-tok")
        }

        let mockId = "switch-\(UUID().uuidString)"
        let gate = DispatchSemaphore(value: 0)
        let log = RequestLog()
        MockProtocolRegistry.shared.setHandler(id: mockId) { request in
            let host = request.url?.host ?? ""
            let since = URLComponents(url: request.url!, resolvingAgainstBaseURL: false)?
                .queryItems?.first { $0.name == "since" }?.value ?? ""
            log.add("\(host) \(request.value(forHTTPHeaderField: "Authorization") ?? "") \(since)")
            let isOld = host == "old.tokenvane.local"
            if isOld { _ = gate.wait(timeout: .now() + 5) }
            let next = isOld ? 1_000_001 : 51
            let body = #"{"ok":true,"server_seq_ms":\#(next - 1),"next_since_ms":\#(next),"has_more":false,"items":[]}"#
            return (HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!, Data(body.utf8))
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }
        let coordinator = SyncCoordinator(core: core, secrets: secrets, session: makeMockSession(id: mockId))

        async let late = coordinator.pullIncremental()
        for _ in 0..<200 where log.all.isEmpty {
            try await Task.sleep(for: .milliseconds(10))
        }
        try await connect("https://new.tokenvane.local", "new-tok")
        async let joined = coordinator.pullIncremental()
        try await Task.sleep(for: .milliseconds(40))
        gate.signal()
        let results = await (late, joined)
        XCTAssertTrue(results.0)
        XCTAssertTrue(results.1)
        XCTAssertEqual(log.all, ["old.tokenvane.local Bearer old-tok 0", "new.tokenvane.local Bearer new-tok 0"])
        let state = try await core.getBootstrap()
        XCTAssertEqual(state.syncConfig.lastPullWatermarkMs, 51)

        // A blank token means "unchanged" for the same Worker only.
        try await connect("https://new.tokenvane.local/", "")
        XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "new-tok")
        try await connect("https://third.tokenvane.local", "")
        XCTAssertNil(try secrets.loadSecret(account: .syncBearerToken))

        // So does a blank passphrase: one kept from another Worker would encrypt for the wrong devices.
        func connectEncrypted(_ url: String, _ token: String, _ passphrase: String) async throws {
            try await core.saveSyncConnection(
                enabled: true, workerURL: url, bearerToken: token, e2eeEnabled: true, passphrase: passphrase, secrets: secrets
            )
        }
        try await connectEncrypted("https://third.tokenvane.local", "third-tok", "third-pass")
        try await connectEncrypted("https://third.tokenvane.local/", "", "")
        XCTAssertEqual(try secrets.loadSecret(account: .e2eePassphrase), "third-pass")
        XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "third-tok")
        try await connectEncrypted("https://fourth.tokenvane.local", "fourth-tok", "")
        XCTAssertNil(try secrets.loadSecret(account: .e2eePassphrase))
        XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "fourth-tok")
        try await connectEncrypted("https://fourth.tokenvane.local", "", "fourth-pass")
        try await connectEncrypted("https://fifth.tokenvane.local", "fifth-tok", "fifth-pass")
        XCTAssertEqual(try secrets.loadSecret(account: .e2eePassphrase), "fifth-pass")

        // With encryption off the hidden passphrase field is ignored and the stored one removed.
        try await core.saveSyncConnection(
            enabled: true, workerURL: "https://sixth.tokenvane.local", bearerToken: "sixth-tok",
            e2eeEnabled: false, passphrase: "fifth-pass", secrets: secrets
        )
        XCTAssertNil(try secrets.loadSecret(account: .e2eePassphrase))
        try await connectEncrypted("https://sixth.tokenvane.local", "", "")
        XCTAssertNil(try secrets.loadSecret(account: .e2eePassphrase))
        XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "sixth-tok")
    }

    func testFailedSecretRemovalKeepsWorkingConnection() async throws {
        final class FailingRemovalStore: SecretStoring, @unchecked Sendable {
            let inner = InMemorySecretStore()
            var failingAccount: KeychainSecretAccount?
            func saveSecret(_ value: String, account: KeychainSecretAccount) throws {
                try inner.saveSecret(value, account: account)
            }
            func loadSecret(account: KeychainSecretAccount) throws -> String? {
                try inner.loadSecret(account: account)
            }
            func deleteSecret(account: KeychainSecretAccount) throws {
                if account == failingAccount { throw URLError(.cannotRemoveFile) }
                try inner.deleteSecret(account: account)
            }
        }
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let core = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("removal.sqlite").path,
            localDeviceName: "iPhone-Removal",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = FailingRemovalStore()
        try await core.saveSyncConnection(
            enabled: true, workerURL: "https://a.tokenvane.local", bearerToken: "a-tok",
            e2eeEnabled: true, passphrase: "a-pass", secrets: secrets
        )
        secrets.failingAccount = .e2eePassphrase
        do {
            try await core.saveSyncConnection(
                enabled: true, workerURL: "https://b.tokenvane.local", bearerToken: "b-tok",
                e2eeEnabled: true, passphrase: "", secrets: secrets
            )
            XCTFail("removing the old passphrase failed")
        } catch {}
        let state = try await core.getBootstrap()
        XCTAssertEqual(state.syncConfig.workerUrl, "https://a.tokenvane.local")
        XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "a-tok")
        XCTAssertEqual(try secrets.loadSecret(account: .e2eePassphrase), "a-pass")
    }

    @MainActor
    func testStalePairingTokenKeepsWorkingConnection() async throws {
        final class RequestLog: @unchecked Sendable {
            private let lock = NSLock()
            private var entries: [String] = []
            var all: [String] { lock.withLock { entries } }
            func add(_ entry: String) { lock.withLock { entries.append(entry) } }
        }
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let suiteName = "tokenvane.test.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let core = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("probe.sqlite").path,
            localDeviceName: "iPhone-Probe",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = InMemorySecretStore()
        try await core.saveSyncConnection(
            enabled: true, workerURL: "https://live.tokenvane.local", bearerToken: "live-tok",
            e2eeEnabled: true, passphrase: "live-pass", secrets: secrets
        )

        let mockId = "probe-\(UUID().uuidString)"
        let log = RequestLog()
        let gate = DispatchSemaphore(value: 0)
        MockProtocolRegistry.shared.setHandler(id: mockId) { request in
            let auth = request.value(forHTTPHeaderField: "Authorization") ?? ""
            log.add("\(request.httpMethod ?? "") \(request.url?.absoluteString ?? "") \(auth)")
            if request.url?.host == "slow.tokenvane.local" { _ = gate.wait(timeout: .now() + 5) }
            let status: Int
            switch auth {
            case "Bearer dead-tok": status = 401
            case "Bearer gone-tok": status = 403
            case "Bearer err-tok": status = 500
            case "Bearer down-tok": throw URLError(.notConnectedToInternet)
            default: status = 200
            }
            let body = #"{"ok":true,"server_seq_ms":0,"next_since_ms":0,"has_more":false,"items":[]}"#
            return (HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: nil, headerFields: nil)!, Data(body.utf8))
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }
        let coordinator = SyncCoordinator(core: core, secrets: secrets, session: makeMockSession(id: mockId))

        // Only an explicit refusal counts; offline or a server error must not block connecting.
        let rejectsDead = await coordinator.workerRejectsToken(workerURL: " https://live.tokenvane.local/ ", bearerToken: "dead-tok")
        XCTAssertTrue(rejectsDead)
        XCTAssertEqual(log.all, ["GET https://live.tokenvane.local/v1/sync/pull?since=9007199254740991&limit=1 Bearer dead-tok"])
        let rejectsGone = await coordinator.workerRejectsToken(workerURL: "https://live.tokenvane.local", bearerToken: "gone-tok")
        XCTAssertTrue(rejectsGone)
        for token in ["ok-tok", "err-tok", "down-tok"] {
            let rejected = await coordinator.workerRejectsToken(workerURL: "https://live.tokenvane.local", bearerToken: token)
            XCTAssertFalse(rejected, token)
        }
        // The check reaches the same route as a real pull, even when the address carries a query or fragment.
        for address in ["https://live.tokenvane.local?source=link", "https://live.tokenvane.local/#fragment", "https://live.tokenvane.local///"] {
            let rejected = await coordinator.workerRejectsToken(workerURL: address, bearerToken: "dead-tok")
            XCTAssertTrue(rejected, address)
            XCTAssertTrue(
                log.all.last?.hasPrefix("GET https://live.tokenvane.local/v1/sync/pull?since=9007199254740991&limit=1") == true,
                log.all.last ?? address
            )
        }

        // A stale link leaves the working connection untouched.
        let notifier = QuotaResetNotifier(userDefaults: defaults, installCenterDelegate: false)
        let store = AppStore(
            core: core,
            secrets: secrets,
            syncCoordinator: coordinator,
            resetNotifier: notifier,
            userDefaults: defaults,
            demoMode: false,
            stageDemoPairing: false
        )
        let stale = try DesktopPairingPayload.parse(
            "tokenvane://pair?v=1&url=https%3A%2F%2Fother.tokenvane.local&token=dead-tok&e2ee=1&key=other-pass"
        )
        await store.confirmPairing(stale)
        XCTAssertEqual(
            store.pairingStatusMessage,
            L10n.tr("pairing.status.token_rejected", default: "配对链接中的访问令牌已失效，请在原设备重新复制")
        )
        XCTAssertNil(store.pendingPairing)
        var state = try await core.getBootstrap()
        XCTAssertEqual(state.syncConfig.workerUrl, "https://live.tokenvane.local")
        XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "live-tok")
        XCTAssertEqual(try secrets.loadSecret(account: .e2eePassphrase), "live-pass")

        // A pairing whose check answers late must not replace one confirmed after it.
        let slow = try DesktopPairingPayload.parse("tokenvane://pair?v=1&url=https%3A%2F%2Fslow.tokenvane.local&token=slow-tok&e2ee=0")
        let fresh = try DesktopPairingPayload.parse("tokenvane://pair?v=1&url=https%3A%2F%2Ffresh.tokenvane.local&token=fresh-tok&e2ee=0")
        let late = Task { await store.confirmPairing(slow) }
        for _ in 0..<300 where !log.all.contains(where: { $0.contains("slow.tokenvane.local") }) {
            try await Task.sleep(for: .milliseconds(10))
        }
        await store.confirmPairing(fresh)
        gate.signal()
        await late.value
        coordinator.stopForegroundPolling()
        state = try await core.getBootstrap()
        XCTAssertEqual(state.syncConfig.workerUrl, "https://fresh.tokenvane.local")
        XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "fresh-tok")
        XCTAssertEqual(store.pairingStatusMessage, L10n.tr("pairing.status.completed", default: "配对已完成"))
    }

    @MainActor
    func testSyncCoordinatorPullFailureSetsErrorAndRecoversOnRetry() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("sync-retry.sqlite").path,
            localDeviceName: "iPhone-Retry",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        _ = try await actor.updateSyncConfig(
            enabled: true,
            workerURL: "https://mock-retry.tokenvane.local",
            e2eeEnabled: false
        )
        let secrets = InMemorySecretStore(initial: [.syncBearerToken: "tok-retry"])
        let mockId = "retry-\(UUID().uuidString)"
        let counter = AtomicCounter()

        MockProtocolRegistry.shared.setHandler(id: mockId) { req in
            let attempt = counter.incrementAndGet()
            if attempt == 1 {
                let resp = HTTPURLResponse(url: req.url!, statusCode: 502, httpVersion: nil, headerFields: nil)!
                return (resp, Data("Bad Gateway".utf8))
            }
            let payload: [String: Any] = [
                "ok": true,
                "server_seq_ms": 900,
                "next_since_ms": 901,
                "has_more": false,
                "items": []
            ]
            let data = try JSONSerialization.data(withJSONObject: payload)
            let resp = HTTPURLResponse(url: req.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
            return (resp, data)
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }

        let coordinator = SyncCoordinator(core: actor, secrets: secrets, session: makeMockSession(id: mockId))
        var states: [SyncConnectionState] = []
        coordinator.onStateChanged = { state in
            states.append(state)
        }

        let firstOk = await coordinator.pullIncremental()
        XCTAssertFalse(firstOk)
        XCTAssertEqual(states.last, .error("Worker HTTP 502"))
        let bootAfterFail = try await actor.getBootstrap()
        XCTAssertEqual(bootAfterFail.syncConfig.lastPullWatermarkMs, 0)

        let secondOk = await coordinator.pullIncremental()
        XCTAssertTrue(secondOk)
        XCTAssertEqual(states.last, .offline)
        let bootAfterRetry = try await actor.getBootstrap()
        XCTAssertEqual(bootAfterRetry.syncConfig.lastPullWatermarkMs, 901)
    }

    @MainActor
    func testSyncCoordinatorResumedPaginatedPullPreservesHistorySinceBound() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("sync-history-bound.sqlite").path,
            localDeviceName: "iPhone-HistoryBound",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        _ = try await actor.updateSyncConfig(
            enabled: true,
            workerURL: "https://mock-history-bound.tokenvane.local",
            e2eeEnabled: false
        )
        let secrets = InMemorySecretStore(initial: [.syncBearerToken: "tok-bound"])
        let mockId = "history-bound-\(UUID().uuidString)"
        let counter = AtomicCounter()
        final class QueryRecorder: @unchecked Sendable {
            private let lock = NSLock()
            private var items: [String] = []
            func append(_ q: String) { lock.withLock { items.append(q) } }
            var values: [String] { lock.withLock { items } }
        }
        let recorder = QueryRecorder()

        MockProtocolRegistry.shared.setHandler(id: mockId) { req in
            let attempt = counter.incrementAndGet()
            recorder.append(req.url?.query ?? "")
            if attempt == 1 {
                // Page 1 of Run 1 succeeds with `has_more = true`, advancing cursor 0 -> 500.
                let payload: [String: Any] = [
                    "ok": true,
                    "server_seq_ms": 1_002,
                    "next_since_ms": 500,
                    "has_more": true,
                    "items": []
                ]
                let data = try JSONSerialization.data(withJSONObject: payload)
                let resp = HTTPURLResponse(url: req.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
                return (resp, data)
            }
            if attempt == 2 {
                // Page 2 of Run 1 fails mid-walk!
                let resp = HTTPURLResponse(url: req.url!, statusCode: 502, httpVersion: nil, headerFields: nil)!
                return (resp, Data("Bad Gateway".utf8))
            }
            // Attempt 3 (Page 1 of Run 2) MUST carry `since=500` AND `history_since=0`.
            let payload: [String: Any] = [
                "ok": true,
                "server_seq_ms": 1_002,
                "next_since_ms": 1_002,
                "has_more": false,
                "items": []
            ]
            let data = try JSONSerialization.data(withJSONObject: payload)
            let resp = HTTPURLResponse(url: req.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
            return (resp, data)
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }

        let coordinator = SyncCoordinator(core: actor, secrets: secrets, session: makeMockSession(id: mockId))

        let run1Ok = await coordinator.pullIncremental()
        XCTAssertFalse(run1Ok)
        let bootMidWalk = try await actor.getBootstrap()
        XCTAssertEqual(bootMidWalk.syncConfig.lastPullWatermarkMs, 500)
        XCTAssertEqual(bootMidWalk.syncConfig.pullHistorySinceMs, 0)

        let run2Ok = await coordinator.pullIncremental()
        XCTAssertTrue(run2Ok)
        let bootDone = try await actor.getBootstrap()
        XCTAssertEqual(bootDone.syncConfig.lastPullWatermarkMs, 1_002)
        XCTAssertNil(bootDone.syncConfig.pullHistorySinceMs)
        let recordedQueries = recorder.values
        XCTAssertEqual(recordedQueries.count, 3)
        XCTAssertTrue(recordedQueries[2].contains("since=500"))
        XCTAssertTrue(recordedQueries[2].contains("history_since=0"))
    }

    func testWidgetSnapshotMidnightRolloverAndExpiredQuotaWindow() throws {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = TimeZone(secondsFromGMT: 8 * 3600)!

        let beforeMidnight = cal.date(from: DateComponents(year: 2026, month: 11, day: 18, hour: 23, minute: 50))!
        let sameDayLater = cal.date(from: DateComponents(year: 2026, month: 11, day: 18, hour: 23, minute: 52))!
        let nextDay = cal.date(from: DateComponents(year: 2026, month: 11, day: 19, hour: 0, minute: 5))!
        let nextMonth = cal.date(from: DateComponents(year: 2026, month: 12, day: 1, hour: 0, minute: 5))!

        let quotaResetBeforeNextDay = cal.date(from: DateComponents(year: 2026, month: 11, day: 18, hour: 23, minute: 55))!
        let quotaResetFuture = cal.date(from: DateComponents(year: 2026, month: 11, day: 19, hour: 4, minute: 0))!

        let snapshot = WidgetDashboardSnapshot(
            generatedAtMs: Int64(beforeMidnight.timeIntervalSince1970 * 1000),
            dayKey: "2026-11-18",
            currency: "USD",
            usdToCnyRate: "7.25",
            todayTokens: 50_000,
            todayCostMicroUsd: 1_200_000,
            todayRequests: 12,
            monthTokens: 500_000,
            monthCostMicroUsd: 12_000_000,
            activeDeviceCount: 1,
            latestOutputTps: 72.0,
            lastSyncAtMs: Int64(beforeMidnight.timeIntervalSince1970 * 1000),
            topProviders: [
                WidgetProviderShare(
                    providerId: "claude_code",
                    displayName: "Claude Code",
                    tokens: 50_000,
                    costMicroUsd: 1_200_000,
                    sharePercent: 100.0
                )
            ],
            primaryQuotas: [
                WidgetQuotaWindowItem(
                    deviceId: "ws",
                    deviceDisplayName: "WS",
                    planId: "claude_max",
                    providerId: "claude_code",
                    planName: "Claude Max",
                    windowId: "5h",
                    windowLabel: "5h",
                    usedPercent: 82.0,
                    resetsAtMs: Int64(quotaResetBeforeNextDay.timeIntervalSince1970 * 1000),
                    updatedAtMs: Int64(beforeMidnight.timeIntervalSince1970 * 1000)
                ),
                WidgetQuotaWindowItem(
                    deviceId: "ws",
                    deviceDisplayName: "WS",
                    planId: "codex_pro",
                    providerId: "codex",
                    planName: "ChatGPT Pro",
                    windowId: "7d",
                    windowLabel: "7d",
                    usedPercent: 40.0,
                    resetsAtMs: Int64(quotaResetFuture.timeIntervalSince1970 * 1000),
                    updatedAtMs: Int64(beforeMidnight.timeIntervalSince1970 * 1000)
                )
            ]
        )

        let sameDayDisplay = snapshot.effectiveForDisplay(at: sameDayLater, calendar: cal)
        XCTAssertEqual(sameDayDisplay.todayTokens, 50_000)
        XCTAssertEqual(sameDayDisplay.todayCostMicroUsd, 1_200_000)
        XCTAssertEqual(sameDayDisplay.topProviders.count, 1)
        XCTAssertEqual(sameDayDisplay.primaryQuotas[0].usedPercent, 82.0)

        let nextDayDisplay = snapshot.effectiveForDisplay(at: nextDay, calendar: cal)
        XCTAssertEqual(nextDayDisplay.todayTokens, 0)
        XCTAssertEqual(nextDayDisplay.todayCostMicroUsd, 0)
        XCTAssertEqual(nextDayDisplay.todayRequests, 0)
        XCTAssertTrue(nextDayDisplay.topProviders.isEmpty)
        XCTAssertEqual(nextDayDisplay.monthTokens, 500_000)
        XCTAssertEqual(nextDayDisplay.monthCostMicroUsd, 12_000_000)
        XCTAssertEqual(nextDayDisplay.primaryQuotas[0].usedPercent, 0.0)
        XCTAssertNil(nextDayDisplay.primaryQuotas[0].resetsAtMs)
        XCTAssertEqual(nextDayDisplay.primaryQuotas[1].usedPercent, 40.0)

        let nextMonthDisplay = snapshot.effectiveForDisplay(at: nextMonth, calendar: cal)
        XCTAssertEqual(nextMonthDisplay.todayTokens, 0)
        XCTAssertEqual(nextMonthDisplay.monthTokens, 0)
        XCTAssertEqual(nextMonthDisplay.monthCostMicroUsd, 0)
    }

    func testQuotaResetDetectorScheduledAndBonusResetsWithoutFalsePositives() {
        func makeSub(used: Double, resetsAt: Int64?, updatedAt: Int64) -> RemoteSubscriptionSnapshotDTO {
            RemoteSubscriptionSnapshotDTO(
                deviceId: "dev-1",
                deviceDisplayName: "Workstation",
                planId: "claude_max",
                windowId: "5h",
                providerId: "claude_code",
                planName: "Claude Max",
                windowLabel: "5h",
                usedPercent: used,
                resetsAtMs: resetsAt,
                source: "official_header",
                updatedAtMs: updatedAt
            )
        }

        // Real-world spacing: the steps are hours apart, well outside the tolerance around a reset time.
        let t0: Int64 = 1_800_000_000_000
        let hour: Int64 = 3_600_000
        func at(_ hours: Double) -> Int64 { t0 + Int64(hours * Double(hour)) }

        // Cold start establishes baseline only
        let r1 = QuotaResetDetector.detectResets(
            previous: [:],
            current: [makeSub(used: 78.0, resetsAt: at(5), updatedAt: at(0))],
            nowMs: at(0)
        )
        XCTAssertTrue(r1.events.isEmpty)

        // Normal jitter / climb should not alert
        let r2 = QuotaResetDetector.detectResets(
            previous: r1.baselines,
            current: [makeSub(used: 76.0, resetsAt: at(5), updatedAt: at(0.5))],
            nowMs: at(0.5)
        )
        XCTAssertTrue(r2.events.isEmpty)

        let r3 = QuotaResetDetector.detectResets(
            previous: r2.baselines,
            current: [makeSub(used: 84.0, resetsAt: at(5), updatedAt: at(1))],
            nowMs: at(1)
        )
        XCTAssertTrue(r3.events.isEmpty)

        // Bonus grant well before the reset: 84% -> 35%
        let r4 = QuotaResetDetector.detectResets(
            previous: r3.baselines,
            current: [makeSub(used: 35.0, resetsAt: at(5), updatedAt: at(2))],
            nowMs: at(2)
        )
        XCTAssertEqual(r4.events.count, 1)
        XCTAssertEqual(r4.events.first?.previousPercent, 84.0)
        XCTAssertEqual(r4.events.first?.currentPercent, 35.0)
        XCTAssertEqual(r4.events.first?.kind, .early)
        XCTAssertEqual(r4.events.first?.expectedResetsAtMs, at(5))

        // Re-evaluating the same 35% snapshot does not duplicate
        let r5 = QuotaResetDetector.detectResets(
            previous: r4.baselines,
            current: [makeSub(used: 35.0, resetsAt: at(5), updatedAt: at(2.5))],
            nowMs: at(2.5)
        )
        XCTAssertTrue(r5.events.isEmpty)

        // Scheduled reset at the predicted time: 35% -> 0%
        let r6 = QuotaResetDetector.detectResets(
            previous: r5.baselines,
            current: [makeSub(used: 0.0, resetsAt: at(10), updatedAt: at(5))],
            nowMs: at(5)
        )
        XCTAssertEqual(r6.events.count, 1)
        XCTAssertEqual(r6.events.first?.previousPercent, 35.0)
        XCTAssertEqual(r6.events.first?.currentPercent, 0.0)
        XCTAssertEqual(r6.events.first?.kind, .scheduled)

        // Repeated 0% is ignored
        let r7 = QuotaResetDetector.detectResets(
            previous: r6.baselines,
            current: [makeSub(used: 0.0, resetsAt: at(10), updatedAt: at(5.5))],
            nowMs: at(5.5)
        )
        XCTAssertTrue(r7.events.isEmpty)

        // Small usage (8%) followed by full zeroing also triggers
        let r8 = QuotaResetDetector.detectResets(
            previous: r7.baselines,
            current: [makeSub(used: 8.0, resetsAt: at(10), updatedAt: at(6))],
            nowMs: at(6)
        )
        XCTAssertTrue(r8.events.isEmpty)

        let r9 = QuotaResetDetector.detectResets(
            previous: r8.baselines,
            current: [makeSub(used: 0.0, resetsAt: at(15), updatedAt: at(10))],
            nowMs: at(10)
        )
        XCTAssertEqual(r9.events.count, 1)
        XCTAssertEqual(r9.events.first?.kind, .scheduled)
    }

    @MainActor
    func testCurrencyThousandsGroupingRateValidationAndExchangeRateThrottle() async throws {
        XCTAssertEqual(
            TokenVaneFormatters.formatCurrency(1_234_500_000, currency: "USD", rateString: "7.25"),
            "$1,234.5"
        )
        XCTAssertEqual(
            TokenVaneFormatters.formatCurrency(-1_234_500_000, currency: "USD", rateString: "7.25"),
            "-$1,234.5"
        )
        XCTAssertEqual(
            TokenVaneFormatters.formatCurrency(1_234_500_000, currency: "CNY", rateString: "7.25"),
            "¥8,950.1"
        )

        XCTAssertEqual(TokenVaneFormatters.validateExchangeRate("7.25"), 7.25)
        XCTAssertNil(TokenVaneFormatters.validateExchangeRate("0.05"))
        XCTAssertNil(TokenVaneFormatters.validateExchangeRate("150"))
        XCTAssertNil(TokenVaneFormatters.validateExchangeRate("abc"))

        var utcCal = Calendar(identifier: .gregorian)
        utcCal.timeZone = TimeZone(secondsFromGMT: 0)!
        let sampleDate = utcCal.date(from: DateComponents(year: 2026, month: 11, day: 18, hour: 8, minute: 30, second: 5))!
        let sampleMs = Int64(sampleDate.timeIntervalSince1970 * 1000)
        XCTAssertEqual(
            TokenVaneFormatters.formatWatermarkTimestamp(sampleMs, timeZone: utcCal.timeZone),
            "2026-11-18 08:30:05"
        )
        XCTAssertEqual(
            TokenVaneFormatters.formatWatermarkTimestamp(nil),
            L10n.tr("sync.status.offline", default: "待同步")
        )

        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("fx-throttle.sqlite").path,
            localDeviceName: "iPhone-FX",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let mockId = "fx-\(UUID().uuidString)"
        let counter = AtomicCounter()
        MockProtocolRegistry.shared.setHandler(id: mockId) { req in
            _ = counter.incrementAndGet()
            let json = Data(#"{"amount":1.0,"base":"USD","rates":{"CNY":7.2888}}"#.utf8)
            let resp = HTTPURLResponse(url: req.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
            return (resp, json)
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }

        let coordinator = SyncCoordinator(
            core: actor,
            secrets: InMemorySecretStore(),
            session: makeMockSession(id: mockId)
        )

        let baseNowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let didFetch1 = await coordinator.syncExchangeRateIfAuto(nowMs: baseNowMs)
        XCTAssertTrue(didFetch1)
        XCTAssertEqual(counter.get(), 1)

        // Within 12h window -> throttled
        let didFetch2 = await coordinator.syncExchangeRateIfAuto(nowMs: baseNowMs + 3_600_000)
        XCTAssertFalse(didFetch2)
        XCTAssertEqual(counter.get(), 1)

        // After 12h -> fetches again
        let didFetch3 = await coordinator.syncExchangeRateIfAuto(nowMs: baseNowMs + SyncCoordinator.exchangeRateThrottleMs + 60_000)
        XCTAssertTrue(didFetch3)
        XCTAssertEqual(counter.get(), 2)
    }

    @MainActor
    func testAppStoreTargetedTrendsReloadAndPairingConfirmation() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let suiteName = "tokenvane.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("store.sqlite").path,
            localDeviceName: "iPhone-Store",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = InMemorySecretStore()
        let coordinator = SyncCoordinator(core: actor, secrets: secrets, session: makeMockSession(id: "unused"))
        let notifier = QuotaResetNotifier(userDefaults: defaults, installCenterDelegate: false)
        let store = AppStore(
            core: actor,
            secrets: secrets,
            syncCoordinator: coordinator,
            resetNotifier: notifier,
            userDefaults: defaults,
            demoMode: true,
            stageDemoPairing: false
        )

        await store.bootstrapAndSeedIfNeeded()

        // Pairing confirmation flow: cancel keeps prior state; confirm writes config & token.
        XCTAssertTrue(store.stagePairing(raw: "tokenvane://pair?v=1&url=https%3A%2F%2Fnew-worker.tokenvane.local&token=pair-tok&e2ee=0"))
        XCTAssertEqual(store.pendingPairing?.url, "https://new-worker.tokenvane.local")
        store.cancelPendingPairing()
        XCTAssertNil(store.pendingPairing)
        XCTAssertEqual(store.bootstrap?.syncConfig.workerUrl, "https://sync-demo.tokenvane.local")

        XCTAssertTrue(store.stagePairing(raw: "tokenvane://pair?v=1&url=https%3A%2F%2Fnew-worker.tokenvane.local&token=pair-tok&e2ee=0"))
        if let pending = store.pendingPairing {
            await store.confirmPairing(pending)
        }
        XCTAssertNil(store.pendingPairing)
        XCTAssertEqual(store.bootstrap?.syncConfig.workerUrl, "https://new-worker.tokenvane.local")
        XCTAssertEqual(store.loadSecretMasked(account: .syncBearerToken), "pair-tok")
        XCTAssertGreaterThan(store.syncConfigRevision, 0)

        // A link scanned or pasted in the app connects at once unless it replaces another Worker.
        await store.importPairing(raw: "tokenvane://pair?v=1&url=https%3A%2F%2Fnew-worker.tokenvane.local&token=rotated-tok&e2ee=0")
        XCTAssertNil(store.pendingPairing)
        XCTAssertEqual(store.loadSecretMasked(account: .syncBearerToken), "rotated-tok")
        await store.importPairing(raw: "tokenvane://pair?v=1&url=https%3A%2F%2Fother-worker.tokenvane.local&token=other-tok&e2ee=0")
        let replacing = try XCTUnwrap(store.pendingPairing)
        XCTAssertEqual(store.replacedWorkerHost(for: replacing), "new-worker.tokenvane.local")
        XCTAssertEqual(store.loadSecretMasked(account: .syncBearerToken), "rotated-tok")
        store.cancelPendingPairing()
        await store.importPairing(raw: "tokenvane://pair?v=1&url=https%3A%2F%2Fnew-worker.tokenvane.local&token=rotated-tok&e2ee=1&key=pass")
        XCTAssertNil(store.pendingPairing)
        XCTAssertEqual(store.bootstrap?.syncConfig.e2eeEnabled, true)
        await store.importPairing(raw: "tokenvane://pair?v=1&url=https%3A%2F%2Fnew-worker.tokenvane.local&token=rotated-tok&e2ee=0")
        XCTAssertNotNil(store.pendingPairing)
        XCTAssertEqual(store.bootstrap?.syncConfig.e2eeEnabled, true)
        store.cancelPendingPairing()

        // Targeted trends reload updates trends without invalidating overview
        let beforeOverview = store.overview
        await store.selectTrendDimension(.model)
        await store.selectTrendGranularity(.daily)
        XCTAssertEqual(store.overview, beforeOverview)
        XCTAssertNotNil(store.trends)
        XCTAssertEqual(store.trends?.effectiveGranularity, .daily)

        // Manual rate preservation across auto FX toggle
        let invalidApplied = await store.applyManualExchangeRate("bad")
        XCTAssertFalse(invalidApplied)
        let validApplied = await store.applyManualExchangeRate("7.35")
        XCTAssertTrue(validApplied)
        XCTAssertEqual(store.manualRateDraft, "7.35")

        await store.setAutoExchangeRate(true)
        XCTAssertEqual(store.manualRateDraft, "7.35")
        await store.setAutoExchangeRate(false)
        XCTAssertEqual(store.usdToCnyRate, "7.35")
    }

    /// An activity started before an update keeps decoding, and shows the cost until its first refresh.
    func testLiveActivityStateLeadsWithTokensAndReadsOlderStates() throws {
        let old = #"{"usedPercent":40,"todayCostFormatted":"$9.60","updatedAtEpochSeconds":0}"#
        var state = try JSONDecoder().decode(CodingSessionAttributes.ContentState.self, from: Data(old.utf8))
        XCTAssertNil(state.todayTokens)
        XCTAssertEqual(state.todayUsageFormatted, "$9.60")

        state.todayTokens = 3_420_000
        XCTAssertEqual(state.todayUsageFormatted, "3.42M tok · $9.60")
    }

    /// A failed snapshot keeps today's usage, never turns it into a zero, and never carries it past midnight.
    @MainActor
    func testLiveActivityKeepsTodaysUsageWhenTheSnapshotFails() {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "Asia/Shanghai")!
        let evening = calendar.date(from: DateComponents(year: 2026, month: 12, day: 21, hour: 23))!
        func state(
            used: Double,
            snapshot: WidgetDashboardSnapshot?,
            previous: CodingSessionAttributes.ContentState?,
            at date: Date
        ) -> CodingSessionAttributes.ContentState {
            LiveActivityManager.makeState(
                for: makeResetSub(used: used, resetsAt: nil, updatedAt: 0),
                snapshot: snapshot, previous: previous, now: date, calendar: calendar
            )
        }

        let snapshot = WidgetDashboardSnapshot(
            generatedAtMs: Int64(evening.timeIntervalSince1970 * 1000), dayKey: "2026-12-21",
            currency: "CNY", usdToCnyRate: "7.25",
            todayTokens: 3_420_000, todayCostMicroUsd: 2_000_000, todayRequests: 1,
            monthTokens: 3_420_000, monthCostMicroUsd: 2_000_000, activeDeviceCount: 1,
            latestOutputTps: 80, lastSyncAtMs: nil, topProviders: [], primaryQuotas: []
        )
        let first = state(used: 40, snapshot: snapshot, previous: nil, at: evening)
        XCTAssertEqual(first.todayUsageFormatted, "3.42M tok · ¥14.50")

        let sameDay = state(used: 55, snapshot: nil, previous: first, at: evening.addingTimeInterval(1800))
        XCTAssertEqual(sameDay.usedPercent, 55)
        XCTAssertEqual(sameDay.todayUsageFormatted, "3.42M tok · ¥14.50")

        let nextDay = state(used: 55, snapshot: nil, previous: sameDay, at: evening.addingTimeInterval(7200))
        XCTAssertEqual(nextDay.todayUsageFormatted, "—")
        let late = state(used: 60, snapshot: snapshot, previous: first, at: evening.addingTimeInterval(7200))
        XCTAssertEqual(late.todayUsageFormatted, "—")
        XCTAssertNil(late.latestTps)
        XCTAssertEqual(state(used: 55, snapshot: nil, previous: nil, at: evening).todayUsageFormatted, "—")
    }

    /// Usage leads: a cheap model that did most of the work ranks above an expensive one.
    func testModelComparisonRanksAndSharesByTokens() {
        func model(_ provider: String, tokens: Int64, cost: Int64) -> ModelStatRowDTO {
            ModelStatRowDTO(
                modelId: "\(provider)-model",
                providerId: provider,
                requests: 1,
                observableSteps: 1,
                inputTokens: tokens,
                outputTokens: 0,
                cacheReadTokens: 0,
                cacheWriteTokens: 0,
                reasoningTokens: 0,
                totalTokens: tokens,
                cacheSavedMicroUsd: 0,
                estimatedCostMicroUsd: cost,
                costShareRatio: 0,
                avgOutputTps: 0,
                effectivePricing: nil
            )
        }
        let report = ModelStatsReportDTO(
            rows: [
                model("claude_code", tokens: 250_000, cost: 9_000_000),
                model("kimi_code", tokens: 750_000, cost: 1_000_000)
            ],
            totalCostMicroUsd: 10_000_000,
            totalCacheSavedMicroUsd: 0,
            catalog: []
        )
        let models = ModelComparisonBuilder.buildModelComparison(models: report, speed: nil)
        XCTAssertEqual(models.map(\.providerId), ["kimi_code", "claude_code"])

        let providers = ModelComparisonBuilder.buildProviderComparison(rows: models, speed: nil, models: report)
        XCTAssertEqual(providers.map(\.providerId), ["kimi_code", "claude_code"])
        XCTAssertEqual(providers.map(\.tokenShare), [0.75, 0.25])
    }

    func testModelComparisonBuilderAndReceiptModelBuilderAndHeatmap() {
        let pricing = ModelPricingEntryDTO(
            modelPattern: "claude-sonnet-4-5",
            providerId: "claude_code",
            inputPerMMicroUsd: 3_000_000,
            outputPerMMicroUsd: 15_000_000,
            cacheReadPerMMicroUsd: 300_000,
            cacheWritePerMMicroUsd: 3_750_000,
            reasoningPerMMicroUsd: 15_000_000,
            isUserOverride: false,
            effectiveFrom: "2026-11-18"
        )
        let modelStats = ModelStatsReportDTO(
            rows: [
                ModelStatRowDTO(
                    modelId: "claude-sonnet-4-5",
                    providerId: "claude_code",
                    requests: 10,
                    observableSteps: 10,
                    inputTokens: 100_000,
                    outputTokens: 50_000,
                    cacheReadTokens: 300_000,
                    cacheWriteTokens: 0,
                    reasoningTokens: 0,
                    totalTokens: 450_000,
                    cacheSavedMicroUsd: 500_000,
                    estimatedCostMicroUsd: 1_140_000,
                    costShareRatio: 1.0,
                    avgOutputTps: 60.0,
                    effectivePricing: pricing
                )
            ],
            totalCostMicroUsd: 1_140_000,
            totalCacheSavedMicroUsd: 500_000,
            catalog: [pricing]
        )
        let speedReport = SpeedLatencyReportDTO(
            providers: [
                ProviderSpeedStatsDTO(
                    providerId: "claude_code",
                    sampleCount: 10,
                    meanTps: 62.5,
                    p50Tps: 61.0,
                    p95Tps: 78.0,
                    maxTps: 84.0,
                    minTps: 42.0,
                    avgDurationMs: 2_100.0,
                    avgTtftMs: 410.0
                )
            ],
            models: [
                ModelSpeedStatsDTO(
                    modelId: "claude-sonnet-4-5",
                    providerId: "claude_code",
                    sampleCount: 10,
                    meanTps: 62.5,
                    p50Tps: 61.0,
                    p95Tps: 78.0,
                    maxTps: 84.0,
                    minTps: 42.0,
                    latestTps: 64.0,
                    avgDurationMs: 2_100.0,
                    avgTtftMs: 410.0
                ),
                ModelSpeedStatsDTO(
                    modelId: "gpt-5.3-codex",
                    providerId: "codex",
                    sampleCount: 3,
                    meanTps: 80.0,
                    p50Tps: 80.0,
                    p95Tps: 85.0,
                    maxTps: 88.0,
                    minTps: 70.0,
                    latestTps: 81.0,
                    avgDurationMs: 1_500.0,
                    avgTtftMs: nil
                )
            ],
            fromHourlyRollups: false
        )

        let builtModels = ModelComparisonBuilder.buildModelComparison(models: modelStats, speed: speedReport)
        XCTAssertEqual(builtModels.count, 2)
        XCTAssertEqual(builtModels[0].modelId, "claude-sonnet-4-5")
        XCTAssertEqual(builtModels[0].outputPricePerMMicroUsd, 15_000_000)
        XCTAssertEqual(builtModels[0].cacheHitRatio ?? 0, 0.75, accuracy: 0.001)
        XCTAssertEqual(builtModels[1].modelId, "gpt-5.3-codex")
        XCTAssertNil(builtModels[1].costPerMMicroUsd)

        let sortedAsc = ModelComparisonBuilder.sortComparisonRows(builtModels, key: .costPerMMicroUsd, descending: false)
        XCTAssertEqual(sortedAsc.last?.modelId, "gpt-5.3-codex")
        let sortedDesc = ModelComparisonBuilder.sortComparisonRows(builtModels, key: .costPerMMicroUsd, descending: true)
        XCTAssertEqual(sortedDesc.last?.modelId, "gpt-5.3-codex")

        let providers = ModelComparisonBuilder.buildProviderComparison(rows: builtModels, speed: speedReport, models: modelStats)
        XCTAssertEqual(providers.count, 2)
        XCTAssertEqual(providers.first?.providerId, "claude_code")
        XCTAssertEqual(providers.first?.tokenShare ?? 0, 1.0, accuracy: 0.001)

        let shares: [UsageShareItemDTO] = (1...10).map { idx in
            UsageShareItemDTO(
                key: "model-\(idx)",
                label: "Model \(idx)",
                tokens: Int64(idx * 10_000),
                tokenSharePercent: 10.0,
                costMicroUsd: Int64(idx * 1_000_000),
                costSharePercent: 10.0
            )
        }
        let report = MonthlyReportDTO(
            year: 2026,
            month: 11,
            apiEquivalentCostMicroUsd: 55_000_000,
            subscriptionMonthlyFeeMicroUsd: 20_000_000,
            roiMultiplier: 2.75,
            monthTotalTokens: 550_000,
            monthTotalRequests: 42,
            monthCacheSavedMicroUsd: 3_000_000,
            providerShares: [],
            modelShares: shares,
            dailyLedger: [
                MonthlyDailyLedgerRowDTO(
                    date: "2026-11-17",
                    requests: 20,
                    observableSteps: 20,
                    inputTokens: 100_000,
                    outputTokens: 20_000,
                    cacheReadTokens: 80_000,
                    cacheWriteTokens: 0,
                    reasoningTokens: 0,
                    totalTokens: 200_000,
                    costMicroUsd: 20_000_000,
                    cacheSavedMicroUsd: 1_000_000,
                    topModel: "model-10"
                ),
                MonthlyDailyLedgerRowDTO(
                    date: "2026-11-18",
                    requests: 22,
                    observableSteps: 22,
                    inputTokens: 150_000,
                    outputTokens: 30_000,
                    cacheReadTokens: 170_000,
                    cacheWriteTokens: 0,
                    reasoningTokens: 0,
                    totalTokens: 350_000,
                    costMicroUsd: 35_000_000,
                    cacheSavedMicroUsd: 2_000_000,
                    topModel: "model-10"
                )
            ],
            heatmap365d: [
                HeatmapDayCellDTO(date: "2026-11-15", totalTokens: 0, costMicroUsd: 0, requests: 0, topModel: nil),
                HeatmapDayCellDTO(date: "2026-11-16", totalTokens: 1_000, costMicroUsd: 100, requests: 1, topModel: nil),
                HeatmapDayCellDTO(date: "2026-11-17", totalTokens: 200_000, costMicroUsd: 20_000_000, requests: 20, topModel: nil),
                HeatmapDayCellDTO(date: "2026-11-18", totalTokens: 350_000, costMicroUsd: 35_000_000, requests: 22, topModel: nil)
            ],
            rangeStartMs: nil,
            rangeEndMs: nil,
            subscriptionPeriodFeeMicroUsd: 20_000_000
        )

        let receipt = ReceiptModelBuilder.buildReceiptModel(
            report: report,
            currency: "USD",
            usdToCnyRate: "7.25",
            periodLabel: "2026-11"
        )
        XCTAssertEqual(receipt.fileName, "tokenvane-receipt-2026-11.png")
        XCTAssertTrue(receipt.lines.contains {
            if case .row(let left, let right, _) = $0 {
                return left == L10n.tr("receipt.order_no", default: "单号") && right.hasPrefix("TV202611-")
            }
            return false
        })
        XCTAssertTrue(receipt.lines.contains {
            if case .item(let left, _, _) = $0 {
                return left.contains("2")
            }
            return false
        })
        XCTAssertEqual(ReceiptModelBuilder.longestActiveStreak(report: report), 2)

        let levels = ReceiptModelBuilder.computeHeatmapIntensityLevels(report.heatmap365d)
        XCTAssertEqual(levels["2026-11-15"], 0)
        XCTAssertEqual(levels["2026-11-18"], 4)
    }

    func testProviderComparisonSortsByEveryMetricWithUnknownPricesLast() {
        func row(_ provider: String, tokens: Int64, cost: Int64) -> ModelComparisonRow {
            ModelComparisonRow(
                key: provider, modelId: provider, providerId: provider, requests: 1, totalTokens: tokens, outputTokens: 0,
                costMicroUsd: cost, cacheSavedMicroUsd: 0, costPerMMicroUsd: nil, outputPricePerMMicroUsd: nil,
                cacheHitRatio: nil, meanTps: nil, p95Tps: nil, avgTtftMs: nil, avgDurationMs: nil, speedSamples: 0
            )
        }
        let providers = ModelComparisonBuilder.buildProviderComparison(
            rows: [row("a", tokens: 3_000_000, cost: 0), row("b", tokens: 2_000_000, cost: 4_000_000), row("c", tokens: 1_000_000, cost: 1_000_000)],
            speed: nil,
            models: nil
        )
        func order(_ key: ComparisonSortKey, _ descending: Bool) -> [String] {
            ModelComparisonBuilder.sortComparisonRows(providers, key: key, descending: descending).map(\.providerId)
        }
        XCTAssertEqual(order(.totalTokens, true), ["a", "b", "c"])
        XCTAssertEqual(order(.costMicroUsd, true), ["b", "c", "a"])
        XCTAssertEqual(order(.costPerMMicroUsd, false), ["c", "b", "a"])
        XCTAssertEqual(order(.costPerMMicroUsd, true), ["b", "c", "a"])
    }

    func testProviderPriceLeavesOutModelsWithoutAPrice() throws {
        func stat(_ provider: String, _ model: String, tokens: Int, cost: Int) -> String {
            """
            {"model_id":"\(model)","provider_id":"\(provider)","requests":1,"observable_steps":0,"input_tokens":\(tokens),\
            "output_tokens":0,"cache_read_tokens":0,"cache_write_tokens":0,"reasoning_tokens":0,"total_tokens":\(tokens),\
            "cache_saved_micro_usd":0,"estimated_cost_micro_usd":\(cost),"cost_share_ratio":0,"avg_output_tps":0,\
            "effective_pricing":null,"list_cost_micro_usd":\(cost),"subscription_cost_micro_usd":null}
            """
        }
        let rows = [stat("a", "priced", tokens: 1_000_000, cost: 2_000_000), stat("a", "unknown", tokens: 9_000_000, cost: 0),
                    stat("b", "priced", tokens: 1_000_000, cost: 1_000_000)]
        let json = """
        {"rows":[\(rows.joined(separator: ","))],"total_cost_micro_usd":3000000,"total_cache_saved_micro_usd":0,\
        "catalog":[],"subscription_allocations":[]}
        """
        let models = try JSONDecoder().decode(ModelStatsReportDTO.self, from: Data(json.utf8))
        let providers = ModelComparisonBuilder.buildProviderComparison(
            rows: ModelComparisonBuilder.buildModelComparison(models: models, speed: nil), speed: nil, models: models
        )
        let sorted = ModelComparisonBuilder.sortComparisonRows(providers, key: .costPerMMicroUsd, descending: false)
        XCTAssertEqual(sorted.map(\.providerId), ["b", "a"])
        XCTAssertEqual(sorted.map(\.costPerMMicroUsd), [1_000_000, 2_000_000])
        XCTAssertEqual(sorted.map(\.pricePartial), [false, true])
        XCTAssertEqual(sorted.last?.totalTokens, 10_000_000)
    }

    func testHeatmapOutlineSplitsOnlyForWeeksWithoutACommonWeekday() {
        func share(_ span: HeatmapSpan) -> Double { HeatmapRangeOutline.splitShare(span.corners) }
        XCTAssertEqual(share(HeatmapSpan(startWeek: 1, startRow: 5, endWeek: 2, endRow: 1)), 1)
        XCTAssertEqual(share(HeatmapSpan(startWeek: 1, startRow: 5, endWeek: 3, endRow: 1)), 0)
        XCTAssertEqual(share(HeatmapSpan(startWeek: 1, startRow: 2, endWeek: 1, endRow: 2)), 0)
    }

    @MainActor
    func testCustomDateLabelShowsTheChosenDaysEvenInTheFuture() throws {
        let store = AppStore(demoMode: true)
        let cal = Calendar.current
        let today = cal.startOfDay(for: Date())
        func day(_ offset: Int) throws -> Date { try XCTUnwrap(cal.date(byAdding: .day, value: offset, to: today)) }
        store.customPrecise = false
        store.timeRange = .custom
        for (from, to) in [(2, 4), (-3, 3), (-9, -5)] {
            store.customStartDate = try day(from)
            store.customEndDate = try day(to)
            XCTAssertEqual(store.resolvedDateSpanLabel,
                           try "\(TokenVaneFormatters.formatDayKey(day(from))) ~ \(TokenVaneFormatters.formatDayKey(day(to)))")
        }
        store.timeRange = .today
        XCTAssertEqual(store.resolvedDateSpanLabel, TokenVaneFormatters.formatDayKey(today))
    }

    func testHeatmapSpanCoversTheSelectedDaysAndClipsToTheCalendar() throws {
        // 2026-08-14 is a Friday, so the last column holds Monday to Friday.
        let grid = HeatmapGridModel.build(cells: [], endDateKey: "2026-08-14")
        let last = grid.originWeek + HeatmapGridModel.cols - 1
        XCTAssertEqual(grid.span(from: "2026-08-08", to: "2026-08-14"),
                       HeatmapSpan(startWeek: last - 1, startRow: 5, endWeek: last, endRow: 4))
        XCTAssertEqual(grid.span(from: "2026-08-12", to: "2026-09-30"),
                       HeatmapSpan(startWeek: last, startRow: 2, endWeek: last, endRow: 4))
        XCTAssertEqual(grid.span(from: "", to: "2026-08-14")?.startWeek, grid.originWeek)
        XCTAssertNil(grid.span(from: "2026-08-15", to: "2026-08-20"))
        XCTAssertNil(grid.span(from: "2020-01-01", to: "2020-01-31"))

        for day in 10...16 {
            XCTAssertEqual(HeatmapGridModel.build(cells: [], endDateKey: "2026-08-\(day)").populatedKeys.count, 365)
        }

        // Moving the calendar must not move the days.
        let later = HeatmapGridModel.build(cells: [], endDateKey: "2026-11-20")
        XCTAssertEqual(later.span(from: "2026-08-08", to: "2026-08-14"), grid.span(from: "2026-08-08", to: "2026-08-14"))
    }

    func testPairingURIEscapesPlusForFormDecoders() throws {
        let uri = try XCTUnwrap(DesktopPairingPayload.makePairingURI(
            url: "https://hub.example.workers.dev",
            token: "a+b/c=",
            e2ee: true,
            key: "two words+"
        ))
        XCTAssertFalse(uri.contains("+"))
        let parsed = try DesktopPairingPayload.parse(uri)
        XCTAssertEqual(parsed.token, "a+b/c=")
        XCTAssertEqual(parsed.key, "two words+")
    }

    func testPairingURIGeneratorAndExtendedKeychainAccounts() throws {
        let uri = DesktopPairingPayload.makePairingURI(
            url: "https://sync.example.workers.dev/",
            token: "tok-abc",
            e2ee: true,
            key: "pass-xyz"
        )
        let uriString = try XCTUnwrap(uri)
        let reparsed = try DesktopPairingPayload.parse(uriString)
        XCTAssertEqual(reparsed.url, "https://sync.example.workers.dev")
        XCTAssertEqual(reparsed.token, "tok-abc")
        XCTAssertTrue(reparsed.e2ee)
        XCTAssertEqual(reparsed.key, "pass-xyz")

        let store = InMemorySecretStore()
        try store.saveSecret("cf-secret", account: .cloudflareApiToken)
        try store.saveSecret("ds-key", account: .providerApiKey("acct-1"))
        XCTAssertEqual(try store.loadSecret(account: .cloudflareApiToken), "cf-secret")
        XCTAssertEqual(try store.loadSecret(account: .providerApiKey("acct-1")), "ds-key")
    }

    func testCoreClientNewFFIMethodsRoundTrip() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("ffi-parity.sqlite").path,
            localDeviceName: "iPhone-FFI",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )

        let pricingEntry = ModelPricingEntryDTO(
            modelPattern: "custom-fast-model",
            providerId: "deepseek_harness",
            inputPerMMicroUsd: 1_000_000,
            outputPerMMicroUsd: 2_000_000,
            cacheReadPerMMicroUsd: 100_000,
            cacheWritePerMMicroUsd: 0,
            reasoningPerMMicroUsd: 2_000_000,
            isUserOverride: true,
            effectiveFrom: "2026-11-18"
        )
        try await actor.upsertModelPricing(pricingEntry)
        let afterUpsert = try await actor.queryModelsPricing(filter: AnalyticsFilterDTO(startMs: 0, endMs: 9_999_999_999_999, allTime: true))
        XCTAssertTrue(afterUpsert.catalog.contains { $0.modelPattern == "custom-fast-model" && $0.isUserOverride })
        try await actor.deleteModelPricingOverride(modelPattern: "custom-fast-model")

        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let account = PaygAccountDTO(
            accountId: "payg-ds-1",
            providerId: "deepseek_harness",
            accountName: "DeepSeek Test",
            enabled: true,
            manualBalanceMicroUsd: 5_000_000,
            balanceAnchorMs: nowMs,
            monthlyBudgetMicroUsd: 20_000_000,
            isAuto: false,
            updatedAtMs: nowMs
        )
        try await actor.upsertPaygAccount(account)

        let dsBody = #"{"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"68.50","granted_balance":"10.00","topped_up_balance":"58.50"}]}"#
        let applied = try await actor.applyOfficialBalancePayload(
            providerId: "deepseek_harness",
            endpoint: "https://api.deepseek.com/user/balance",
            bodyJSON: dsBody,
            nowMs: nowMs
        )
        XCTAssertEqual(applied.balance.currency, "CNY")
        XCTAssertEqual(applied.balance.totalBalanceMicro, 68_500_000)

        let paygList = try await actor.queryPaygAccounts(nowMs: nowMs)
        XCTAssertEqual(paygList.count, 1)
        XCTAssertEqual(paygList.first?.officialBalance?.totalBalanceMicro, 68_500_000)
        try await actor.deletePaygAccount(accountId: "payg-ds-1")
        let afterDeleteManualPayg = try await actor.queryPaygAccounts(nowMs: nowMs)
        XCTAssertEqual(afterDeleteManualPayg.map(\.account.accountId), ["auto_deepseek_harness"])
        XCTAssertEqual(afterDeleteManualPayg.first?.account.isAuto, true)
        try await actor.deletePaygAccount(accountId: "auto_deepseek_harness")
        let afterDismissAutoPayg = try await actor.queryPaygAccounts(nowMs: nowMs)
        XCTAssertTrue(afterDismissAutoPayg.isEmpty)

        let templates = try await actor.listSubscriptionTemplates(nowMs: nowMs)
        XCTAssertFalse(templates.isEmpty)

        let plan = SubscriptionPlanDTO(
            planId: "plan-ios-test",
            providerId: "claude_code",
            planName: "Claude Pro Test",
            enabled: true,
            monthlyFeeMicroUsd: 20_000_000,
            windows: [
                SubscriptionWindowRuleDTO(
                    windowId: "5h",
                    label: "5h 滚动",
                    durationHours: 5,
                    rolling: true,
                    unit: "micro_usd",
                    limitValue: 5_000_000
                )
            ],
            isUserConfigured: true,
            autoSource: nil,
            updatedAtMs: nowMs
        )
        try await actor.upsertSubscriptionPlan(plan)
        let localSubs = try await actor.queryLocalSubscriptions(nowMs: nowMs)
        XCTAssertEqual(localSubs.count, 1)
        try await actor.setSubscriptionPlanEnabled(planId: "plan-ios-test", enabled: false)
        let pausedSubs = try await actor.queryLocalSubscriptions(nowMs: nowMs)
        XCTAssertEqual(pausedSubs.first?.plan.enabled, false)
        try await actor.setSubscriptionPlanEnabled(planId: "plan-ios-test", enabled: true)
        let resumedSubs = try await actor.queryLocalSubscriptions(nowMs: nowMs)
        XCTAssertEqual(resumedSubs.first?.plan.enabled, true)
        try await actor.deleteSubscriptionPlan(planId: "plan-ios-test")
        let afterDeleteSubs = try await actor.queryLocalSubscriptions(nowMs: nowMs)
        XCTAssertTrue(afterDeleteSubs.isEmpty)

        let bundle = try await actor.buildWorkerUploadBundle(
            workerName: "custom-mobile-worker",
            bearerToken: "tok-mobile-1234567890",
            e2eeEnabled: true,
            e2eePassphrase: "pass-mobile-1234",
            includeMigration: true
        )
        XCTAssertEqual(bundle.workerName, "custom-mobile-worker")
        XCTAssertTrue(bundle.contentType.hasPrefix("multipart/form-data; boundary="))
        XCTAssertNotNil(Data(base64Encoded: bundle.multipartBodyBase64))
    }

    @MainActor
    func testSyncCoordinatorCloudflareWorkerProvisioningWithMigrationRetry() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("provision.sqlite").path,
            localDeviceName: "iPhone-Provision",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = InMemorySecretStore()
        let mockId = "cf-\(UUID().uuidString)"
        let scriptPutAttempts = AtomicCounter()

        MockProtocolRegistry.shared.setHandler(id: mockId) { req in
            let url = req.url?.absoluteString ?? ""
            let method = req.httpMethod ?? "GET"
            let resp200 = { (obj: Any) -> (HTTPURLResponse, Data) in
                let data = try JSONSerialization.data(withJSONObject: obj)
                return (HTTPURLResponse(url: req.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!, data)
            }

            if url.contains("/client/v4/accounts?per_page=5") {
                return try resp200(["success": true, "result": [["id": "acc1234567890"]]])
            }
            if url.hasSuffix("/workers/subdomain") && method == "GET" {
                return try resp200(["success": true, "result": ["subdomain": "myteam"]])
            }
            if url.hasSuffix("/workers/scripts/tokenvane-sync-worker/settings") {
                return (HTTPURLResponse(url: req.url!, statusCode: 404, httpVersion: nil, headerFields: nil)!, Data())
            }
            if url.hasSuffix("/workers/scripts/tokenvane-sync-worker") && method == "PUT" {
                let attempt = scriptPutAttempts.incrementAndGet()
                if attempt == 1 {
                    let errData = Data(#"{"success":false,"errors":[{"code":10079,"message":"migration already applied"}]}"#.utf8)
                    return (HTTPURLResponse(url: req.url!, statusCode: 400, httpVersion: nil, headerFields: nil)!, errData)
                }
                return try resp200(["success": true, "result": ["id": "tokenvane-sync-worker"]])
            }
            if url.hasSuffix("/workers/scripts/tokenvane-sync-worker/subdomain") && method == "POST" {
                return try resp200(["success": true, "result": ["enabled": true]])
            }
            if url.contains("/v1/sync/pull") {
                return try resp200([
                    "ok": true,
                    "server_seq_ms": 10,
                    "next_since_ms": 11,
                    "has_more": false,
                    "items": []
                ])
            }
            return (HTTPURLResponse(url: req.url!, statusCode: 404, httpVersion: nil, headerFields: nil)!, Data())
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }

        @MainActor final class StepLog {
            var steps: [CloudSyncProvisionStep] = []
        }
        let stepLog = StepLog()
        let coordinator = SyncCoordinator(core: actor, secrets: secrets, session: makeMockSession(id: mockId))
        let outcome = try await coordinator.provisionCloudflareWorker(
            workerName: "tokenvane-sync-worker",
            cfApiToken: "cf-tok-secret",
            cfAccountId: nil,
            bearerToken: "bearer-custom-tok",
            e2eeEnabled: true,
            e2eePassphrase: "pass-custom-e2ee",
            onProgress: { step in
                stepLog.steps.append(step)
            }
        )

        XCTAssertEqual(scriptPutAttempts.get(), 2)
        XCTAssertEqual(outcome.workerURL, "https://tokenvane-sync-worker.myteam.workers.dev")
        XCTAssertTrue(outcome.initialSyncOK)
        XCTAssertEqual(stepLog.steps, CloudSyncProvisionStep.allCases)
        XCTAssertEqual(try secrets.loadSecret(account: .cloudflareApiToken), "cf-tok-secret")
        XCTAssertEqual(try secrets.loadSecret(account: .syncBearerToken), "bearer-custom-tok")
        XCTAssertEqual(try secrets.loadSecret(account: .e2eePassphrase), "pass-custom-e2ee")

        let reparsedPairing = try DesktopPairingPayload.parse(outcome.pairingURI)
        XCTAssertEqual(reparsedPairing.url, "https://tokenvane-sync-worker.myteam.workers.dev")
        XCTAssertEqual(reparsedPairing.token, "bearer-custom-tok")
        XCTAssertEqual(reparsedPairing.key, "pass-custom-e2ee")
    }

    func testParetoFrontierCacheWriteDenominatorAndSpeedBasis() throws {
        // 1. Counts cache writes as prompt tokens in both model & provider cache hit ratios.
        let cacheReport = ModelStatsReportDTO(
            rows: [
                ModelStatRowDTO(
                    modelId: "claude-opus-5-5",
                    providerId: "claude_code",
                    requests: 10,
                    observableSteps: 0,
                    inputTokens: 100,
                    outputTokens: 5_000,
                    cacheReadTokens: 980_000,
                    cacheWriteTokens: 19_900,
                    reasoningTokens: 0,
                    totalTokens: 1_005_000,
                    cacheSavedMicroUsd: 0,
                    estimatedCostMicroUsd: 1_000_000,
                    costShareRatio: 1.0,
                    avgOutputTps: 0
                )
            ],
            totalCostMicroUsd: 1_000_000,
            totalCacheSavedMicroUsd: 0
        )
        let cacheModels = ModelComparisonBuilder.buildModelComparison(models: cacheReport, speed: nil)
        XCTAssertEqual(cacheModels[0].cacheHitRatio ?? 0, 0.98, accuracy: 0.0001)
        let cacheProviders = ModelComparisonBuilder.buildProviderComparison(rows: cacheModels, speed: nil, models: cacheReport)
        XCTAssertEqual(cacheProviders[0].cacheHitRatio ?? 0, 0.98, accuracy: 0.0001)

        // 2. Prices rows across list/actual/subscription and falls back to actual without a paid plan.
        let pricingReport = ModelStatsReportDTO(
            rows: [
                ModelStatRowDTO(
                    modelId: "claude-opus-5-5",
                    providerId: "claude_code",
                    requests: 10,
                    observableSteps: 0,
                    inputTokens: 0,
                    outputTokens: 0,
                    cacheReadTokens: 0,
                    cacheWriteTokens: 0,
                    reasoningTokens: 0,
                    totalTokens: 2_000_000,
                    cacheSavedMicroUsd: 0,
                    estimatedCostMicroUsd: 4_000_000,
                    costShareRatio: 0.8,
                    avgOutputTps: 0,
                    listCostMicroUsd: 10_000_000,
                    subscriptionCostMicroUsd: 1_000_000
                ),
                ModelStatRowDTO(
                    modelId: "k3.1-pro",
                    providerId: "kimi_code",
                    requests: 5,
                    observableSteps: 0,
                    inputTokens: 0,
                    outputTokens: 0,
                    cacheReadTokens: 0,
                    cacheWriteTokens: 0,
                    reasoningTokens: 0,
                    totalTokens: 1_000_000,
                    cacheSavedMicroUsd: 0,
                    estimatedCostMicroUsd: 1_000_000,
                    costShareRatio: 0.2,
                    avgOutputTps: 0,
                    listCostMicroUsd: 3_000_000,
                    subscriptionCostMicroUsd: nil
                )
            ],
            totalCostMicroUsd: 5_000_000,
            totalCacheSavedMicroUsd: 0,
            subscriptionAllocations: [
                ProviderSubscriptionAllocationDTO(
                    providerId: "claude_code",
                    planNames: ["Claude Pro"],
                    monthlyFeeMicroUsd: 20_000_000,
                    periodFeeMicroUsd: 1_000_000
                )
            ]
        )
        let pricedRows = ModelComparisonBuilder.buildModelComparison(models: pricingReport, speed: nil)
        let withPlan = try XCTUnwrap(pricedRows.first { $0.providerId == "claude_code" })
        let withoutPlan = try XCTUnwrap(pricedRows.first { $0.providerId == "kimi_code" })

        XCTAssertEqual(ModelComparisonBuilder.priceForBasis(row: withPlan, basis: .list), BasisPrice(perMMicroUsd: 5_000_000, basis: .list))
        XCTAssertEqual(ModelComparisonBuilder.priceForBasis(row: withPlan, basis: .actual), BasisPrice(perMMicroUsd: 2_000_000, basis: .actual))
        XCTAssertEqual(ModelComparisonBuilder.priceForBasis(row: withPlan, basis: .subscription), BasisPrice(perMMicroUsd: 500_000, basis: .subscription))
        XCTAssertEqual(ModelComparisonBuilder.priceForBasis(row: withoutPlan, basis: .subscription), BasisPrice(perMMicroUsd: 1_000_000, basis: .actual))

        // 2b. applyPriceBasis updates per-1M cost, sets priceFallback on fallback rows, and drives sorting.
        let subBasisRows = ModelComparisonBuilder.applyPriceBasis(pricedRows, basis: .subscription)
        let subWithPlan = try XCTUnwrap(subBasisRows.first { $0.providerId == "claude_code" })
        let subWithoutPlan = try XCTUnwrap(subBasisRows.first { $0.providerId == "kimi_code" })
        XCTAssertEqual(subWithPlan.costPerMMicroUsd ?? 0, 500_000, accuracy: 0.01)
        XCTAssertFalse(subWithPlan.priceFallback)
        XCTAssertEqual(subWithoutPlan.costPerMMicroUsd ?? 0, 1_000_000, accuracy: 0.01)
        XCTAssertTrue(subWithoutPlan.priceFallback)

        let sortedBySubPrice = ModelComparisonBuilder.sortComparisonRows(
            subBasisRows,
            key: .costPerMMicroUsd,
            descending: false
        )
        XCTAssertEqual(sortedBySubPrice.first?.providerId, "claude_code")

        let listBasisRows = ModelComparisonBuilder.applyPriceBasis(pricedRows, basis: .list)
        let sortedByListPrice = ModelComparisonBuilder.sortComparisonRows(
            listBasisRows,
            key: .costPerMMicroUsd,
            descending: false
        )
        XCTAssertEqual(sortedByListPrice.first?.providerId, "kimi_code")

        let emptyRow = ModelComparisonRow(
            key: "empty",
            modelId: "empty",
            providerId: "kimi_code",
            requests: 0,
            totalTokens: 0,
            outputTokens: 0,
            costMicroUsd: 0,
            cacheSavedMicroUsd: 0,
            costPerMMicroUsd: nil,
            outputPricePerMMicroUsd: nil,
            cacheHitRatio: nil,
            meanTps: nil,
            p95Tps: nil,
            avgTtftMs: nil,
            avgDurationMs: nil,
            speedSamples: 0
        )
        XCTAssertNil(ModelComparisonBuilder.priceForBasis(row: emptyRow, basis: .actual))

        // Allocated fees keep four decimals; other bases use the usual precision.
        XCTAssertEqual(TokenVaneFormatters.formatCurrency(microUsd: 10_149.75, currency: "USD", rateString: "7.25",
                                                          decimals: PriceBasis.subscription.priceDecimals), "$0.0101")
        XCTAssertEqual(TokenVaneFormatters.formatCurrency(microUsd: 10_250, currency: "USD", rateString: "7.25",
                                                          decimals: PriceBasis.subscription.priceDecimals), "$0.0103")
        XCTAssertEqual(TokenVaneFormatters.formatCurrency(microUsd: 1_530_000, currency: "USD", rateString: "7.25",
                                                          decimals: PriceBasis.list.priceDecimals), "$1.53")

        // The home chart keeps six models, folds the rest into one series and loses no tokens.
        let hourly = (1...8).map { index in
            TrendSeriesDTO(key: "m\(index)", label: "", totalTokens: 30, totalCostMicroUsd: 0, points: [
                TrendPointDTO(bucketStartMs: 0, tokens: 10, costMicroUsd: 0, requests: 1),
                TrendPointDTO(bucketStartMs: 3_600_000, tokens: 20, costMicroUsd: 0, requests: 1)
            ])
        }
        let segments = IntradayPulseSegment.grouped(hourly, byModel: true)
        let legend = IntradayPulseSegment.legend(segments, dimension: .model)
        XCTAssertEqual(legend.count, 7)
        XCTAssertEqual(legend.prefix(6).map(\.label), (1...6).map { "m\($0)" })
        XCTAssertEqual(segments.filter { $0.bucketStartMs == 0 }.reduce(0) { $0 + $1.tokens }, 80)
        XCTAssertEqual(segments.filter { $0.bucketStartMs == 3_600_000 }.reduce(0) { $0 + $1.tokens }, 160)
        XCTAssertTrue(IntradayPulseSegment.grouped([], byModel: true).isEmpty)

        // Model chart colors follow each model's provider primary color (matching desktop),
        // with distinct tonal variants for additional models under the same provider.
        let providerAlignedColors = TokenVaneFormatters.modelSeriesHexColors([
            (key: "gemini-4-neon", providerId: "antigravity"),
            (key: "claude-opus-5-6", providerId: "claude_code"),
            (key: "gpt-6.3-astra", providerId: "codex"),
            (key: "claude-sonnet-4-5", providerId: "claude_code"),
            (key: "claude-haiku-4-5", providerId: nil)
        ])
        XCTAssertEqual(providerAlignedColors["gemini-4-neon"], "#4F6BF0")
        XCTAssertEqual(providerAlignedColors["claude-opus-5-6"], "#D96B43")
        XCTAssertEqual(providerAlignedColors["gpt-6.3-astra"], "#249B74")
        XCTAssertEqual(providerAlignedColors["claude-sonnet-4-5"], "#E59A7F")
        XCTAssertEqual(providerAlignedColors["claude-haiku-4-5"], "#A4553D")
        XCTAssertEqual(TokenVaneFormatters.inferModelProviderId("gpt-6.3-astra"), "codex")
        XCTAssertEqual(TokenVaneFormatters.inferModelProviderId("claude-opus-5-6"), "claude_code")
        XCTAssertEqual(TokenVaneFormatters.inferModelProviderId("gemini-4-neon"), "antigravity")

        // TrendSeriesDTO decodes optional provider_id when present and defaults to nil when omitted.
        let seriesWithProvider = try JSONDecoder().decode(
            TrendSeriesDTO.self,
            from: Data(#"{"key":"claude-opus-5-6","label":"claude-opus-5-6","provider_id":"claude_code","total_tokens":100,"total_cost_micro_usd":10,"points":[]}"#.utf8)
        )
        XCTAssertEqual(seriesWithProvider.providerId, "claude_code")
        let seriesWithoutProvider = try JSONDecoder().decode(
            TrendSeriesDTO.self,
            from: Data(#"{"key":"claude-opus-5-6","label":"claude-opus-5-6","total_tokens":100,"total_cost_micro_usd":10,"points":[]}"#.utf8)
        )
        XCTAssertNil(seriesWithoutProvider.providerId)

        // 3. Carries speed_basis through DTO decoding.
        let speedJSON = """
        {
          "providers": [
            {
              "provider_id": "codex",
              "sample_count": 120,
              "mean_tps": 42.0,
              "p50_tps": 40.0,
              "p95_tps": 70.0,
              "max_tps": 90.0,
              "min_tps": 12.0,
              "avg_duration_ms": 9000.0,
              "avg_ttft_ms": 3000.0,
              "speed_basis": "decode"
            }
          ],
          "models": [
            {
              "model_id": "gpt-6-astra",
              "provider_id": "codex",
              "sample_count": 120,
              "mean_tps": 42.0,
              "p50_tps": 40.0,
              "p95_tps": 70.0,
              "max_tps": 90.0,
              "min_tps": 12.0,
              "latest_tps": 41.0,
              "avg_duration_ms": 9000.0,
              "avg_ttft_ms": 3000.0,
              "speed_basis": "decode"
            },
            {
              "model_id": "gemini-pro",
              "provider_id": "antigravity",
              "sample_count": 120,
              "mean_tps": 30.0,
              "p50_tps": 28.0,
              "p95_tps": 40.0,
              "max_tps": 50.0,
              "min_tps": 15.0,
              "latest_tps": 31.0,
              "avg_duration_ms": 9000.0,
              "avg_ttft_ms": 3000.0,
              "speed_basis": "end_to_end"
            },
            {
              "model_id": "legacy",
              "provider_id": "claude_code",
              "sample_count": 25,
              "mean_tps": 50.0,
              "p50_tps": 50.0,
              "p95_tps": 60.0,
              "max_tps": 70.0,
              "min_tps": 30.0,
              "latest_tps": 50.0,
              "avg_duration_ms": 5000.0,
              "avg_ttft_ms": 500.0
            }
          ],
          "from_hourly_rollups": false
        }
        """
        let decodedSpeed = try JSONDecoder().decode(SpeedLatencyReportDTO.self, from: Data(speedJSON.utf8))
        let basisRows = ModelComparisonBuilder.buildModelComparison(models: nil, speed: decodedSpeed)
        let basisByModel = Dictionary(uniqueKeysWithValues: basisRows.map { ($0.modelId, $0.speedBasis) })
        XCTAssertEqual(basisByModel["gpt-6-astra"] ?? nil, .decode)
        XCTAssertEqual(basisByModel["gemini-pro"] ?? nil, .endToEnd)
        XCTAssertEqual(basisByModel["legacy"] ?? nil, nil)
    }

    private final class ResetAlertCapture: @unchecked Sendable {
        private let lock = NSLock()
        private var deliveredEvents: [QuotaResetEvent] = []
        private var scheduledPlans: [[PlannedResetNotification]] = []

        var delivered: [QuotaResetEvent] { lock.withLock { deliveredEvents } }
        var plans: [[PlannedResetNotification]] { lock.withLock { scheduledPlans } }

        func deliver(_ events: [QuotaResetEvent]) { lock.withLock { deliveredEvents += events } }
        func schedule(_ plan: [PlannedResetNotification]) { lock.withLock { scheduledPlans.append(plan) } }
    }

    private func makeResetSub(used: Double, resetsAt: Int64?, updatedAt: Int64) -> RemoteSubscriptionSnapshotDTO {
        RemoteSubscriptionSnapshotDTO(
            deviceId: "dev-reset",
            deviceDisplayName: "Desktop",
            planId: "claude_max",
            windowId: "5h",
            providerId: "claude_code",
            planName: "Claude Max",
            windowLabel: "5h",
            usedPercent: used,
            resetsAtMs: resetsAt,
            source: "official_header",
            updatedAtMs: updatedAt
        )
    }

    @MainActor
    private func makeResetNotifier(_ capture: ResetAlertCapture, canArm: Bool = true) -> (notifier: QuotaResetNotifier, cleanUp: () -> Void) {
        let suiteName = "tokenvane.reset.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        let notifier = QuotaResetNotifier(
            userDefaults: defaults,
            installCenterDelegate: false,
            customDeliver: { capture.deliver($0) },
            customSchedule: { capture.schedule($0); return canArm }
        )
        return (notifier, { defaults.removePersistentDomain(forName: suiteName) })
    }

    /// The alert fired on time while the app was closed. Opening it later reloads stale local data first and
    /// pulls the new cycle a moment after; neither step may announce the same reset again.
    @MainActor
    func testOpeningAppAfterScheduledResetFiredDoesNotAnnounceItAgain() async {
        let t0: Int64 = 1_763_265_600_000
        let reset = t0 + 3_600_000
        for openedAfterMs: Int64 in [60_000, 10 * 60_000, 3 * 3_600_000, 2 * 86_400_000] {
            let capture = ResetAlertCapture()
            let (notifier, cleanUp) = makeResetNotifier(capture)
            defer { cleanUp() }
            let before = makeResetSub(used: 72, resetsAt: reset, updatedAt: t0)
            _ = await notifier.processSubscriptions([before], nowMs: t0)
            XCTAssertEqual(capture.plans.last?.map(\.resetsAtMs), [reset])

            let openedAt = reset + openedAfterMs
            _ = await notifier.processSubscriptions([before], nowMs: openedAt)
            let after = makeResetSub(used: 18, resetsAt: openedAt + 7_200_000, updatedAt: openedAt)
            let events = await notifier.processSubscriptions([after], nowMs: openedAt + 1_000)

            XCTAssertTrue(events.isEmpty, "opened \(openedAfterMs) ms after the reset")
            XCTAssertTrue(capture.delivered.isEmpty)
            XCTAssertEqual(capture.plans.last?.map(\.resetsAtMs), [openedAt + 7_200_000], "next cycle must be armed")
        }
    }

    /// A reset seen shortly before the predicted time replaces the pending alert, so it has to be announced now.
    @MainActor
    func testResetObservedJustBeforeScheduledTimeIsAnnouncedImmediately() async {
        let t0: Int64 = 1_763_265_600_000
        let reset = t0 + 3_600_000
        let capture = ResetAlertCapture()
        let (notifier, cleanUp) = makeResetNotifier(capture)
        defer { cleanUp() }
        _ = await notifier.processSubscriptions([makeResetSub(used: 72, resetsAt: reset, updatedAt: t0)], nowMs: t0)
        let early = reset - 60_000
        let events = await notifier.processSubscriptions(
            [makeResetSub(used: 0, resetsAt: reset + 18_000_000, updatedAt: early)],
            nowMs: early
        )
        XCTAssertEqual(events.count, 1)
        XCTAssertEqual(events.first?.kind, .scheduled)
        XCTAssertEqual(capture.delivered.count, 1)
    }

    /// The reported reset time jitters by seconds; a sync between the alert and the reported time must not arm
    /// a second alert for the same cycle.
    @MainActor
    func testResetTimeJitterDoesNotArmSecondAlertForSameCycle() async {
        let t0: Int64 = 1_763_265_600_000
        let reset = t0 + 3_600_000
        let capture = ResetAlertCapture()
        let (notifier, cleanUp) = makeResetNotifier(capture)
        defer { cleanUp() }
        _ = await notifier.processSubscriptions([makeResetSub(used: 72, resetsAt: reset, updatedAt: t0)], nowMs: t0)
        _ = await notifier.processSubscriptions(
            [makeResetSub(used: 73, resetsAt: reset + 40_000, updatedAt: reset + 5_000)],
            nowMs: reset + 5_000
        )
        XCTAssertEqual(capture.plans.last, [])
        let events = await notifier.processSubscriptions(
            [makeResetSub(used: 0, resetsAt: reset + 18_000_000, updatedAt: reset + 70_000)],
            nowMs: reset + 70_000
        )
        XCTAssertTrue(events.isEmpty)
    }

    /// A sync in the last seconds before the reset leaves the imminent alert alone instead of cancelling it.
    @MainActor
    func testSyncRightBeforeResetKeepsImminentAlert() {
        let reset: Int64 = 1_763_265_600_000
        let now = reset - 2_000
        func keptAlerts(_ sub: RemoteSubscriptionSnapshotDTO, usedBefore: Double = 72) -> Set<String> {
            let before = [sub.id: QuotaBaseline(usedPercent: usedBefore, resetsAtMs: reset, updatedAtMs: now - 10, scheduledResetAtMs: reset)]
            let after = QuotaResetDetector.detectResets(previous: before, current: [sub], nowMs: now).baselines
            let plan = QuotaResetDetector.reconcilePlan(for: [sub], baselines: after, nowMs: now)
            XCTAssertTrue(plan.toArm.isEmpty)
            return plan.keepPending
        }
        let same = makeResetSub(used: 72, resetsAt: reset, updatedAt: now)
        XCTAssertEqual(keptAlerts(same), [same.id])
        // Used so little that the drop to zero alone is not announced.
        XCTAssertEqual(keptAlerts(makeResetSub(used: 0, resetsAt: reset, updatedAt: now), usedBefore: 0.8), [same.id])
        // The source briefly stopped reporting the reset time.
        XCTAssertEqual(keptAlerts(makeResetSub(used: 72, resetsAt: nil, updatedAt: now)), [same.id])
        // An out-of-date snapshot arrives late.
        XCTAssertEqual(keptAlerts(makeResetSub(used: 0, resetsAt: nil, updatedAt: now - 20)), [same.id])
        XCTAssertEqual(keptAlerts(makeResetSub(used: 40, resetsAt: reset + 9_000_000, updatedAt: now - 20)), [same.id])
        // The reset was seen and announced seconds early; the pending alert would repeat it.
        XCTAssertEqual(keptAlerts(makeResetSub(used: 0, resetsAt: reset, updatedAt: now)), [])
        XCTAssertEqual(keptAlerts(makeResetSub(used: 18, resetsAt: reset, updatedAt: now)), [])
    }

    /// Every way a reset can surface around its predicted time leads to exactly one announcement, counting
    /// the pre-armed alert if it was left to fire.
    @MainActor
    func testEachResetIsAnnouncedExactlyOnceAroundItsPredictedTime() async {
        let t0: Int64 = 1_763_265_600_000
        let reset = t0 + 3_600_000
        let next = reset + 18_000_000
        struct Step { let atMs: Int64; let used: Double; let resetsAt: Int64? }
        struct Case { let name: String; var startUsed = 72.0; var canArm = true; let steps: [Step] }
        let cases: [Case] = [
            Case(name: "reused at once while the reported time had jittered later", steps: [
                Step(atMs: reset - 600_000, used: 72, resetsAt: reset + 40_000),
                Step(atMs: reset + 5_000, used: 18, resetsAt: next)
            ]),
            Case(name: "drop first reported with the old reset time, then the new cycle", steps: [
                Step(atMs: reset + 5_000, used: 18, resetsAt: reset + 40_000),
                Step(atMs: reset + 60_000, used: 20, resetsAt: next)
            ]),
            Case(name: "new cycle visible two seconds early with similar usage", steps: [
                Step(atMs: reset - 2_000, used: 68, resetsAt: next)
            ]),
            Case(name: "new cycle visible early, already reused to the same level", steps: [
                Step(atMs: reset - 2_000, used: 72, resetsAt: next)
            ]),
            Case(name: "barely used window replaced early", startUsed: 0.8, steps: [
                Step(atMs: reset - 2_000, used: 0, resetsAt: next)
            ]),
            Case(name: "zero a minute early with the old time, reused, then the new cycle", steps: [
                Step(atMs: reset - 60_000, used: 0, resetsAt: reset),
                Step(atMs: reset - 30_000, used: 3, resetsAt: reset),
                Step(atMs: reset + 60_000, used: 5, resetsAt: next)
            ]),
            Case(name: "alert could not be armed, reset surfaces in two steps", canArm: false, steps: [
                Step(atMs: reset + 5_000, used: 18, resetsAt: reset),
                Step(atMs: reset + 60_000, used: 20, resetsAt: next)
            ]),
            Case(name: "reset time missing, then zero, then the new cycle", steps: [
                Step(atMs: reset + 5_000, used: 72, resetsAt: nil),
                Step(atMs: reset + 30_000, used: 0, resetsAt: nil),
                Step(atMs: reset + 60_000, used: 3, resetsAt: next)
            ])
        ]
        for testCase in cases {
            let capture = ResetAlertCapture()
            let (notifier, cleanUp) = makeResetNotifier(capture, canArm: testCase.canArm)
            defer { cleanUp() }
            let start = makeResetSub(used: testCase.startUsed, resetsAt: reset, updatedAt: t0)
            _ = await notifier.processSubscriptions([start], nowMs: t0)
            var armedFired = testCase.canArm
            for step in testCase.steps {
                let sub = makeResetSub(used: step.used, resetsAt: step.resetsAt, updatedAt: step.atMs)
                _ = await notifier.processSubscriptions([sub], nowMs: step.atMs)
                // Before the due time, an announced reset or a re-armed one takes the pending alert with it.
                if step.atMs < reset, !capture.delivered.isEmpty || capture.plans.last?.first?.resetsAtMs == next {
                    armedFired = false
                }
            }
            XCTAssertEqual(capture.delivered.count + (armedFired ? 1 : 0), 1, testCase.name)
            let lastReset = testCase.steps.last?.resetsAt
            let nextIsUsed = (testCase.steps.last?.used ?? 0) > 0
            XCTAssertEqual(capture.plans.last?.map(\.resetsAtMs), nextIsUsed ? lastReset.map { [$0] } : [], testCase.name)
        }
    }

    /// Sources that stop reporting reset times, and windows of only a few minutes: every cycle is still announced.
    @MainActor
    func testFollowingCyclesAreAnnouncedWithoutResetTimeAndForShortWindows() async {
        let t0: Int64 = 1_763_265_600_000
        let reset = t0 + 3_600_000
        func run(_ steps: [(atMs: Int64, used: Double, resetsAt: Int64?)], canArm: Bool = true) async -> ResetAlertCapture {
            let capture = ResetAlertCapture()
            let (notifier, cleanUp) = makeResetNotifier(capture, canArm: canArm)
            defer { cleanUp() }
            for step in steps {
                let sub = makeResetSub(used: step.used, resetsAt: step.resetsAt, updatedAt: step.atMs)
                _ = await notifier.processSubscriptions([sub], nowMs: step.atMs)
            }
            return capture
        }
        let seenEarly = await run([
            (t0, 72, reset), (reset - 30_000, 0, reset), (reset + 60_000, 50, nil), (reset + 18_001_000, 0, nil)
        ])
        XCTAssertEqual(seenEarly.delivered.count, 2)
        // The first reset is covered by the alert that fired on time.
        let firedOnTime = await run([
            (t0, 72, reset), (reset + 30_000, 0, nil), (reset + 60_000, 50, nil), (reset + 18_001_000, 0, nil)
        ])
        XCTAssertEqual(firedOnTime.delivered.count, 1)
        let neverTimed = await run([(t0, 72, nil), (t0 + 1_000, 0, nil), (t0 + 2_000, 3, nil), (t0 + 3_000, 0, nil)])
        XCTAssertEqual(neverTimed.delivered.count, 2)
        // Idle windows lose their reset time; light use in between brings it back.
        let next = reset + 18_000_000
        let idleBetween = await run([
            (t0, 72, reset), (reset + 30_000, 0, nil), (reset + 3_600_000, 3, next), (next + 60_000, 0, nil)
        ], canArm: false)
        XCTAssertEqual(idleBetween.delivered.count, 2)
        // The old reset time must not turn a late new one into a second announcement.
        let lateTime = await run([
            (t0, 72, reset), (reset - 30_000, 0, reset), (reset + 60_000, 50, nil), (reset + 1_900_000, 50, nil),
            (reset + 1_930_000, 50, next)
        ])
        XCTAssertEqual(lateTime.delivered.count, 1)

        let quarter: Int64 = 15 * 60_000
        let shortWindow = await run([
            (t0, 72, reset), (reset + 5_000, 0, reset + quarter), (reset + 30_000, 30, reset + quarter)
        ])
        XCTAssertTrue(shortWindow.delivered.isEmpty)
        XCTAssertEqual(shortWindow.plans.last?.map(\.resetsAtMs), [reset + quarter])
        XCTAssertEqual(QuotaResetDetector.minimumCycleAdvanceMs(windowId: "15m"), quarter / 2)
        XCTAssertEqual(QuotaResetDetector.minimumCycleAdvanceMs(windowId: "5h"), 2 * quarter)
    }

    /// A rolling window's end slides along with the clock. That is not a reset, however often it is observed.
    @MainActor
    func testSlidingWindowEndIsNotAnnouncedAsReset() async {
        let t0: Int64 = 1_763_265_600_000
        let capture = ResetAlertCapture()
        let (notifier, cleanUp) = makeResetNotifier(capture)
        defer { cleanUp() }
        _ = await notifier.processSubscriptions([makeResetSub(used: 72, resetsAt: t0 + 120_000, updatedAt: t0)], nowMs: t0)
        for step in Int64(1)...5 {
            let now = t0 + step * 121_000 - 121_000 + 1
            let end = t0 + 120_000 + step * 121_000
            _ = await notifier.processSubscriptions([makeResetSub(used: 72 - Double(step) / 100, resetsAt: end, updatedAt: now)], nowMs: now)
            XCTAssertEqual(capture.plans.last?.map(\.resetsAtMs), [end])
        }
        XCTAssertTrue(capture.delivered.isEmpty)
    }

    /// Quota topped up long before the reset, while the reset time is missing for a moment: the alert stays armed.
    @MainActor
    func testEarlyTopUpWithoutResetTimeKeepsAlertForRealReset() {
        let reset: Int64 = 1_763_265_600_000
        let now = reset - 3_600_000
        let sub = makeResetSub(used: 35, resetsAt: nil, updatedAt: now)
        let before = [sub.id: QuotaBaseline(usedPercent: 72, resetsAtMs: reset, updatedAtMs: now - 10, scheduledResetAtMs: reset)]
        let outcome = QuotaResetDetector.detectResets(previous: before, current: [sub], nowMs: now)
        XCTAssertEqual(outcome.events.count, 1)
        XCTAssertEqual(outcome.events.first?.kind, .early)
        XCTAssertEqual(outcome.baselines[sub.id]?.resetsAtMs, reset)
        XCTAssertEqual(QuotaResetDetector.reconcilePlan(for: [sub], baselines: outcome.baselines, nowMs: now).keepPending, [sub.id])
    }

    private func accountSub(_ device: String, members: [String], used: Double, resetsAt: Int64?, updatedAt: Int64) -> RemoteSubscriptionSnapshotDTO {
        RemoteSubscriptionSnapshotDTO(
            deviceId: device, deviceDisplayName: device, planId: "claude", windowId: "5h",
            providerId: "claude_code", planName: "Claude Max", windowLabel: "5h", usedPercent: used,
            resetsAtMs: resetsAt, source: "official_cli", updatedAtMs: updatedAt,
            memberIds: members.map { "\($0)::claude::5h" }
        )
    }

    /// Seconds before the reset a device with a smaller id joins the account. Its row cannot be armed in time,
    /// so the alert armed under the old row has to stay.
    @MainActor
    func testDeviceJoiningRightBeforeTheResetKeepsThePendingAlert() async {
        let reset: Int64 = 1_763_265_600_000
        let now = reset - 3_000
        let alone = accountSub("b", members: ["b"], used: 80, resetsAt: reset, updatedAt: now - 60_000)
        let before = [alone.id: QuotaBaseline(usedPercent: 80, resetsAtMs: reset, updatedAtMs: now - 60_000, scheduledResetAtMs: reset)]
        let joined = accountSub("a", members: ["a", "b"], used: 80, resetsAt: reset, updatedAt: now)

        let outcome = QuotaResetDetector.detectResets(previous: before, current: [joined], nowMs: now)
        XCTAssertTrue(outcome.events.isEmpty)
        XCTAssertEqual(Set(outcome.baselines.keys), [joined.id])
        XCTAssertEqual(outcome.baselines[joined.id]?.pendingAlertSubscriptionId, alone.id)
        let plan = QuotaResetDetector.reconcilePlan(for: [joined], baselines: outcome.baselines, nowMs: now)
        XCTAssertEqual(plan.keepPending, [joined.id])
        XCTAssertTrue(plan.toArm.isEmpty)

        // The old alert fired, so the new cycle is not announced a second time.
        let later = reset + 60_000
        let next = accountSub("a", members: ["a", "b"], used: 1, resetsAt: reset + 5 * 3_600_000, updatedAt: later)
        let after = QuotaResetDetector.detectResets(previous: outcome.baselines, current: [next], nowMs: later)
        XCTAssertTrue(after.events.isEmpty)
    }

    /// With more time left the alert moves to the merged row; only that one is armed.
    @MainActor
    func testDeviceJoiningEarlyRearmsTheAlertUnderTheMergedRow() async {
        let t0: Int64 = 1_763_265_600_000
        let reset = t0 + 3_600_000
        let capture = ResetAlertCapture()
        let (notifier, cleanUp) = makeResetNotifier(capture)
        defer { cleanUp() }
        _ = await notifier.processSubscriptions([accountSub("b", members: ["b"], used: 80, resetsAt: reset, updatedAt: t0)], nowMs: t0)
        let joined = accountSub("a", members: ["a", "b"], used: 80, resetsAt: reset, updatedAt: t0 + 1_000)
        _ = await notifier.processSubscriptions([joined], nowMs: t0 + 1_000)
        XCTAssertEqual(capture.plans.last?.map(\.subscriptionId), [joined.id])
        let next = accountSub("a", members: ["a", "b"], used: 1, resetsAt: reset + 5 * 3_600_000, updatedAt: reset + 60_000)
        _ = await notifier.processSubscriptions([next], nowMs: reset + 60_000)
        XCTAssertTrue(capture.delivered.isEmpty)
    }

    /// The device joins in the very sync that shows the reset, and no alert was armed: announce it, once.
    @MainActor
    func testResetSeenWhileADeviceJoinsIsAnnouncedOnce() {
        let reset: Int64 = 1_763_265_600_000
        let now = reset + 60_000
        let old = QuotaBaseline(usedPercent: 80, resetsAtMs: reset, updatedAtMs: now - 600_000)
        let joined = accountSub("a", members: ["a", "b"], used: 2, resetsAt: reset + 5 * 3_600_000, updatedAt: now)
        let outcome = QuotaResetDetector.detectResets(previous: ["b::claude::5h": old], current: [joined], nowMs: now)
        XCTAssertEqual(outcome.events.map(\.id), [joined.id])

        // If "a" had already shown the new cycle by itself, there is nothing left to announce.
        let seen = QuotaBaseline(usedPercent: 2, resetsAtMs: reset + 5 * 3_600_000, updatedAtMs: now - 1_000)
        let quiet = QuotaResetDetector.detectResets(
            previous: ["a::claude::5h": seen, "b::claude::5h": old], current: [joined], nowMs: now
        )
        XCTAssertTrue(quiet.events.isEmpty)
    }

    private func keyedSub(_ device: String, members: [String], key: String?, used: Double, resetsAt: Int64?, updatedAt: Int64) -> RemoteSubscriptionSnapshotDTO {
        let sub = accountSub(device, members: members, used: used, resetsAt: resetsAt, updatedAt: updatedAt)
        return RemoteSubscriptionSnapshotDTO(
            deviceId: sub.deviceId, deviceDisplayName: sub.deviceDisplayName, planId: sub.planId, windowId: sub.windowId,
            providerId: sub.providerId, planName: sub.planName, windowLabel: sub.windowLabel, usedPercent: used,
            resetsAtMs: resetsAt, source: sub.source, updatedAtMs: updatedAt, memberIds: sub.memberIds, accountKey: key
        )
    }

    /// "a" gave the shared row its id and then signs out or switches accounts, seconds before the reset.
    @MainActor
    func testAlertFollowsTheAccountWhenItsDevicesPart() {
        let reset: Int64 = 1_763_265_600_000
        let now = reset - 3_000
        for key in ["v1:old", nil] as [String?] {
            let shared = keyedSub("a", members: ["a", "b"], key: key, used: 80, resetsAt: reset, updatedAt: now - 60_000)
            var before = QuotaResetDetector.detectResets(previous: [:], current: [shared], nowMs: now - 60_000).baselines
            before[shared.id]?.scheduledResetAtMs = reset
            let left = keyedSub("b", members: ["b"], key: key, used: 80, resetsAt: reset, updatedAt: now)
            let moved = keyedSub("a", members: ["a"], key: key == nil ? nil : "v1:new", used: 2, resetsAt: reset + 4 * 3_600_000, updatedAt: now)

            for current in [[left], [left, moved]] {
                let outcome = QuotaResetDetector.detectResets(previous: before, current: current, nowMs: now)
                XCTAssertTrue(outcome.events.isEmpty, "switching accounts is not a reset")
                XCTAssertEqual(outcome.baselines[left.id]?.pendingAlertSubscriptionId, shared.id)
                let plan = QuotaResetDetector.reconcilePlan(for: current, baselines: outcome.baselines, nowMs: now)
                XCTAssertEqual(plan.keepPending, [left.id])
                // The alert of the new account must not replace the pending one.
                XCTAssertFalse(plan.toArm.map(\.id).contains(QuotaResetDetector.scheduledNotificationIdentifier(subscriptionId: shared.id)))
                XCTAssertEqual(plan.toArm.map(\.subscriptionId), current.count == 2 ? [moved.id] : [])
            }
        }
    }

    @MainActor
    func testResetIsStillAnnouncedAfterTheNamingDeviceLeft() {
        let reset: Int64 = 1_763_265_600_000
        let shared = keyedSub("a", members: ["a", "b"], key: "v1:old", used: 80, resetsAt: reset, updatedAt: reset - 60_000)
        let before = QuotaResetDetector.detectResets(previous: [:], current: [shared], nowMs: reset - 60_000).baselines
        let next = keyedSub("b", members: ["b"], key: "v1:old", used: 1, resetsAt: reset + 5 * 3_600_000, updatedAt: reset + 60_000)
        let outcome = QuotaResetDetector.detectResets(previous: before, current: [next], nowMs: reset + 60_000)
        XCTAssertEqual(outcome.events.map(\.id), [next.id])
        XCTAssertEqual(Set(outcome.baselines.keys), [next.id])
    }

    /// The device with the latest reading left. The older reading of the other one is not a reset.
    @MainActor
    func testFallingBackToAnOlderReadingIsNotAReset() {
        let reset: Int64 = 1_763_265_600_000
        let now = reset - 3_600_000
        let shared = keyedSub("a", members: ["a", "b"], key: "v1:old", used: 80, resetsAt: reset, updatedAt: now)
        let before = QuotaResetDetector.detectResets(previous: [:], current: [shared], nowMs: now).baselines
        let alone = keyedSub("a", members: ["a"], key: "v1:old", used: 30, resetsAt: reset, updatedAt: now + 1_000)
        XCTAssertTrue(QuotaResetDetector.detectResets(previous: before, current: [alone], nowMs: now + 1_000).events.isEmpty)
    }

    /// The same for a window without a reset time, where the remaining row also changes its id.
    @MainActor
    func testFallingBackToAnOlderReadingWithoutResetTimeIsNotAReset() {
        let now: Int64 = 1_763_265_600_000
        let shared = keyedSub("a", members: ["a", "b"], key: "v1:old", used: 90, resetsAt: nil, updatedAt: now - 60_000)
        let before = QuotaResetDetector.detectResets(previous: [:], current: [shared], nowMs: now - 60_000).baselines
        let left = keyedSub("b", members: ["b"], key: "v1:old", used: 30, resetsAt: nil, updatedAt: now - 120_000)
        let moved = keyedSub("a", members: ["a"], key: "v1:new", used: 5, resetsAt: nil, updatedAt: now)
        let parted = QuotaResetDetector.detectResets(previous: before, current: [left, moved], nowMs: now)
        XCTAssertTrue(parted.events.isEmpty)
        // From here on the remaining device counts on its own again.
        let next = keyedSub("b", members: ["b"], key: "v1:old", used: 0, resetsAt: nil, updatedAt: now + 60_000)
        let outcome = QuotaResetDetector.detectResets(previous: parted.baselines, current: [next, moved], nowMs: now + 60_000)
        XCTAssertEqual(outcome.events.map(\.id), [next.id])
    }

    @MainActor
    func testPinnedRowFollowsItsAccount() {
        let reset: Int64 = 1_763_265_600_000
        let pin = QuotaLineage(keyedSub("a", members: ["a", "b"], key: "v1:old", used: 80, resetsAt: reset, updatedAt: 1))
        let left = keyedSub("b", members: ["b"], key: "v1:old", used: 1, resetsAt: reset + 1, updatedAt: 2)
        let moved = keyedSub("a", members: ["a"], key: "v1:new", used: 2, resetsAt: reset, updatedAt: 2)
        XCTAssertEqual(pin.successor(in: [moved, left])?.id, left.id)
        XCTAssertEqual(pin.successor(in: [left])?.id, left.id)
        XCTAssertNil(pin.successor(in: [moved]))
    }

    /// The same API key on the phone and a computer: one row, and the phone's own plan points to it.
    func testQuotaReadOnThePhoneJoinsTheSyncedRow() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        func makeCore(_ name: String) throws -> CoreClientActor {
            try CoreClientActor(
                dbPath: tempDir.appendingPathComponent("\(name).sqlite").path,
                localDeviceName: name,
                snapshotURL: tempDir.appendingPathComponent("\(name).json")
            )
        }
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let core = try makeCore("iPhone")
        func read(apiKey: String) async throws {
            _ = try await core.applyOfficialBalancePayload(
                providerId: "qcode",
                endpoint: "https://api.qcode.cc/api/v1/usage",
                bodyJSON: #"{"data":{"balance":5,"daily_used":10,"daily_limit":10,"currency":"USD"}}"#,
                apiKey: apiKey,
                nowMs: nowMs
            )
        }
        let pull: [String: Any] = [
            "ok": true, "server_seq_ms": nowMs, "next_since_ms": nowMs, "has_more": false,
            "items": [[
                "mode": "plaintext", "seq_ms": nowMs, "device_id": "pc",
                "envelope": [
                    "schema_version": 1, "device_id": "pc", "device_display_name": "PC",
                    "generated_at_ms": nowMs, "since_watermark_ms": 0, "hourly_deltas": [[String: Any]](),
                    "subscription_snapshots": [[
                        "plan_id": "auto_qcode", "provider_id": "qcode", "plan_name": "QCode",
                        "window_id": "24h", "window_label": "24h", "used_percent": 90.0,
                        "source": "official_api", "observed_at_ms": nowMs - 60_000,
                        // Fingerprint of "sk-shared", as a computer computes it.
                        "account_key": "v1:9fa9789c55a169db3bd51a83b3342827"
                    ] as [String: Any]]
                ] as [String: Any]
            ] as [String: Any]]
        ]
        let body = String(data: try JSONSerialization.data(withJSONObject: pull), encoding: .utf8)!
        _ = try await core.ingestPullResponse(bodyJSON: body, e2eePassphrase: nil)

        try await read(apiKey: "sk-other")
        var boot = try await core.getBootstrap()
        var plans = try await core.queryLocalSubscriptions(nowMs: nowMs)
        XCTAssertEqual(boot.mergedSubscriptions.map(\.usedPercent), [90])
        XCTAssertFalse(try XCTUnwrap(plans.first).isListed(onDevice: nil))

        try await read(apiKey: "sk-shared")
        boot = try await core.getBootstrap()
        plans = try await core.queryLocalSubscriptions(nowMs: nowMs)
        XCTAssertEqual(boot.mergedSubscriptions.map(\.usedPercent), [100])
        XCTAssertEqual(boot.remoteSubscriptions.map(\.usedPercent), [90])
        let plan = try XCTUnwrap(plans.first)
        XCTAssertTrue(plan.isListed(onDevice: nil))
        XCTAssertTrue(plan.isListed(onDevice: "pc"))
        XCTAssertFalse(plan.isListed(onDevice: "mac"))
    }

    /// Permission was revoked seconds before the reset: the alert never shows, so it must not count as shown.
    @MainActor
    func testAlertLostWithPermissionDoesNotSwallowTheReset() async {
        let t0: Int64 = 1_763_265_600_000
        let reset = t0 + 3_600_000
        let capture = ResetAlertCapture()
        let suiteName = "tokenvane.reset.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }
        func notifier(authorized: Bool) -> QuotaResetNotifier {
            QuotaResetNotifier(
                userDefaults: defaults,
                installCenterDelegate: false,
                customDeliver: { capture.deliver($0) },
                customSchedule: { capture.schedule($0); return authorized }
            )
        }
        _ = await notifier(authorized: true).processSubscriptions([makeResetSub(used: 72, resetsAt: reset, updatedAt: t0)], nowMs: t0)
        _ = await notifier(authorized: false).processSubscriptions(
            [makeResetSub(used: 73, resetsAt: reset, updatedAt: reset - 2_000)],
            nowMs: reset - 2_000
        )
        let events = await notifier(authorized: true).processSubscriptions(
            [makeResetSub(used: 5, resetsAt: reset + 18_000_000, updatedAt: reset + 60_000)],
            nowMs: reset + 60_000
        )
        XCTAssertEqual(events.count, 1)
    }

    /// iOS keeps at most 64 pending requests; alerts left pending count towards the app's own limit.
    @MainActor
    func testPendingAlertsCountTowardsScheduleLimit() {
        let reset: Int64 = 1_763_265_600_000
        let now = reset - 2_000
        let subs = (0..<96).map { index in
            RemoteSubscriptionSnapshotDTO(
                deviceId: "dev-\(index)", deviceDisplayName: "Desktop", planId: "p", windowId: "5h",
                providerId: "codex", planName: "Plan", windowLabel: "5h", usedPercent: 60,
                resetsAtMs: index < 30 ? reset : reset + 3_600_000, source: "official_header", updatedAtMs: now
            )
        }
        let baselines = Dictionary(uniqueKeysWithValues: subs.prefix(30).map {
            ($0.id, QuotaBaseline(usedPercent: 60, resetsAtMs: reset, updatedAtMs: now, scheduledResetAtMs: reset))
        })
        let plan = QuotaResetDetector.reconcilePlan(for: subs, baselines: baselines, nowMs: now)
        XCTAssertEqual(plan.keepPending.count, 30)
        XCTAssertEqual(plan.toArm.count, 18)
    }

    @MainActor
    func testSwitchingAlertsOffAndOnDoesNotRepeatFiredAlert() async {
        let t0: Int64 = 1_763_265_600_000
        let reset = t0 + 3_600_000
        let capture = ResetAlertCapture()
        let (notifier, cleanUp) = makeResetNotifier(capture)
        defer { cleanUp() }
        _ = await notifier.processSubscriptions([makeResetSub(used: 72, resetsAt: reset, updatedAt: t0)], nowMs: t0)
        notifier.notificationsEnabled = false
        await notifier.cancelAllScheduledNotifications(nowMs: reset + 1_000)
        notifier.notificationsEnabled = true
        let events = await notifier.processSubscriptions(
            [makeResetSub(used: 5, resetsAt: reset + 18_000_000, updatedAt: reset + 60_000)],
            nowMs: reset + 60_000
        )
        XCTAssertTrue(events.isEmpty)
    }

    /// On screen, a late discovery is reported to the caller (in-app banner) without a system alert; it still
    /// counts as announced, so the next background sync stays quiet.
    @MainActor
    func testForegroundDiscoveryReturnsEventWithoutSystemAlert() async {
        let t0: Int64 = 1_763_265_600_000
        let capture = ResetAlertCapture()
        let (notifier, cleanUp) = makeResetNotifier(capture)
        defer { cleanUp() }
        _ = await notifier.processSubscriptions([makeResetSub(used: 80, resetsAt: nil, updatedAt: t0)], nowMs: t0)
        let dropped = makeResetSub(used: 0, resetsAt: nil, updatedAt: t0 + 1_000)
        let events = await notifier.processSubscriptions([dropped], nowMs: t0 + 1_000, deliverSystemAlerts: false)
        XCTAssertEqual(events.count, 1)
        let repeated = await notifier.processSubscriptions([dropped], nowMs: t0 + 2_000)
        XCTAssertTrue(repeated.isEmpty)
        XCTAssertTrue(capture.delivered.isEmpty)
    }

    @MainActor
    func testResetBannersAreShownOneAfterAnother() {
        let store = AppStore(demoMode: true)
        store.enqueueResetBanners(["A", "B", "A"])
        XCTAssertEqual(store.latestResetBanner, "A")
        store.dismissResetBanner()
        XCTAssertEqual(store.latestResetBanner, "B")
        store.dismissResetBanner()
        XCTAssertNil(store.latestResetBanner)
    }

    @MainActor
    func testResetBannersNameTheComputerWhenPlansRepeat() {
        func event(_ id: String, _ device: String, _ plan: String) -> QuotaResetEvent {
            QuotaResetEvent(
                id: id, deviceDisplayName: device, providerId: "codex", planName: plan, windowLabel: "5h",
                previousPercent: 80, currentPercent: 0
            )
        }
        let banners = AppStore.resetBanners(for: [event("1", "Mac", "Pro"), event("2", "PC", "Pro"), event("3", "PC", "Max")])
        XCTAssertEqual(Set(banners).count, 3)
        XCTAssertTrue(banners[0].hasSuffix(" · Mac"))
        XCTAssertFalse(banners[2].hasSuffix(" · PC"))
    }

    /// Two stretches of background time share one pull. It stops only when nobody has time left for it.
    @MainActor
    func testExpiredBackgroundTimeStopsOnlyItsOwnPull() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let core = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("expire.sqlite").path,
            localDeviceName: "iPhone-Test",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        _ = try await core.updateSyncConfig(enabled: true, workerURL: "https://mock-expire.tokenvane.local", e2eeEnabled: false)
        let mockId = "expire-\(UUID().uuidString)"
        let gate = DispatchSemaphore(value: 0)
        MockProtocolRegistry.shared.setHandler(id: mockId) { request in
            _ = gate.wait(timeout: .now() + 2)
            let body = #"{"ok":true,"server_seq_ms":100,"next_since_ms":101,"has_more":false,"items":[]}"#
            return (HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!, Data(body.utf8))
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }
        let coordinator = SyncCoordinator(
            core: core,
            secrets: InMemorySecretStore(initial: [.syncBearerToken: "tok"]),
            session: makeMockSession(id: mockId)
        )
        for expireBoth in [false, true] {
            let (first, second) = (UUID(), UUID())
            async let pull1 = coordinator.pullInBackground(waiter: first, silent: true)
            try await Task.sleep(for: .milliseconds(40))
            async let pull2 = coordinator.pullInBackground(waiter: second, silent: true)
            try await Task.sleep(for: .milliseconds(40))
            coordinator.backgroundTimeExpired(waiter: first)
            // Already done with the pull: must not touch it.
            coordinator.backgroundTimeExpired(waiter: first)
            if expireBoth { coordinator.backgroundTimeExpired(waiter: second) }
            gate.signal()
            gate.signal()
            let results = await (pull1, pull2)
            XCTAssertEqual(results.1, !expireBoth)
        }

        // A newer wake-up that arrives while the old pull is still winding down gets a pull of its own.
        let (old, new) = (UUID(), UUID())
        async let stopped = coordinator.pullInBackground(waiter: old, silent: true)
        try await Task.sleep(for: .milliseconds(40))
        coordinator.backgroundTimeExpired(waiter: old)
        async let fresh = coordinator.pullInBackground(waiter: new, silent: true)
        for _ in 0..<4 { gate.signal() }
        let outcome = await (stopped, fresh)
        XCTAssertTrue(outcome.1)
    }

    func testBackgroundTaskCompletionReportsOnlyOnce() {
        final class Results: @unchecked Sendable { var values: [Bool] = [] }
        let results = Results()
        let completion = BackgroundTaskCompletion { results.values.append($0) }
        completion.finish(success: true)
        completion.finish(success: false)
        XCTAssertEqual(results.values, [true])
    }

    @MainActor
    func testPaygKeyRejectionNeedsEveryEndpointToRefuseAndClearsOnNewKey() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let core = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("payg.sqlite").path,
            localDeviceName: "iPhone-Test",
            snapshotURL: tempDir.appendingPathComponent("widget.json")
        )
        let suiteName = "tokenvane.payg.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let secrets = InMemorySecretStore()
        let mockId = UUID().uuidString
        let coordinator = SyncCoordinator(core: core, secrets: secrets, session: makeMockSession(id: mockId))
        let store = AppStore(
            core: core,
            secrets: secrets,
            syncCoordinator: coordinator,
            resetNotifier: QuotaResetNotifier(userDefaults: defaults, installCenterDelegate: false),
            userDefaults: defaults
        )
        func respond(_ reply: @escaping @Sendable (URL) -> (Int, String)) {
            MockProtocolRegistry.shared.setHandler(id: mockId) { request in
                let (status, body) = reply(request.url!)
                return (HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: nil, headerFields: nil)!, Data(body.utf8))
            }
        }
        func account(_ id: String, _ provider: String) -> PaygAccountDTO {
            PaygAccountDTO(
                accountId: id, providerId: provider, accountName: id, enabled: true, manualBalanceMicroUsd: nil,
                balanceAnchorMs: nil, monthlyBudgetMicroUsd: nil, isAuto: false, updatedAtMs: 1
            )
        }
        let kimi = account("kimi", "kimi_code")
        let minimax = account("mm", "minimax_code")
        _ = await store.upsertPaygAccount(kimi, apiKey: "sk-test")
        _ = await store.upsertPaygAccount(minimax, apiKey: "sk-test")

        // One region refuses, another is down: not proof of a bad key.
        respond { $0.host == "api.moonshot.cn" ? (401, "{}") : (503, "{}") }
        _ = await store.refreshPaygBalance(kimi, bypassCooldown: true)
        XCTAssertTrue(store.rejectedPaygKeyAccountIds.isEmpty)

        respond { _ in (401, "{}") }
        _ = await store.refreshPaygBalance(kimi, bypassCooldown: true)
        XCTAssertEqual(store.rejectedPaygKeyAccountIds, ["kimi"])

        // MiniMax reports both rate limiting and a bad key with HTTP 200.
        respond { _ in (200, #"{"base_resp":{"status_code":1002,"status_msg":"rate limit"}}"#) }
        _ = await store.refreshPaygBalance(minimax, bypassCooldown: true)
        XCTAssertEqual(store.rejectedPaygKeyAccountIds, ["kimi"])
        respond { _ in (200, #"{"base_resp":{"status_code":1004,"status_msg":"invalid api key"}}"#) }
        _ = await store.refreshPaygBalance(minimax, bypassCooldown: true)
        XCTAssertEqual(store.rejectedPaygKeyAccountIds, ["kimi", "mm"])

        // Editing other fields keeps the flag; saving a new key clears it.
        _ = await store.upsertPaygAccount(kimi, apiKey: nil)
        XCTAssertTrue(store.rejectedPaygKeyAccountIds.contains("kimi"))
        _ = await store.upsertPaygAccount(kimi, apiKey: "sk-new")
        XCTAssertEqual(store.rejectedPaygKeyAccountIds, ["mm"])

        // The key is replaced while the old one is being refused: the late refusal is neither recorded nor shown.
        store.lastErrorMessage = nil
        respond { _ in
            try? secrets.saveSecret("sk-newer", account: .providerApiKey("kimi"))
            return (401, "{}")
        }
        _ = await store.refreshPaygBalance(kimi, bypassCooldown: true)
        XCTAssertEqual(store.rejectedPaygKeyAccountIds, ["mm"])
        XCTAssertNil(store.lastErrorMessage)

        // An outdated row must not send the new provider's key to the old provider.
        _ = await store.upsertPaygAccount(account("kimi", "deepseek_harness"), apiKey: "sk-deepseek")
        let requests = AtomicCounter()
        respond { _ in
            _ = requests.incrementAndGet()
            return (401, "{}")
        }
        _ = await store.refreshPaygBalance(kimi, bypassCooldown: true)
        XCTAssertEqual(requests.get(), 0)

    }

    /// Earlier versions could switch an automatic account to another provider. Whatever key is left under its id
    /// must never be sent anywhere, even if saving the account that replaces it fails half-way.
    @MainActor
    func testKeyLeftBehindBySwitchedAutomaticAccountIsNeverUsed() async throws {
        final class FlakySecretStore: SecretStoring, @unchecked Sendable {
            let base = InMemorySecretStore()
            var failingSave: KeychainSecretAccount?
            var failingDelete: KeychainSecretAccount?
            func saveSecret(_ value: String, account: KeychainSecretAccount) throws {
                if account == failingSave { throw KeychainStoreError.encodingFailed }
                try base.saveSecret(value, account: account)
            }
            func loadSecret(account: KeychainSecretAccount) throws -> String? { try base.loadSecret(account: account) }
            func deleteSecret(account: KeychainSecretAccount) throws {
                if account == failingDelete { throw KeychainStoreError.encodingFailed }
                try base.deleteSecret(account: account)
            }
        }
        func account(_ id: String, _ provider: String, isAuto: Bool = false) -> PaygAccountDTO {
            PaygAccountDTO(
                accountId: id, providerId: provider, accountName: id, enabled: true, manualBalanceMicroUsd: nil,
                balanceAnchorMs: nil, monthlyBudgetMicroUsd: nil, isAuto: isAuto, updatedAtMs: 1
            )
        }
        let legacySlot = KeychainSecretAccount.providerApiKey("auto_deepseek_harness")
        let switched = account("auto_deepseek_harness", "kimi_code", isAuto: true)
        let manual = account("manual", "kimi_code")
        XCTAssertEqual(account("auto_kimi_code", "kimi_code", isAuto: true).apiKeySlot, .providerApiKey("auto_kimi_code"))

        for failure in ["none", "save", "delete"] {
            let tempDir = try makeTempDir()
            defer { try? FileManager.default.removeItem(at: tempDir) }
            let core = try CoreClientActor(
                dbPath: tempDir.appendingPathComponent("payg.sqlite").path,
                localDeviceName: "iPhone-Test",
                snapshotURL: tempDir.appendingPathComponent("widget.json")
            )
            let suiteName = "tokenvane.payg.test.\(UUID().uuidString)"
            let defaults = UserDefaults(suiteName: suiteName)!
            defer { defaults.removePersistentDomain(forName: suiteName) }
            let secrets = FlakySecretStore()
            let mockId = UUID().uuidString
            let requests = AtomicCounter()
            MockProtocolRegistry.shared.setHandler(id: mockId) { request in
                _ = requests.incrementAndGet()
                return (HTTPURLResponse(url: request.url!, statusCode: 401, httpVersion: nil, headerFields: nil)!, Data())
            }
            defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }
            let store = AppStore(
                core: core,
                secrets: secrets,
                syncCoordinator: SyncCoordinator(core: core, secrets: secrets, session: makeMockSession(id: mockId)),
                resetNotifier: QuotaResetNotifier(userDefaults: defaults, installCenterDelegate: false),
                userDefaults: defaults
            )
            try await core.upsertPaygAccount(switched)
            try secrets.saveSecret("sk-left-behind", account: legacySlot)
            _ = await store.refreshPaygBalance(switched, bypassCooldown: true)
            XCTAssertEqual(requests.get(), 0)

            // Deleting the account is refused as long as its key cannot be removed.
            secrets.failingDelete = legacySlot
            let deleted = await store.deletePaygAccount(accountId: switched.accountId)
            XCTAssertFalse(deleted)
            let remaining = try await core.queryPaygAccounts().map(\.account.accountId)
            XCTAssertEqual(remaining, [switched.accountId])
            secrets.failingDelete = nil

            if failure == "save" { secrets.failingSave = manual.apiKeySlot }
            if failure == "delete" { secrets.failingDelete = legacySlot }
            let saved = await store.upsertPaygAccount(manual, apiKey: "sk-manual")
            XCTAssertEqual(saved, failure == "none", failure)
            let ids = try await core.queryPaygAccounts().map(\.account.accountId)
            // If the old key could not be removed, the accounts stay as they were.
            XCTAssertEqual(ids, [failure == "delete" ? switched.accountId : manual.accountId], failure)

            secrets.failingSave = nil
            secrets.failingDelete = nil
            let retried = await store.upsertPaygAccount(manual, apiKey: "sk-manual")
            XCTAssertTrue(retried)
            XCTAssertNil(try secrets.loadSecret(account: legacySlot), failure)
            XCTAssertEqual(try secrets.loadSecret(account: manual.apiKeySlot), "sk-manual")
        }
    }

    @MainActor
    func testScheduledQuotaResetNotificationsCodexLabelAndWidgetPaygSnapshot() async throws {
        // 1. Codex is never abbreviated as "CX" in widget/short labels.
        XCTAssertEqual(TokenVaneFormatters.providerShortCode("codex"), "Codex")
        XCTAssertEqual(TokenVaneFormatters.providerDisplayName("codex"), "Codex")

        // 2. Proactive planning filters, sorts chronologically, and caps at 48.
        let nowMs: Int64 = 1_763_265_600_000
        func makeSub(id: String, used: Double, resetsAt: Int64?, updatedAt: Int64 = nowMs) -> RemoteSubscriptionSnapshotDTO {
            RemoteSubscriptionSnapshotDTO(
                deviceId: "dev-\(id)",
                deviceDisplayName: "Desktop",
                planId: "plan-\(id)",
                windowId: "5h",
                providerId: "codex",
                planName: "ChatGPT Pro",
                windowLabel: "5h",
                usedPercent: used,
                resetsAtMs: resetsAt,
                source: "official_header",
                updatedAtMs: updatedAt
            )
        }

        let zeroUsage = makeSub(id: "zero", used: 0.0, resetsAt: nowMs + 600_000)
        let lightUsage = makeSub(id: "light", used: 2.0, resetsAt: nowMs + 900_000)
        let pastReset = makeSub(id: "past", used: 50.0, resetsAt: nowMs - 1_000)
        let nilReset = makeSub(id: "nil", used: 50.0, resetsAt: nil)
        let laterReset = makeSub(id: "later", used: 75.0, resetsAt: nowMs + 7_200_000)
        let soonerReset = makeSub(id: "sooner", used: 40.0, resetsAt: nowMs + 1_800_000)

        let planned = QuotaResetDetector.planScheduledNotifications(
            for: [zeroUsage, lightUsage, pastReset, nilReset, laterReset, soonerReset],
            nowMs: nowMs
        )
        XCTAssertEqual(planned.map(\.subscriptionId), [lightUsage.id, soonerReset.id, laterReset.id])
        XCTAssertEqual(
            planned.first?.id,
            QuotaResetDetector.scheduledNotificationIdentifier(subscriptionId: lightUsage.id)
        )

        // 3. QuotaResetNotifier schedules upcoming resets, avoids duplicate firing after reset time passes,
        //    and cancels scheduled notifications when disabled.
        let suiteName = "tokenvane.notify.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }

        final class NotifyCapture: @unchecked Sendable {
            private let lock = NSLock()
            var delivered: [[QuotaResetEvent]] = []
            var scheduled: [[PlannedResetNotification]] = []

            func appendDelivered(_ events: [QuotaResetEvent]) {
                lock.lock()
                delivered.append(events)
                lock.unlock()
            }

            func appendScheduled(_ items: [PlannedResetNotification]) {
                lock.lock()
                scheduled.append(items)
                lock.unlock()
            }
        }
        let capture = NotifyCapture()
        let notifier = QuotaResetNotifier(
            userDefaults: defaults,
            installCenterDelegate: false,
            customDeliver: { events in
                capture.appendDelivered(events)
            },
            customSchedule: { items in
                capture.appendScheduled(items)
                return true
            }
        )

        let activeSub = makeSub(id: "active", used: 65.0, resetsAt: nowMs + 3_600_000, updatedAt: nowMs)
        let firstEvents = await notifier.processSubscriptions([activeSub], nowMs: nowMs)
        XCTAssertTrue(firstEvents.isEmpty)
        XCTAssertEqual(capture.scheduled.last?.count, 1)
        XCTAssertEqual(capture.scheduled.last?.first?.resetsAtMs, nowMs + 3_600_000)

        // When the reset time arrives (even with slight jitter) and the desktop syncs 0%, the scheduled notification already fired -> no duplicate.
        let jitteredActive = makeSub(
            id: "active",
            used: 70.0,
            resetsAt: nowMs + 3_625_000,
            updatedAt: nowMs + 60_000
        )
        _ = await notifier.processSubscriptions([jitteredActive], nowMs: nowMs + 60_000)

        let afterScheduledReset = makeSub(
            id: "active",
            used: 0.0,
            resetsAt: nowMs + 21_600_000,
            updatedAt: nowMs + 3_605_000
        )
        let dupEvents = await notifier.processSubscriptions([afterScheduledReset], nowMs: nowMs + 3_605_000)
        XCTAssertTrue(dupEvents.isEmpty)
        XCTAssertTrue(capture.delivered.isEmpty)

        // Light usage (1.5% -> 0%) still triggers an immediate reset event when not scheduled.
        let failScheduleNotifier = QuotaResetNotifier(
            userDefaults: defaults,
            installCenterDelegate: false,
            customDeliver: { events in
                capture.appendDelivered(events)
            },
            customSchedule: { _ in
                false
            }
        )
        let lightBase = makeSub(id: "light-zero", used: 1.5, resetsAt: nowMs + 5_000_000, updatedAt: nowMs + 3_700_000)
        _ = await failScheduleNotifier.processSubscriptions([lightBase], nowMs: nowMs + 3_700_000)
        let lightZeroed = makeSub(id: "light-zero", used: 0.0, resetsAt: nil, updatedAt: nowMs + 5_010_000)
        let lightEvents = await failScheduleNotifier.processSubscriptions([lightZeroed], nowMs: nowMs + 5_010_000)
        XCTAssertEqual(lightEvents.count, 1)

        // Cycle rollover with immediate reuse (12% @ T -> 3% @ T+5h) fires without needing a 10% drop.
        let rolloverBase = makeSub(id: "rollover", used: 12.0, resetsAt: nowMs + 6_000_000, updatedAt: nowMs + 5_100_000)
        _ = await failScheduleNotifier.processSubscriptions([rolloverBase], nowMs: nowMs + 5_100_000)
        let rolloverNext = makeSub(id: "rollover", used: 3.0, resetsAt: nowMs + 24_000_000, updatedAt: nowMs + 6_060_000)
        let rolloverEvents = await failScheduleNotifier.processSubscriptions([rolloverNext], nowMs: nowMs + 6_060_000)
        XCTAssertEqual(rolloverEvents.count, 1)

        // Early bonus drop before scheduled reset still delivers an immediate notification.
        let deliveredBeforeBonus = capture.delivered.count
        let bonusBase = makeSub(id: "bonus", used: 80.0, resetsAt: nowMs + 10_800_000, updatedAt: nowMs + 7_000_000)
        _ = await notifier.processSubscriptions([bonusBase], nowMs: nowMs + 7_000_000)
        let bonusDrop = makeSub(id: "bonus", used: 25.0, resetsAt: nowMs + 10_800_000, updatedAt: nowMs + 7_100_000)
        let bonusEvents = await notifier.processSubscriptions([bonusDrop], nowMs: nowMs + 7_100_000)
        XCTAssertEqual(bonusEvents.count, 1)
        XCTAssertEqual(capture.delivered.count, deliveredBeforeBonus + 1)

        // Disabling notifications clears scheduled notifications.
        notifier.notificationsEnabled = false
        await notifier.cancelAllScheduledNotifications()
        XCTAssertEqual(capture.scheduled.last, [])

        // 4. Backward-compatible WidgetDashboardSnapshot decoding without payg_accounts & preservation across rollover.
        let legacyJSON = """
        {
          "schema_version": 1,
          "generated_at_ms": \(nowMs),
          "day_key": "2026-11-16",
          "currency": "USD",
          "usd_to_cny_rate": "7.25",
          "today_tokens": 1000,
          "today_cost_micro_usd": 5000,
          "today_requests": 2,
          "month_tokens": 5000,
          "month_cost_micro_usd": 25000,
          "active_device_count": 1,
          "latest_output_tps": 50.0,
          "last_sync_at_ms": \(nowMs),
          "top_providers": [],
          "primary_quotas": []
        }
        """
        let decodedLegacy = try JSONDecoder().decode(WidgetDashboardSnapshot.self, from: Data(legacyJSON.utf8))
        XCTAssertTrue(decodedLegacy.paygAccounts.isEmpty)

        let snapWithPayg = WidgetDashboardSnapshot(
            generatedAtMs: nowMs,
            dayKey: "2026-11-16",
            currency: "USD",
            usdToCnyRate: "7.25",
            todayTokens: 1000,
            todayCostMicroUsd: 5000,
            todayRequests: 2,
            monthTokens: 5000,
            monthCostMicroUsd: 25000,
            activeDeviceCount: 1,
            latestOutputTps: 50.0,
            lastSyncAtMs: nowMs,
            topProviders: [],
            primaryQuotas: [],
            paygAccounts: [
                WidgetPaygItem(
                    deviceId: "ws",
                    deviceDisplayName: "Workstation",
                    accountId: "auto_deepseek_harness",
                    providerId: "deepseek_harness",
                    accountName: "DeepSeek",
                    enabled: true,
                    currency: "CNY",
                    totalBalanceMicro: 42_000_000,
                    remainingManualBalanceMicroUsd: nil,
                    todayCostMicroUsd: 100_000,
                    monthCostMicroUsd: 800_000
                )
            ]
        )
        let rolledOver = snapWithPayg.effectiveForDisplay(at: Date(timeIntervalSince1970: Double(nowMs) / 1000.0 + 86_400))
        XCTAssertEqual(rolledOver.paygAccounts.count, 1)
        XCTAssertEqual(rolledOver.paygAccounts.first?.totalBalanceMicro, 42_000_000)
    }

    @MainActor
    func testIdleQuotaNewCycleCanonicalModelIngestAndEpochZeroNormalization() async throws {
        // 1. formatCountdown treats nil and <= 0 as "新周期", past positive as "即将重置", and future as countdown.
        let wholeSec = floor(Date().timeIntervalSince1970)
        let now = Date(timeIntervalSince1970: wholeSec)
        let nowMs = Int64(wholeSec) * 1000
        let newCycleLabel = L10n.tr("quota.new_cycle", default: "新周期")
        let resettingSoonLabel = L10n.tr("quota.resetting_soon", default: "即将重置")
        XCTAssertEqual(TokenVaneFormatters.formatCountdown(untilMs: nil, now: now), newCycleLabel)
        XCTAssertEqual(TokenVaneFormatters.formatCountdown(untilMs: 0, now: now), newCycleLabel)
        XCTAssertEqual(TokenVaneFormatters.formatCountdown(untilMs: -500, now: now), newCycleLabel)
        XCTAssertEqual(TokenVaneFormatters.formatCountdown(untilMs: nowMs - 1_000, now: now), resettingSoonLabel)
        XCTAssertEqual(TokenVaneFormatters.formatCountdown(untilMs: nowMs + 3_720_000, now: now), "1h 02m")

        // 2. WidgetDashboardSnapshot.effectiveForDisplay preserves usedPercent for epoch-0 resetsAtMs while clearing resetsAtMs to nil,
        //    and zeroes usedPercent for elapsed positive resetsAtMs.
        let snap = WidgetDashboardSnapshot(
            generatedAtMs: nowMs,
            dayKey: TokenVaneFormatters.formatDayKey(now),
            currency: "USD",
            usdToCnyRate: "7.25",
            todayTokens: 1_000,
            todayCostMicroUsd: 5_000,
            todayRequests: 1,
            monthTokens: 1_000,
            monthCostMicroUsd: 5_000,
            activeDeviceCount: 1,
            latestOutputTps: nil,
            lastSyncAtMs: nowMs,
            topProviders: [],
            primaryQuotas: [
                WidgetQuotaWindowItem(
                    deviceId: "ws",
                    deviceDisplayName: "Workstation",
                    planId: "auto_antigravity",
                    providerId: "antigravity",
                    planName: "Google AI Ultra",
                    windowId: "3p-5h",
                    windowLabel: "3P · 5h",
                    usedPercent: 12.0,
                    resetsAtMs: 0,
                    updatedAtMs: nowMs
                ),
                WidgetQuotaWindowItem(
                    deviceId: "ws",
                    deviceDisplayName: "Workstation",
                    planId: "claude_pro",
                    providerId: "claude_code",
                    planName: "Claude Pro",
                    windowId: "5h",
                    windowLabel: "5h",
                    usedPercent: 80.0,
                    resetsAtMs: nowMs - 60_000,
                    updatedAtMs: nowMs
                )
            ]
        )
        let displayed = snap.effectiveForDisplay(at: now)
        XCTAssertEqual(displayed.primaryQuotas.count, 2)
        XCTAssertEqual(displayed.primaryQuotas[0].usedPercent, 12.0, accuracy: 0.001)
        XCTAssertNil(displayed.primaryQuotas[0].resetsAtMs)
        XCTAssertEqual(displayed.primaryQuotas[1].usedPercent, 0.0, accuracy: 0.001)
        XCTAssertNil(displayed.primaryQuotas[1].resetsAtMs)

        // 3. LiveActivityManager.computeStaleDate treats epoch-0 as nil (30 min window).
        let staleZero = LiveActivityManager.computeStaleDate(resetsAtMs: 0, now: now)
        XCTAssertEqual(staleZero.timeIntervalSince(now), 1800, accuracy: 1.0)

        // 4. CoreClientActor merges canonical model spellings and normalizes resets_at_ms: 0 to nil.
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("parity-050.sqlite").path,
            localDeviceName: "iPhone-Parity",
            snapshotURL: tempDir.appendingPathComponent("widget.json")
        )
        let hourMs: Int64 = 3_600_000
        let bucket = (nowMs / hourMs) * hourMs
        let pullObj: [String: Any] = [
            "ok": true,
            "server_seq_ms": 100,
            "next_since_ms": 101,
            "has_more": false,
            "items": [
                [
                    "mode": "plaintext",
                    "seq_ms": 100,
                    "device_id": "legacy-ws",
                    "envelope": [
                        "schema_version": 1,
                        "device_id": "legacy-ws",
                        "device_display_name": "Legacy-WS",
                        "generated_at_ms": nowMs,
                        "since_watermark_ms": 0,
                        "hourly_deltas": [
                            [
                                "provider_id": "antigravity",
                                "model_id": "Gemini 4 Neon (XHigh)",
                                "bucket_start_ms": bucket,
                                "request_count": 2,
                                "observable_step_count": 0,
                                "input_tokens": 1_000,
                                "output_tokens": 200,
                                "cache_read_tokens": 0,
                                "cache_write_tokens": 0,
                                "reasoning_tokens": 0,
                                "estimated_cost_micro_usd": 10_000,
                                "cache_saved_micro_usd": 0,
                                "total_duration_ms": 2_000,
                                "tps_sample_count": 2,
                                "tps_sum": 100.0,
                                "max_output_tps": 55.0,
                                "updated_at_ms": nowMs
                            ],
                            [
                                "provider_id": "antigravity",
                                "model_id": "gemini-4-neon-xhigh",
                                "bucket_start_ms": bucket,
                                "request_count": 3,
                                "observable_step_count": 0,
                                "input_tokens": 2_000,
                                "output_tokens": 400,
                                "cache_read_tokens": 0,
                                "cache_write_tokens": 0,
                                "reasoning_tokens": 0,
                                "estimated_cost_micro_usd": 20_000,
                                "cache_saved_micro_usd": 0,
                                "total_duration_ms": 3_000,
                                "tps_sample_count": 3,
                                "tps_sum": 180.0,
                                "max_output_tps": 72.0,
                                "updated_at_ms": nowMs
                            ]
                        ],
                        "subscription_snapshots": [
                            [
                                "plan_id": "auto_antigravity",
                                "provider_id": "antigravity",
                                "plan_name": "Google AI Ultra",
                                "window_id": "3p-5h",
                                "window_label": "3P · 5h",
                                "used_percent": 0.0,
                                "resets_at_ms": 0,
                                "source": "official_cli"
                            ]
                        ]
                    ]
                ]
            ]
        ]
        let pullData = try JSONSerialization.data(withJSONObject: pullObj)
        let pullJSON = String(data: pullData, encoding: .utf8)!
        _ = try await actor.ingestPullResponse(bodyJSON: pullJSON, e2eePassphrase: nil)

        let boot = try await actor.getBootstrap()
        XCTAssertEqual(boot.remoteSubscriptions.count, 1)
        XCTAssertNil(boot.remoteSubscriptions.first?.resetsAtMs)

        let modelsReport = try await actor.queryModelsPricing(
            filter: AnalyticsFilterDTO(startMs: bucket - hourMs, endMs: nowMs + hourMs)
        )
        XCTAssertEqual(modelsReport.rows.count, 1)
        XCTAssertEqual(modelsReport.rows.first?.modelId, "gemini-4-neon")
        XCTAssertEqual(modelsReport.rows.first?.requests, 5)

        let widgetSnap = try await actor.refreshWidgetSnapshot(reloadTimelines: false)
        XCTAssertEqual(widgetSnap.primaryQuotas.count, 1)
        XCTAssertNil(widgetSnap.primaryQuotas.first?.resetsAtMs)
    }

    /// Two computers signed in to one Claude account: one row, the freshest reading, one reset alert.
    func testDevicesOnTheSameAccountShareOneQuotaRow() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("merged.sqlite").path,
            localDeviceName: "iPhone",
            snapshotURL: tempDir.appendingPathComponent("widget.json")
        )
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let resetsAtMs = nowMs + 86_400_000
        func item(device: String, account: String, used: Double, observedAgoMs: Int64) -> [String: Any] {
            [
                "mode": "plaintext",
                "seq_ms": nowMs,
                "device_id": device,
                "envelope": [
                    "schema_version": 1,
                    "device_id": device,
                    "device_display_name": device.uppercased(),
                    "generated_at_ms": nowMs,
                    "since_watermark_ms": 0,
                    "hourly_deltas": [[String: Any]](),
                    "subscription_snapshots": [[
                        "plan_id": "auto_claude_code",
                        "provider_id": "claude_code",
                        "plan_name": "Claude Max",
                        "window_id": "7d",
                        "window_label": "7d",
                        "used_percent": used,
                        "resets_at_ms": resetsAtMs,
                        "source": "official_cli",
                        "account_key": account,
                        "observed_at_ms": nowMs - observedAgoMs
                    ]]
                ] as [String: Any]
            ]
        }
        let pull: [String: Any] = [
            "ok": true, "server_seq_ms": nowMs, "next_since_ms": nowMs, "has_more": false,
            "items": [
                item(device: "mac", account: "v1:home", used: 30, observedAgoMs: 3_600_000),
                item(device: "pc", account: "v1:home", used: 72, observedAgoMs: 60_000),
                item(device: "work", account: "v1:work", used: 10, observedAgoMs: 0)
            ]
        ]
        let body = String(data: try JSONSerialization.data(withJSONObject: pull), encoding: .utf8)!
        _ = try await actor.ingestPullResponse(bodyJSON: body, e2eePassphrase: nil)

        let boot = try await actor.getBootstrap()
        XCTAssertEqual(boot.remoteSubscriptions.count, 3)
        XCTAssertEqual(boot.mergedSubscriptions.count, 2)
        let shared = try XCTUnwrap(boot.mergedSubscriptions.first { $0.usedPercent == 72 })
        XCTAssertEqual(shared.deviceDisplayName, "MAC + PC")

        // A Live Activity pinned on either computer still follows the merged row.
        for device in ["mac", "pc"] {
            let pin = QuotaLineage(rowId: "\(device)::auto_claude_code::7d")
            XCTAssertEqual(pin.successor(in: boot.mergedSubscriptions)?.id, shared.id)
        }

        let alerts = QuotaResetDetector.planScheduledNotifications(for: boot.mergedSubscriptions, nowMs: nowMs)
        XCTAssertEqual(alerts.count, 2)

        let widget = try await actor.refreshWidgetSnapshot(reloadTimelines: false)
        XCTAssertEqual(widget.primaryQuotas.map(\.usedPercent), [72, 10])

        // Codex Credits on two computers sharing a Codex weekly cycle merge into one account row too.
        func codexItem(device: String, used: Double, resetMs: Int64, creditsMicro: Int64, fetchedAgoMs: Int64) -> [String: Any] {
            [
                "mode": "plaintext",
                "seq_ms": nowMs + 10_000,
                "device_id": device,
                "envelope": [
                    "schema_version": 1,
                    "device_id": device,
                    "device_display_name": device.uppercased(),
                    "generated_at_ms": nowMs + 10_000,
                    "since_watermark_ms": 0,
                    "hourly_deltas": [[String: Any]](),
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex",
                        "provider_id": "codex",
                        "plan_name": "ChatGPT Pro / Codex",
                        "window_id": "7d",
                        "window_label": "7d",
                        "used_percent": used,
                        "resets_at_ms": resetMs,
                        "source": "official_log_snapshot",
                        "observed_at_ms": nowMs - fetchedAgoMs
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex",
                        "provider_id": "codex",
                        "account_name": "Codex Credits",
                        "enabled": true,
                        "currency": "CREDITS",
                        "total_balance_micro": creditsMicro,
                        "today_cost_micro_usd": 0,
                        "month_cost_micro_usd": 0,
                        "fetched_at_ms": nowMs - fetchedAgoMs,
                        "updated_at_ms": nowMs
                    ]]
                ] as [String: Any]
            ]
        }
        let sharedCodexReset = (resetsAtMs / 3_600_000) * 3_600_000 + 1_051_000
        let otherCodexReset = sharedCodexReset + 86_400_000
        let codexPull: [String: Any] = [
            "ok": true, "server_seq_ms": nowMs + 10_000, "next_since_ms": nowMs + 10_000, "has_more": false,
            "items": [
                codexItem(device: "mac", used: 35, resetMs: sharedCodexReset, creditsMicro: 766_760_000, fetchedAgoMs: 3_600_000),
                codexItem(device: "pc", used: 48, resetMs: sharedCodexReset + 1_000, creditsMicro: 710_250_000, fetchedAgoMs: 60_000),
                codexItem(device: "work", used: 12, resetMs: otherCodexReset, creditsMicro: 500_000_000, fetchedAgoMs: 30_000)
            ]
        ]
        let codexBody = String(data: try JSONSerialization.data(withJSONObject: codexPull), encoding: .utf8)!
        _ = try await actor.ingestPullResponse(bodyJSON: codexBody, e2eePassphrase: nil)

        let codexBoot = try await actor.getBootstrap()
        XCTAssertEqual(codexBoot.remotePaygAccounts.count, 3)
        XCTAssertEqual(codexBoot.mergedPaygAccounts.count, 2)
        let mergedCredits = try XCTUnwrap(codexBoot.mergedPaygAccounts.first { $0.deviceDisplayName == "MAC + PC" })
        XCTAssertEqual(mergedCredits.totalBalanceMicro, 710_250_000)
        XCTAssertEqual(mergedCredits.memberIds, ["mac::auto_codex", "pc::auto_codex"])
        let mergedCycle = try XCTUnwrap(mergedCredits.cycleResetMs)
        XCTAssertLessThanOrEqual(abs(mergedCycle - sharedCodexReset), 5_000)
        let macBeforeSwitch = try XCTUnwrap(codexBoot.remotePaygAccounts.first { $0.id == "mac::auto_codex" })
        XCTAssertEqual(macBeforeSwitch.cycleResetMs, mergedCycle)

        let codexWidget = try await actor.refreshWidgetSnapshot(reloadTimelines: false)
        XCTAssertEqual(codexWidget.paygAccounts.count, 2)
        XCTAssertTrue(codexWidget.paygAccounts.contains { $0.deviceDisplayName == "MAC + PC" && $0.totalBalanceMicro == 710_250_000 })

        // Anchor shift & key-switch resolution:
        // 1) An open detail from `pc::auto_codex` before `mac` joined resolves to the merged `mac::auto_codex` row.
        let pcBeforeJoin = try XCTUnwrap(codexBoot.remotePaygAccounts.first { $0.id == "pc::auto_codex" })
        let resolvedJoined = try XCTUnwrap(codexBoot.resolveRemotePaygDetail(pcBeforeJoin, selectedDeviceId: nil))
        XCTAssertEqual(resolvedJoined.id, "mac::auto_codex")
        XCTAssertEqual(resolvedJoined.deviceDisplayName, "MAC + PC")

        // 2) Filtering to `mac` resolves BOTH the merged row AND a raw sibling row (`pcBeforeJoin`)
        //    back to `mac`'s device-scoped reading (766.76 Credits), while unrelated `work` returns `nil`.
        let resolvedMacOnly = try XCTUnwrap(codexBoot.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: "mac"))
        XCTAssertEqual(resolvedMacOnly.id, "mac::auto_codex")
        XCTAssertEqual(resolvedMacOnly.totalBalanceMicro, 766_760_000)
        let resolvedMacFromRawPc = try XCTUnwrap(codexBoot.resolveRemotePaygDetail(pcBeforeJoin, selectedDeviceId: "mac"))
        XCTAssertEqual(resolvedMacFromRawPc.id, "mac::auto_codex")
        XCTAssertEqual(resolvedMacFromRawPc.totalBalanceMicro, 766_760_000)
        XCTAssertNil(codexBoot.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: "work"))
        XCTAssertNil(codexBoot.resolveRemotePaygDetail(pcBeforeJoin, selectedDeviceId: "work"))

        // 2b) If Codex anchor `mac` switches to a conflicting still-running cycle (`otherCodexReset`) while `pc`
        //     stays on `sharedCodexReset`, an open detail on `mergedCredits` follows `pc`'s proven X cycle (710.25)
        //     in all-devices scope and returns `nil` under `mac` scope (while natural consecutive rollover succeeds!).
        let distinctMacReset = otherCodexReset + 86_400_000
        let codexAnchorSwitchPull: [String: Any] = [
            "ok": true, "server_seq_ms": nowMs + 12_000, "next_since_ms": nowMs + 12_000, "has_more": false,
            "items": [
                codexItem(device: "mac", used: 14, resetMs: distinctMacReset, creditsMicro: 120_000_000, fetchedAgoMs: 1_000)
            ]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: codexAnchorSwitchPull), encoding: .utf8)!,
            e2eePassphrase: nil
        )
        let codexBootSwitched = try await actor.getBootstrap()
        let resolvedCodexAfterMacSwitch = try XCTUnwrap(codexBootSwitched.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: nil))
        XCTAssertEqual(resolvedCodexAfterMacSwitch.id, "pc::auto_codex")
        XCTAssertEqual(resolvedCodexAfterMacSwitch.totalBalanceMicro, 710_250_000)
        XCTAssertNil(codexBootSwitched.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: "mac"))
        XCTAssertNil(codexBootSwitched.resolveRemotePaygDetail(macBeforeSwitch, selectedDeviceId: "mac"))
        XCTAssertNil(codexBootSwitched.resolveRemotePaygDetail(macBeforeSwitch, selectedDeviceId: nil))
        // Tapping the newly switched singleton Mac `120` row (`cycleResetMs = distinctMacReset`,
        // `invalidatedCycleResetMs = sharedCodexReset`) must open and resolve cleanly in both scopes:
        let newMacMergedY = try XCTUnwrap(codexBootSwitched.mergedPaygAccounts.first { $0.id == "mac::auto_codex" })
        let newMacRawY = try XCTUnwrap(codexBootSwitched.remotePaygAccounts.first { $0.id == "mac::auto_codex" })
        XCTAssertEqual(newMacMergedY.cycleResetMs, distinctMacReset)
        XCTAssertEqual(newMacMergedY.invalidatedCycleResetMs, sharedCodexReset)
        XCTAssertEqual(newMacRawY.invalidatedCycleResetMs, sharedCodexReset)
        let resolvedNewMacAll = try XCTUnwrap(codexBootSwitched.resolveRemotePaygDetail(newMacMergedY, selectedDeviceId: nil))
        XCTAssertEqual(resolvedNewMacAll.id, "mac::auto_codex")
        XCTAssertEqual(resolvedNewMacAll.totalBalanceMicro, 120_000_000)
        let resolvedNewMacScope = try XCTUnwrap(codexBootSwitched.resolveRemotePaygDetail(newMacMergedY, selectedDeviceId: "mac"))
        XCTAssertEqual(resolvedNewMacScope.id, "mac::auto_codex")
        XCTAssertEqual(resolvedNewMacScope.totalBalanceMicro, 120_000_000)
        let resolvedNewMacRawScope = try XCTUnwrap(codexBootSwitched.resolveRemotePaygDetail(newMacRawY, selectedDeviceId: "mac"))
        XCTAssertEqual(resolvedNewMacRawScope.totalBalanceMicro, 120_000_000)
        XCTAssertNil(codexBootSwitched.resolveRemotePaygDetail(newMacMergedY, selectedDeviceId: "pc"))

        // 2c) Untouched `0%` moving `now + 7d` placeholders must NEVER be exported as `cycleResetMs` on
        //     either bootstrap list (so refreshing an open 0% 120-Credits detail 60s later keeps it open),
        //     while a true active-to-zero switch (`mac` moving from active `sharedCodexReset` to `0%`) still fails closed!
        let soloZeroT0 = nowMs + 13_000
        let soloZeroPull1: [String: Any] = [
            "ok": true, "server_seq_ms": soloZeroT0, "next_since_ms": soloZeroT0, "has_more": false,
            "items": [
                ["mode": "plaintext", "seq_ms": soloZeroT0, "device_id": "solo", "envelope": [
                    "schema_version": 1, "device_id": "solo", "device_display_name": "SOLO",
                    "generated_at_ms": soloZeroT0, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                        "window_id": "7d", "window_label": "7d", "used_percent": 0,
                        "resets_at_ms": soloZeroT0 + 7 * 86_400_000, "source": "official_log_snapshot",
                        "monthly_fee_micro_usd": 0, "observed_at_ms": soloZeroT0
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": soloZeroT0, "updated_at_ms": soloZeroT0
                    ]]
                ]],
                // Also test `mac` moving to `0%` moving placeholder (true active-to-zero switch from `mergedCredits`):
                ["mode": "plaintext", "seq_ms": soloZeroT0, "device_id": "mac", "envelope": [
                    "schema_version": 1, "device_id": "mac", "device_display_name": "MAC",
                    "generated_at_ms": soloZeroT0, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                        "window_id": "7d", "window_label": "7d", "used_percent": 0,
                        "resets_at_ms": soloZeroT0 + 7 * 86_400_000, "source": "official_log_snapshot",
                        "monthly_fee_micro_usd": 0, "observed_at_ms": soloZeroT0
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": soloZeroT0, "updated_at_ms": soloZeroT0
                    ]]
                ]]
            ]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: soloZeroPull1), encoding: .utf8)!,
            e2eePassphrase: nil
        )
        let bootZero1 = try await actor.getBootstrap()
        let soloMerged1 = try XCTUnwrap(bootZero1.mergedPaygAccounts.first { $0.id == "solo::auto_codex" })
        let soloRaw1 = try XCTUnwrap(bootZero1.remotePaygAccounts.first { $0.id == "solo::auto_codex" })
        XCTAssertNil(soloMerged1.cycleResetMs)
        XCTAssertNil(soloRaw1.cycleResetMs)
        // True active-to-zero switch on `mac` still fails closed under `"mac"` scope and prefers `pc` in all-devices scope:
        XCTAssertNil(bootZero1.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: "mac"))
        let resolvedAfterMacZero = try XCTUnwrap(bootZero1.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: nil))
        XCTAssertEqual(resolvedAfterMacZero.id, "pc::auto_codex")

        // Refresh `solo` 60s later with moving `0%` `now + 60s + 7d` placeholder: open detail remains available!
        let soloZeroT1 = soloZeroT0 + 60_000
        let soloZeroPull2: [String: Any] = [
            "ok": true, "server_seq_ms": soloZeroT1, "next_since_ms": soloZeroT1, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": soloZeroT1, "device_id": "solo", "envelope": [
                "schema_version": 1, "device_id": "solo", "device_display_name": "SOLO",
                "generated_at_ms": soloZeroT1, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 0,
                    "resets_at_ms": soloZeroT1 + 7 * 86_400_000, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": soloZeroT1
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": soloZeroT0, "updated_at_ms": soloZeroT1
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: soloZeroPull2), encoding: .utf8)!,
            e2eePassphrase: nil
        )
        let bootZero2 = try await actor.getBootstrap()
        let resolvedSoloMerged = try XCTUnwrap(bootZero2.resolveRemotePaygDetail(soloMerged1, selectedDeviceId: nil))
        XCTAssertEqual(resolvedSoloMerged.totalBalanceMicro, 120_000_000)
        XCTAssertNil(resolvedSoloMerged.cycleResetMs)
        let resolvedSoloRaw = try XCTUnwrap(bootZero2.resolveRemotePaygDetail(soloRaw1, selectedDeviceId: "solo"))
        XCTAssertEqual(resolvedSoloRaw.totalBalanceMicro, 120_000_000)
        XCTAssertNil(resolvedSoloRaw.cycleResetMs)

        // 2d) After `sharedCodexReset` later expires, re-uploading `mac`'s unchanged mid-cycle `0%` Y observations
        //     with a fresh `generated_at_ms` (`reuploadAfterExpiry > sharedCodexReset`) must NOT reopen `mac`'s
        //     switched Y row under `mergedCredits`!
        let reuploadAfterExpiry = sharedCodexReset + 120_000
        let macPostExpiryReuploadPull: [String: Any] = [
            "ok": true, "server_seq_ms": reuploadAfterExpiry, "next_since_ms": reuploadAfterExpiry, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": reuploadAfterExpiry, "device_id": "mac", "envelope": [
                "schema_version": 1, "device_id": "mac", "device_display_name": "MAC",
                "generated_at_ms": reuploadAfterExpiry, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 0,
                    "resets_at_ms": soloZeroT0 + 7 * 86_400_000, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": soloZeroT0
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": soloZeroT0, "updated_at_ms": soloZeroT0
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: macPostExpiryReuploadPull), encoding: .utf8)!,
            e2eePassphrase: nil
        )
        let bootAfterMacReupload = try await actor.getBootstrap()
        let macSplitGroup = try XCTUnwrap(bootAfterMacReupload.mergedPaygAccounts.first { $0.id == "mac::auto_codex" })
        XCTAssertEqual(macSplitGroup.invalidatedCycleResetMs, distinctMacReset)
        XCTAssertNil(bootAfterMacReupload.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: "mac"))
        let resolvedAllAfterMacReupload = try XCTUnwrap(bootAfterMacReupload.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: nil))
        XCTAssertEqual(resolvedAllAfterMacReupload.id, "pc::auto_codex")
        XCTAssertEqual(resolvedAllAfterMacReupload.totalBalanceMicro, 710_250_000)

        // 2e) When a merged weekly X cycle (`shortReset`) vanishes mid-cycle on `smac` leaving ONLY a `5h`
        //     window with a positive future `5h` reset + untagged `Y = 120`, and `smac` refreshes `Y = 119`
        //     after `shortReset` expires (still `5h`-only), `invalidatedCycleResetMs` persists `shortReset`
        //     so `openShortX` stays closed under `"smac"` scope and resolves to `"spc"` in all-devices scope!
        let candidateShortReset = nowMs + 90_000
        let shortRem = candidateShortReset % 3_600_000
        let shortReset = (shortRem <= 10_000 || shortRem >= 3_590_000) ? (candidateShortReset + 23_000) : candidateShortReset
        let shortT0 = shortReset - 80_000
        let shortSwitchT1 = shortReset - 25_000
        let shortPostExpT2 = shortReset + 30_000
        let shortLinkPull: [String: Any] = [
            "ok": true, "server_seq_ms": shortT0, "next_since_ms": shortT0, "has_more": false,
            "items": [
                ["mode": "plaintext", "seq_ms": shortT0, "device_id": "smac", "envelope": [
                    "schema_version": 1, "device_id": "smac", "device_display_name": "SMAC",
                    "generated_at_ms": shortT0, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [
                        ["plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                         "window_id": "5h", "window_label": "5h", "used_percent": 10,
                         "resets_at_ms": shortT0 + 4 * 3_600_000, "source": "official_log_snapshot",
                         "monthly_fee_micro_usd": 0, "observed_at_ms": shortT0],
                        ["plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                         "window_id": "7d", "window_label": "7d", "used_percent": 40,
                         "resets_at_ms": shortReset, "source": "official_log_snapshot",
                         "monthly_fee_micro_usd": 0, "observed_at_ms": shortT0]
                    ],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 766_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": shortT0, "updated_at_ms": shortT0
                    ]]
                ]],
                ["mode": "plaintext", "seq_ms": shortT0, "device_id": "spc", "envelope": [
                    "schema_version": 1, "device_id": "spc", "device_display_name": "SPC",
                    "generated_at_ms": shortT0, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [
                        ["plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                         "window_id": "5h", "window_label": "5h", "used_percent": 12,
                         "resets_at_ms": shortT0 + 4 * 3_600_000, "source": "official_log_snapshot",
                         "monthly_fee_micro_usd": 0, "observed_at_ms": shortT0],
                        ["plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                         "window_id": "7d", "window_label": "7d", "used_percent": 40,
                         "resets_at_ms": shortReset, "source": "official_log_snapshot",
                         "monthly_fee_micro_usd": 0, "observed_at_ms": shortT0]
                    ],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 766_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": shortT0, "updated_at_ms": shortT0
                    ]]
                ]]
            ]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: shortLinkPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: shortT0
        )
        let shortBoot0 = try await actor.getBootstrap(nowMs: shortT0)
        let openShortX = try XCTUnwrap(shortBoot0.mergedPaygAccounts.first { $0.deviceDisplayName == "SMAC + SPC" })
        XCTAssertEqual(openShortX.cycleResetMs, shortReset)

        // Step 1 (`shortSwitchT1 < shortReset`): `smac` sends `5h`-only + untagged `Y = 120`.
        let smac5hSwitchPull: [String: Any] = [
            "ok": true, "server_seq_ms": shortSwitchT1, "next_since_ms": shortSwitchT1, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": shortSwitchT1, "device_id": "smac", "envelope": [
                "schema_version": 1, "device_id": "smac", "device_display_name": "SMAC",
                "generated_at_ms": shortSwitchT1, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "5h", "window_label": "5h", "used_percent": 3,
                    "resets_at_ms": shortSwitchT1 + 5 * 3_600_000, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": shortSwitchT1
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": shortSwitchT1, "updated_at_ms": shortSwitchT1
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: smac5hSwitchPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: shortSwitchT1
        )
        let shortBoot1 = try await actor.getBootstrap(nowMs: shortSwitchT1)
        let smacSplit1 = try XCTUnwrap(shortBoot1.mergedPaygAccounts.first { $0.id == "smac::auto_codex" })
        XCTAssertEqual(smacSplit1.invalidatedCycleResetMs, shortReset)
        XCTAssertNil(shortBoot1.resolveRemotePaygDetail(openShortX, selectedDeviceId: "smac"))

        // Step 2 (`shortPostExpT2 > shortReset`): `smac` refreshes `Y = 119` after `shortReset` expired, still `5h`-only!
        let smac5hRefreshPostExpPull: [String: Any] = [
            "ok": true, "server_seq_ms": shortPostExpT2, "next_since_ms": shortPostExpT2, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": shortPostExpT2, "device_id": "smac", "envelope": [
                "schema_version": 1, "device_id": "smac", "device_display_name": "SMAC",
                "generated_at_ms": shortPostExpT2, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "5h", "window_label": "5h", "used_percent": 4,
                    "resets_at_ms": shortPostExpT2 + 5 * 3_600_000, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": shortPostExpT2
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 119_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": shortPostExpT2, "updated_at_ms": shortPostExpT2
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: smac5hRefreshPostExpPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: shortPostExpT2
        )
        let shortBoot2 = try await actor.getBootstrap(nowMs: shortPostExpT2)
        let smacSplit2 = try XCTUnwrap(shortBoot2.mergedPaygAccounts.first { $0.id == "smac::auto_codex" })
        XCTAssertEqual(smacSplit2.fetchedAtMs, shortPostExpT2)
        XCTAssertEqual(smacSplit2.invalidatedCycleResetMs, shortReset)
        XCTAssertNil(shortBoot2.resolveRemotePaygDetail(openShortX, selectedDeviceId: "smac"))
        let resolvedShortAll = try XCTUnwrap(shortBoot2.resolveRemotePaygDetail(openShortX, selectedDeviceId: nil))
        XCTAssertEqual(resolvedShortAll.id, "spc::auto_codex")
        XCTAssertEqual(resolvedShortAll.totalBalanceMicro, 766_000_000)

        // 2f) Open W detail (`wmac` + `wpc` at `wT0`, `wReset = wT0 + 90s`), `wmac` naturally rolls to X
        //     at `wT0 + 120s` (760), then switches mid-cycle to Y at `wT0 + 240s` (120) while `wpc` stays idle on W (766).
        //     Open W detail must resolve to `wpc` (766) in all-devices scope and `nil` under `"wmac"`,
        //     while a fresh tap on `wmac`'s new Y row must resolve to `120` in both scopes!
        let wBase = nowMs + 14 * 86_400_000
        let wCandReset = wBase + 90_000
        let wRem = wCandReset % 3_600_000
        let wReset = (wRem <= 15_000 || wRem >= 3_585_000) ? (wCandReset + 37_000) : wCandReset
        let wT0 = wReset - 90_000
        let wRollT1 = wT0 + 120_000
        let wRollResetX = wRollT1 + 7 * 86_400_000
        let wSwitchT2 = wT0 + 240_000
        let wSwitchCandY = wSwitchT2 + 7 * 86_400_000
        let wSwitchRemY = wSwitchCandY % 3_600_000
        let wSwitchResetY = (wSwitchRemY <= 15_000 || wSwitchRemY >= 3_585_000) ? (wSwitchCandY + 37_000) : wSwitchCandY

        let wLinkPull: [String: Any] = [
            "ok": true, "server_seq_ms": wT0, "next_since_ms": wT0, "has_more": false,
            "items": [
                ["mode": "plaintext", "seq_ms": wT0, "device_id": "wmac", "envelope": [
                    "schema_version": 1, "device_id": "wmac", "device_display_name": "WMAC",
                    "generated_at_ms": wT0, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                        "window_id": "7d", "window_label": "7d", "used_percent": 40,
                        "resets_at_ms": wReset, "source": "official_log_snapshot",
                        "monthly_fee_micro_usd": 0, "observed_at_ms": wT0
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 766_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": wT0, "updated_at_ms": wT0, "cycle_reset_ms": wReset
                    ]]
                ]],
                ["mode": "plaintext", "seq_ms": wT0, "device_id": "wpc", "envelope": [
                    "schema_version": 1, "device_id": "wpc", "device_display_name": "WPC",
                    "generated_at_ms": wT0, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                        "window_id": "7d", "window_label": "7d", "used_percent": 40,
                        "resets_at_ms": wReset, "source": "official_log_snapshot",
                        "monthly_fee_micro_usd": 0, "observed_at_ms": wT0
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 766_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": wT0, "updated_at_ms": wT0, "cycle_reset_ms": wReset
                    ]]
                ]]
            ]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: wLinkPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: wT0
        )
        let wBoot0 = try await actor.getBootstrap(nowMs: wT0)
        let openW = try XCTUnwrap(wBoot0.mergedPaygAccounts.first { $0.deviceDisplayName == "WMAC + WPC" })

        let wRollPull: [String: Any] = [
            "ok": true, "server_seq_ms": wRollT1, "next_since_ms": wRollT1, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": wRollT1, "device_id": "wmac", "envelope": [
                "schema_version": 1, "device_id": "wmac", "device_display_name": "WMAC",
                "generated_at_ms": wRollT1, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 2,
                    "resets_at_ms": wRollResetX, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": wRollT1
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 760_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": wRollT1, "updated_at_ms": wRollT1, "cycle_reset_ms": wRollResetX
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: wRollPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: wRollT1
        )
        let wBoot1 = try await actor.getBootstrap(nowMs: wRollT1)
        let resolvedOpenWAfterRoll = try XCTUnwrap(wBoot1.resolveRemotePaygDetail(openW, selectedDeviceId: nil))
        XCTAssertEqual(resolvedOpenWAfterRoll.totalBalanceMicro, 760_000_000)

        let wSwitchPull: [String: Any] = [
            "ok": true, "server_seq_ms": wSwitchT2, "next_since_ms": wSwitchT2, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": wSwitchT2, "device_id": "wmac", "envelope": [
                "schema_version": 1, "device_id": "wmac", "device_display_name": "WMAC",
                "generated_at_ms": wSwitchT2, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 1,
                    "resets_at_ms": wSwitchResetY, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": wSwitchT2
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": wSwitchT2, "updated_at_ms": wSwitchT2, "cycle_reset_ms": wSwitchResetY
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: wSwitchPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: wSwitchT2
        )
        let wBoot2 = try await actor.getBootstrap(nowMs: wSwitchT2)
        let resolvedOpenWAfterY = try XCTUnwrap(wBoot2.resolveRemotePaygDetail(openW, selectedDeviceId: nil))
        XCTAssertEqual(resolvedOpenWAfterY.id, "wpc::auto_codex")
        XCTAssertEqual(resolvedOpenWAfterY.totalBalanceMicro, 766_000_000)
        XCTAssertNil(wBoot2.resolveRemotePaygDetail(openW, selectedDeviceId: "wmac"))
        let freshTapWmacY = try XCTUnwrap(wBoot2.mergedPaygAccounts.first { $0.id == "wmac::auto_codex" })
        let resolvedFreshYAll = try XCTUnwrap(wBoot2.resolveRemotePaygDetail(freshTapWmacY, selectedDeviceId: nil))
        XCTAssertEqual(resolvedFreshYAll.totalBalanceMicro, 120_000_000)
        let resolvedFreshYMac = try XCTUnwrap(wBoot2.resolveRemotePaygDetail(freshTapWmacY, selectedDeviceId: "wmac"))
        XCTAssertEqual(resolvedFreshYMac.totalBalanceMicro, 120_000_000)

        // Third device `wwork` joining `wmac` on destination account `Y` clears the merged group's
        // `invalidatedCycleResetMs`, yet `openW` must still reject `"wmac"` (and `"wwork"`) while
        // keeping `wpc` (766) in all-devices scope and allowing fresh taps on merged `[wmac, wwork]`.
        let wWorkT3 = wSwitchT2 + 1_000
        let wWorkPull: [String: Any] = [
            "ok": true, "server_seq_ms": wWorkT3, "next_since_ms": wWorkT3, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": wWorkT3, "device_id": "wwork", "envelope": [
                "schema_version": 1, "device_id": "wwork", "device_display_name": "WWORK",
                "generated_at_ms": wWorkT3, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 1,
                    "resets_at_ms": wSwitchResetY, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": wWorkT3
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": wWorkT3, "updated_at_ms": wWorkT3, "cycle_reset_ms": wSwitchResetY
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: wWorkPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: wWorkT3
        )
        let wBoot3 = try await actor.getBootstrap(nowMs: wWorkT3)
        let mergedWmacWork = try XCTUnwrap(wBoot3.mergedPaygAccounts.first { $0.memberIds.contains("wmac::auto_codex") })
        XCTAssertNil(mergedWmacWork.invalidatedCycleResetMs)
        let resolvedOpenWWithPeer = try XCTUnwrap(wBoot3.resolveRemotePaygDetail(openW, selectedDeviceId: nil))
        XCTAssertEqual(resolvedOpenWWithPeer.id, "wpc::auto_codex")
        XCTAssertEqual(resolvedOpenWWithPeer.totalBalanceMicro, 766_000_000)
        XCTAssertNil(wBoot3.resolveRemotePaygDetail(openW, selectedDeviceId: "wmac"))
        XCTAssertNil(wBoot3.resolveRemotePaygDetail(openW, selectedDeviceId: "wwork"))
        let resolvedFreshMergedYAll = try XCTUnwrap(wBoot3.resolveRemotePaygDetail(mergedWmacWork, selectedDeviceId: nil))
        XCTAssertEqual(resolvedFreshMergedYAll.totalBalanceMicro, 120_000_000)
        let resolvedFreshMergedYWmac = try XCTUnwrap(wBoot3.resolveRemotePaygDetail(mergedWmacWork, selectedDeviceId: "wmac"))
        XCTAssertEqual(resolvedFreshMergedYWmac.totalBalanceMicro, 120_000_000)
        let resolvedFreshMergedYWwork = try XCTUnwrap(wBoot3.resolveRemotePaygDetail(mergedWmacWork, selectedDeviceId: "wwork"))
        XCTAssertEqual(resolvedFreshMergedYWwork.totalBalanceMicro, 120_000_000)

        // 2g) Open `0%` Y detail (`zmac` switched from active `zResetX` to `0%` Y with 120 Credits,
        //     `cycleResetMs = nil`, `invalidatedCycleResetMs = zResetX`), verify moving `0%` refresh
        //     keeps it open, and verify returning `zmac` to `41%` `zResetX` (760) fails closed (`nil`)!
        let zT0 = wSwitchT2 + 60_000
        let zCandX = zT0 + 4 * 86_400_000 + 1_337_000
        let zRemX = zCandX % 3_600_000
        let zResetX = (zRemX <= 15_000 || zRemX >= 3_585_000) ? (zCandX + 37_000) : zCandX
        let zLinkPull: [String: Any] = [
            "ok": true, "server_seq_ms": zT0, "next_since_ms": zT0, "has_more": false,
            "items": [
                ["mode": "plaintext", "seq_ms": zT0, "device_id": "zmac", "envelope": [
                    "schema_version": 1, "device_id": "zmac", "device_display_name": "ZMAC",
                    "generated_at_ms": zT0, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                        "window_id": "7d", "window_label": "7d", "used_percent": 40,
                        "resets_at_ms": zResetX, "source": "official_log_snapshot",
                        "monthly_fee_micro_usd": 0, "observed_at_ms": zT0
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 766_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": zT0, "updated_at_ms": zT0, "cycle_reset_ms": zResetX
                    ]]
                ]],
                ["mode": "plaintext", "seq_ms": zT0, "device_id": "zpc", "envelope": [
                    "schema_version": 1, "device_id": "zpc", "device_display_name": "ZPC",
                    "generated_at_ms": zT0, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                        "window_id": "7d", "window_label": "7d", "used_percent": 40,
                        "resets_at_ms": zResetX, "source": "official_log_snapshot",
                        "monthly_fee_micro_usd": 0, "observed_at_ms": zT0
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 766_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": zT0, "updated_at_ms": zT0, "cycle_reset_ms": zResetX
                    ]]
                ]]
            ]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: zLinkPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: zT0
        )
        let zZeroT1 = zT0 + 60_000
        let zZeroPull: [String: Any] = [
            "ok": true, "server_seq_ms": zZeroT1, "next_since_ms": zZeroT1, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": zZeroT1, "device_id": "zmac", "envelope": [
                "schema_version": 1, "device_id": "zmac", "device_display_name": "ZMAC",
                "generated_at_ms": zZeroT1, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 0,
                    "resets_at_ms": zZeroT1 + 7 * 86_400_000, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": zZeroT1
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": zZeroT1, "updated_at_ms": zZeroT1
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: zZeroPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: zZeroT1
        )
        let zBoot1 = try await actor.getBootstrap(nowMs: zZeroT1)
        let openZeroY = try XCTUnwrap(zBoot1.mergedPaygAccounts.first { $0.id == "zmac::auto_codex" })
        XCTAssertNil(openZeroY.cycleResetMs)
        XCTAssertEqual(openZeroY.invalidatedCycleResetMs, zResetX)

        // Moving `0%` refresh 30s later preserves `openZeroY`:
        let zZeroT2 = zZeroT1 + 30_000
        let zZeroRefreshPull: [String: Any] = [
            "ok": true, "server_seq_ms": zZeroT2, "next_since_ms": zZeroT2, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": zZeroT2, "device_id": "zmac", "envelope": [
                "schema_version": 1, "device_id": "zmac", "device_display_name": "ZMAC",
                "generated_at_ms": zZeroT2, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 0,
                    "resets_at_ms": zZeroT2 + 7 * 86_400_000, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": zZeroT2
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": zZeroT1, "updated_at_ms": zZeroT2
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: zZeroRefreshPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: zZeroT2
        )
        let zBoot2 = try await actor.getBootstrap(nowMs: zZeroT2)
        let resolvedZeroRefreshAll = try XCTUnwrap(zBoot2.resolveRemotePaygDetail(openZeroY, selectedDeviceId: nil))
        XCTAssertEqual(resolvedZeroRefreshAll.totalBalanceMicro, 120_000_000)
        let resolvedZeroRefreshMac = try XCTUnwrap(zBoot2.resolveRemotePaygDetail(openZeroY, selectedDeviceId: "zmac"))
        XCTAssertEqual(resolvedZeroRefreshMac.totalBalanceMicro, 120_000_000)

        // Returning `zmac` to confirmed `41%` `zResetX` (760) fails closed (`nil`) in both scopes for `openZeroY`!
        let zReturnT3 = zZeroT1 + 60_000
        let zReturnPull: [String: Any] = [
            "ok": true, "server_seq_ms": zReturnT3, "next_since_ms": zReturnT3, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": zReturnT3, "device_id": "zmac", "envelope": [
                "schema_version": 1, "device_id": "zmac", "device_display_name": "ZMAC",
                "generated_at_ms": zReturnT3, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 41,
                    "resets_at_ms": zResetX, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": zReturnT3
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 760_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": zReturnT3, "updated_at_ms": zReturnT3, "cycle_reset_ms": zResetX
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: zReturnPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: zReturnT3
        )
        let zBoot3 = try await actor.getBootstrap(nowMs: zReturnT3)
        XCTAssertNil(zBoot3.resolveRemotePaygDetail(openZeroY, selectedDeviceId: nil))
        XCTAssertNil(zBoot3.resolveRemotePaygDetail(openZeroY, selectedDeviceId: "zmac"))

        // Also verify: if an opened `0%` Y detail first gains positive Y usage (`zResetY`, 118)
        // and then switches mid-cycle to `0%` Z (`invalidatedCycleResetMs = zResetY`, 90), the
        // positive Y transition stays open while the subsequent switch to Z fails closed (`nil`).
        let zZeroT4 = zReturnT3 + 15_000
        let zZeroAgainPull: [String: Any] = [
            "ok": true, "server_seq_ms": zZeroT4, "next_since_ms": zZeroT4, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": zZeroT4, "device_id": "zmac", "envelope": [
                "schema_version": 1, "device_id": "zmac", "device_display_name": "ZMAC",
                "generated_at_ms": zZeroT4, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 0,
                    "resets_at_ms": zZeroT4 + 7 * 86_400_000, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": zZeroT4
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 120_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": zZeroT4, "updated_at_ms": zZeroT4
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: zZeroAgainPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: zZeroT4
        )
        let zBoot4 = try await actor.getBootstrap(nowMs: zZeroT4)
        let openZeroY2 = try XCTUnwrap(zBoot4.mergedPaygAccounts.first { $0.id == "zmac::auto_codex" })

        let zPosT5 = zZeroT4 + 15_000
        let zCandY = zPosT5 + 6 * 86_400_000 + 2_222_000
        let zRemY = zCandY % 3_600_000
        let zResetY = (zRemY <= 15_000 || zRemY >= 3_585_000) ? (zCandY + 37_000) : zCandY
        let zPosYPull: [String: Any] = [
            "ok": true, "server_seq_ms": zPosT5, "next_since_ms": zPosT5, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": zPosT5, "device_id": "zmac", "envelope": [
                "schema_version": 1, "device_id": "zmac", "device_display_name": "ZMAC",
                "generated_at_ms": zPosT5, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 5,
                    "resets_at_ms": zResetY, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": zPosT5
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 118_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": zPosT5, "updated_at_ms": zPosT5, "cycle_reset_ms": zResetY
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: zPosYPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: zPosT5
        )
        let zBoot5 = try await actor.getBootstrap(nowMs: zPosT5)
        let resolvedPosYAll = try XCTUnwrap(zBoot5.resolveRemotePaygDetail(openZeroY2, selectedDeviceId: nil))
        XCTAssertEqual(resolvedPosYAll.totalBalanceMicro, 118_000_000)
        let resolvedPosYMac = try XCTUnwrap(zBoot5.resolveRemotePaygDetail(openZeroY2, selectedDeviceId: "zmac"))
        XCTAssertEqual(resolvedPosYMac.totalBalanceMicro, 118_000_000)

        let zSwitchZT6 = zPosT5 + 15_000
        let zSwitchZPull: [String: Any] = [
            "ok": true, "server_seq_ms": zSwitchZT6, "next_since_ms": zSwitchZT6, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": zSwitchZT6, "device_id": "zmac", "envelope": [
                "schema_version": 1, "device_id": "zmac", "device_display_name": "ZMAC",
                "generated_at_ms": zSwitchZT6, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 0,
                    "resets_at_ms": zSwitchZT6 + 7 * 86_400_000, "source": "official_log_snapshot",
                    "monthly_fee_micro_usd": 0, "observed_at_ms": zSwitchZT6
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 90_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": zSwitchZT6, "updated_at_ms": zSwitchZT6
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: zSwitchZPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: zSwitchZT6
        )
        let zBoot6 = try await actor.getBootstrap(nowMs: zSwitchZT6)
        XCTAssertNil(zBoot6.resolveRemotePaygDetail(openZeroY2, selectedDeviceId: nil))
        XCTAssertNil(zBoot6.resolveRemotePaygDetail(openZeroY2, selectedDeviceId: "zmac"))

        // Even when `zmac` switches to a distinct positive `zResetZ` (90) and merges with a third
        // device `zwork` on `zResetZ` (clearing the merged group's `invalidatedCycleResetMs`),
        // `openZeroY2` must still fail closed in all scopes while a fresh tap on `[zmac, zwork]` works.
        let zPosZT7 = zSwitchZT6 + 15_000
        let zCandZ = zPosZT7 + 5 * 86_400_000 + 2_777_000
        let zRemZ = zCandZ % 3_600_000
        let zResetZ = (zRemZ <= 15_000 || zRemZ >= 3_585_000) ? (zCandZ + 37_000) : zCandZ
        let zMergedZPull: [String: Any] = [
            "ok": true, "server_seq_ms": zPosZT7, "next_since_ms": zPosZT7, "has_more": false,
            "items": [
                ["mode": "plaintext", "seq_ms": zPosZT7, "device_id": "zmac", "envelope": [
                    "schema_version": 1, "device_id": "zmac", "device_display_name": "ZMAC",
                    "generated_at_ms": zPosZT7, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                        "window_id": "7d", "window_label": "7d", "used_percent": 9,
                        "resets_at_ms": zResetZ, "source": "official_log_snapshot",
                        "monthly_fee_micro_usd": 0, "observed_at_ms": zPosZT7
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 90_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": zPosZT7, "updated_at_ms": zPosZT7, "cycle_reset_ms": zResetZ
                    ]]
                ]],
                ["mode": "plaintext", "seq_ms": zPosZT7, "device_id": "zwork", "envelope": [
                    "schema_version": 1, "device_id": "zwork", "device_display_name": "ZWORK",
                    "generated_at_ms": zPosZT7, "since_watermark_ms": 0, "hourly_deltas": [],
                    "subscription_snapshots": [[
                        "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                        "window_id": "7d", "window_label": "7d", "used_percent": 9,
                        "resets_at_ms": zResetZ, "source": "official_log_snapshot",
                        "monthly_fee_micro_usd": 0, "observed_at_ms": zPosZT7
                    ]],
                    "payg_snapshots": [[
                        "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                        "enabled": true, "currency": "CREDITS", "total_balance_micro": 90_000_000,
                        "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                        "fetched_at_ms": zPosZT7, "updated_at_ms": zPosZT7, "cycle_reset_ms": zResetZ
                    ]]
                ]]
            ]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: zMergedZPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: zPosZT7
        )
        let zBoot7 = try await actor.getBootstrap(nowMs: zPosZT7)
        let mergedZmacWork = try XCTUnwrap(zBoot7.mergedPaygAccounts.first { $0.memberIds.contains("zmac::auto_codex") })
        XCTAssertNil(mergedZmacWork.invalidatedCycleResetMs)
        XCTAssertNil(zBoot7.resolveRemotePaygDetail(openZeroY2, selectedDeviceId: nil))
        XCTAssertNil(zBoot7.resolveRemotePaygDetail(openZeroY2, selectedDeviceId: "zmac"))
        XCTAssertNil(zBoot7.resolveRemotePaygDetail(openZeroY2, selectedDeviceId: "zwork"))
        let resolvedFreshZAll = try XCTUnwrap(zBoot7.resolveRemotePaygDetail(mergedZmacWork, selectedDeviceId: nil))
        XCTAssertEqual(resolvedFreshZAll.totalBalanceMicro, 90_000_000)
        let resolvedFreshZZmac = try XCTUnwrap(zBoot7.resolveRemotePaygDetail(mergedZmacWork, selectedDeviceId: "zmac"))
        XCTAssertEqual(resolvedFreshZZmac.totalBalanceMicro, 90_000_000)
        let resolvedFreshZZwork = try XCTUnwrap(zBoot7.resolveRemotePaygDetail(mergedZmacWork, selectedDeviceId: "zwork"))
        XCTAssertEqual(resolvedFreshZZwork.totalBalanceMicro, 90_000_000)

        // Control: natural consecutive weekly rollover (`nextWeekReset >= sharedCodexReset + 7d`) after `sharedCodexReset` expires.
        let rolloverNow = sharedCodexReset + 600_000
        let nextWeekReset = rolloverNow + 7 * 86_400_000
        let codexRolloverPull: [String: Any] = [
            "ok": true, "server_seq_ms": rolloverNow, "next_since_ms": rolloverNow, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": rolloverNow, "device_id": "pc", "envelope": [
                "schema_version": 1, "device_id": "pc", "device_display_name": "PC",
                "generated_at_ms": rolloverNow, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [[
                    "plan_id": "auto_codex", "provider_id": "codex", "plan_name": "ChatGPT Pro",
                    "window_id": "7d", "window_label": "7d", "used_percent": 3,
                    "resets_at_ms": nextWeekReset, "source": "official_cli", "monthly_fee_micro_usd": 200_000_000,
                    "observed_at_ms": rolloverNow
                ]],
                "payg_snapshots": [[
                    "account_id": "auto_codex", "provider_id": "codex", "account_name": "Codex Credits",
                    "enabled": true, "currency": "CREDITS", "total_balance_micro": 695_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": rolloverNow, "updated_at_ms": rolloverNow,
                    "cycle_reset_ms": nextWeekReset
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: codexRolloverPull), encoding: .utf8)!,
            e2eePassphrase: nil,
            nowMs: rolloverNow
        )
        let codexBootRolled = try await actor.getBootstrap(nowMs: rolloverNow)
        let resolvedCodexRolled = try XCTUnwrap(codexBootRolled.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: nil))
        XCTAssertEqual(resolvedCodexRolled.id, "pc::auto_codex")
        XCTAssertEqual(resolvedCodexRolled.totalBalanceMicro, 695_000_000)
        let resolvedCodexRolledPc = try XCTUnwrap(codexBootRolled.resolveRemotePaygDetail(mergedCredits, selectedDeviceId: "pc"))
        XCTAssertEqual(resolvedCodexRolledPc.totalBalanceMicro, 695_000_000)

        // 3) If anchor `mac` switches from key_X to key_Y while `pc` stays on key_X, an open detail on key_X
        //    follows `pc` (key_X) in all-devices scope and returns `nil` under `mac` scope.
        let dsPull1: [String: Any] = [
            "ok": true, "server_seq_ms": nowMs + 20_000, "next_since_ms": nowMs + 20_000, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": nowMs + 19_000, "device_id": "mac", "envelope": [
                "schema_version": 1, "device_id": "mac", "device_display_name": "MAC",
                "generated_at_ms": nowMs + 19_000, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [],
                "payg_snapshots": [[
                    "account_id": "auto_deepseek_harness", "provider_id": "deepseek_harness",
                    "account_name": "DeepSeek", "enabled": true, "currency": "CNY",
                    "total_balance_micro": 80_000_000, "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": nowMs + 18_000, "updated_at_ms": nowMs + 19_000,
                    "account_key": "v1:key_x"
                ]]
            ]], ["mode": "plaintext", "seq_ms": nowMs + 20_000, "device_id": "pc", "envelope": [
                "schema_version": 1, "device_id": "pc", "device_display_name": "PC",
                "generated_at_ms": nowMs + 20_000, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [],
                "payg_snapshots": [[
                    "account_id": "auto_deepseek_harness", "provider_id": "deepseek_harness",
                    "account_name": "DeepSeek", "enabled": true, "currency": "CNY",
                    "total_balance_micro": 75_000_000, "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": nowMs + 19_500, "updated_at_ms": nowMs + 20_000,
                    "account_key": "v1:key_x"
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: dsPull1), encoding: .utf8)!,
            e2eePassphrase: nil
        )
        let dsBoot1 = try await actor.getBootstrap()
        let openMergedKeyX = try XCTUnwrap(dsBoot1.mergedPaygAccounts.first { $0.providerId == "deepseek_harness" })
        XCTAssertEqual(openMergedKeyX.id, "mac::auto_deepseek_harness")

        let dsPull2: [String: Any] = [
            "ok": true, "server_seq_ms": nowMs + 30_000, "next_since_ms": nowMs + 30_000, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": nowMs + 30_000, "device_id": "mac", "envelope": [
                "schema_version": 1, "device_id": "mac", "device_display_name": "MAC",
                "generated_at_ms": nowMs + 30_000, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [],
                "payg_snapshots": [[
                    "account_id": "auto_deepseek_harness", "provider_id": "deepseek_harness",
                    "account_name": "DeepSeek Work", "enabled": true, "currency": "CNY",
                    "total_balance_micro": 200_000_000, "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": nowMs + 29_000, "updated_at_ms": nowMs + 30_000,
                    "account_key": "v1:key_y"
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: dsPull2), encoding: .utf8)!,
            e2eePassphrase: nil
        )
        let dsBoot2 = try await actor.getBootstrap()
        let resolvedAfterKeySwitch = try XCTUnwrap(dsBoot2.resolveRemotePaygDetail(openMergedKeyX, selectedDeviceId: nil))
        XCTAssertEqual(resolvedAfterKeySwitch.id, "pc::auto_deepseek_harness")
        XCTAssertEqual(resolvedAfterKeySwitch.accountKey, "v1:key_x")
        XCTAssertEqual(resolvedAfterKeySwitch.totalBalanceMicro, 75_000_000)
        XCTAssertNil(dsBoot2.resolveRemotePaygDetail(openMergedKeyX, selectedDeviceId: "mac"))

        // 4) If `pc` ALSO switches away from key_X (leaving zero members on key_X), detail resolves to `nil`
        //    rather than jumping to `mac` or `pc`'s incompatible key_Y/key_Z rows.
        let dsPull3: [String: Any] = [
            "ok": true, "server_seq_ms": nowMs + 40_000, "next_since_ms": nowMs + 40_000, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": nowMs + 40_000, "device_id": "pc", "envelope": [
                "schema_version": 1, "device_id": "pc", "device_display_name": "PC",
                "generated_at_ms": nowMs + 40_000, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [],
                "payg_snapshots": [[
                    "account_id": "auto_deepseek_harness", "provider_id": "deepseek_harness",
                    "account_name": "DeepSeek Z", "enabled": true, "currency": "CNY",
                    "total_balance_micro": 10_000_000, "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": nowMs + 39_000, "updated_at_ms": nowMs + 40_000,
                    "account_key": "v1:key_z"
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: dsPull3), encoding: .utf8)!,
            e2eePassphrase: nil
        )
        let dsBoot3 = try await actor.getBootstrap()
        XCTAssertNil(dsBoot3.resolveRemotePaygDetail(openMergedKeyX, selectedDeviceId: nil))

        // 5) If anchor `mac` keeps its row ID (`auto_deepseek_harness`) on a manual/unverified edit (`account_key: nil`)
        //    while `pc` still reports proven `v1:key_x`, `resolveRemotePaygDetail` prefers `pc`'s proven `v1:key_x`
        //    in all-devices scope and fails closed (`nil`) under `mac` scope instead of treating `nil` as a wildcard!
        let dsPull4: [String: Any] = [
            "ok": true, "server_seq_ms": nowMs + 50_000, "next_since_ms": nowMs + 50_000, "has_more": false,
            "items": [["mode": "plaintext", "seq_ms": nowMs + 49_000, "device_id": "mac", "envelope": [
                "schema_version": 1, "device_id": "mac", "device_display_name": "MAC",
                "generated_at_ms": nowMs + 49_000, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [],
                "payg_snapshots": [[
                    "account_id": "auto_deepseek_harness", "provider_id": "deepseek_harness",
                    "account_name": "DeepSeek Unverified", "enabled": true,
                    "monthly_budget_micro_usd": 30_000_000,
                    "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "updated_at_ms": nowMs + 49_000
                ]]
            ]], ["mode": "plaintext", "seq_ms": nowMs + 50_000, "device_id": "pc", "envelope": [
                "schema_version": 1, "device_id": "pc", "device_display_name": "PC",
                "generated_at_ms": nowMs + 50_000, "since_watermark_ms": 0, "hourly_deltas": [],
                "subscription_snapshots": [],
                "payg_snapshots": [[
                    "account_id": "auto_deepseek_harness", "provider_id": "deepseek_harness",
                    "account_name": "DeepSeek Proven X", "enabled": true, "currency": "CNY",
                    "total_balance_micro": 64_000_000, "today_cost_micro_usd": 0, "month_cost_micro_usd": 0,
                    "fetched_at_ms": nowMs + 49_500, "updated_at_ms": nowMs + 50_000,
                    "account_key": "v1:key_x"
                ]]
            ]]]
        ]
        _ = try await actor.ingestPullResponse(
            bodyJSON: String(data: try JSONSerialization.data(withJSONObject: dsPull4), encoding: .utf8)!,
            e2eePassphrase: nil
        )
        let dsBoot4 = try await actor.getBootstrap()
        let resolvedAfterAnchorKeyLoss = try XCTUnwrap(dsBoot4.resolveRemotePaygDetail(openMergedKeyX, selectedDeviceId: nil))
        XCTAssertEqual(resolvedAfterAnchorKeyLoss.id, "pc::auto_deepseek_harness")
        XCTAssertEqual(resolvedAfterAnchorKeyLoss.accountKey, "v1:key_x")
        XCTAssertEqual(resolvedAfterAnchorKeyLoss.totalBalanceMicro, 64_000_000)
        XCTAssertNil(dsBoot4.resolveRemotePaygDetail(openMergedKeyX, selectedDeviceId: "mac"))
    }

    @MainActor
    func testPaygAutoKeyEditPreservesRowAndProviderMovePurgesOldBalance() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("payg-edit.sqlite").path,
            localDeviceName: "iPhone-Edit-Test",
            snapshotURL: tempDir.appendingPathComponent("widget.json")
        )
        let nowMs: Int64 = 1_763_265_600_000
        let keySuite = "tokenvane.payg.edit.\(UUID().uuidString)"
        let keyDefaults = UserDefaults(suiteName: keySuite)!
        defer { keyDefaults.removePersistentDomain(forName: keySuite) }
        let memSecrets = InMemorySecretStore()
        let editStore = AppStore(
            core: actor,
            secrets: memSecrets,
            syncCoordinator: nil,
            resetNotifier: QuotaResetNotifier(userDefaults: keyDefaults, installCenterDelegate: false),
            userDefaults: keyDefaults
        )
        _ = try await actor.applyOfficialBalancePayload(
            providerId: "deepseek_harness",
            endpoint: "https://api.deepseek.com/user/balance",
            bodyJSON: #"{"balance_infos":[{"currency":"CNY","total_balance":"42.50"}]}"#,
            apiKey: "sk-old-ds",
            nowMs: nowMs + 41_000
        )
        await editStore.reloadAllData()
        let initialAccounts = editStore.paygAccounts
        let autoDs = try XCTUnwrap(initialAccounts.first { $0.account.accountId == "auto_deepseek_harness" })
        XCTAssertEqual(autoDs.officialBalance?.totalBalanceMicro, 42_500_000)

        let editedAuto = PaygAccountDTO(
            accountId: "auto_deepseek_harness",
            providerId: "deepseek_harness",
            accountName: "DeepSeek Auto Edited",
            enabled: true,
            manualBalanceMicroUsd: nil,
            balanceAnchorMs: nil,
            monthlyBudgetMicroUsd: nil,
            isAuto: false,
            updatedAtMs: nowMs + 42_000
        )
        let savedAuto = await editStore.upsertPaygAccount(editedAuto, apiKey: "sk-new-ds")
        XCTAssertTrue(savedAuto)
        let afterAutoList = editStore.paygAccounts
        let afterAutoKeyEdit = try XCTUnwrap(afterAutoList.first { $0.account.accountId == "auto_deepseek_harness" })
        XCTAssertNil(afterAutoKeyEdit.officialBalance, "old key balance cleared")
        XCTAssertEqual(try memSecrets.loadSecret(account: editedAuto.apiKeySlot), "sk-new-ds", "row and key preserved")

        // Replace auto_deepseek_harness with manual_1 on deepseek_harness + new balance, then move manual_1 to kimi_code.
        let manualOnDs = PaygAccountDTO(
            accountId: "manual_1",
            providerId: "deepseek_harness",
            accountName: "Manual DS",
            enabled: true,
            manualBalanceMicroUsd: nil,
            balanceAnchorMs: nil,
            monthlyBudgetMicroUsd: nil,
            isAuto: false,
            updatedAtMs: nowMs + 43_000
        )
        let savedManualDs = await editStore.upsertPaygAccount(manualOnDs, apiKey: "sk-manual-ds")
        XCTAssertTrue(savedManualDs)
        _ = try await actor.applyOfficialBalancePayload(
            providerId: "deepseek_harness",
            endpoint: "https://api.deepseek.com/user/balance",
            bodyJSON: #"{"balance_infos":[{"currency":"CNY","total_balance":"66.00"}]}"#,
            apiKey: "sk-manual-ds",
            nowMs: nowMs + 44_000
        )
        await editStore.reloadAllData()
        let beforeMoveIds = editStore.paygAccounts.map(\.account.accountId)
        XCTAssertEqual(beforeMoveIds, ["manual_1"])

        let movedToKimi = PaygAccountDTO(
            accountId: "manual_1",
            providerId: "kimi_code",
            accountName: "Manual Kimi",
            enabled: true,
            manualBalanceMicroUsd: nil,
            balanceAnchorMs: nil,
            monthlyBudgetMicroUsd: nil,
            isAuto: false,
            updatedAtMs: nowMs + 45_000
        )
        let savedMoved = await editStore.upsertPaygAccount(movedToKimi, apiKey: "")
        XCTAssertTrue(savedMoved)
        let afterMoveAccounts = editStore.paygAccounts
        XCTAssertEqual(afterMoveAccounts.map(\.account.accountId), ["manual_1"], "auto_deepseek_harness must not resurrect")
        XCTAssertEqual(afterMoveAccounts.first?.account.providerId, "kimi_code")
        XCTAssertNil(try memSecrets.loadSecret(account: movedToKimi.apiKeySlot))

        // Even when Keychain `saveSecret` throws AFTER moving `manual_1` from `kimi_code` to `qcode`,
        // `kimi_code`'s cached balance must still be invalidated so `auto_kimi_code` never resurrects!
        final class FailOnSaveStore: SecretStoring, @unchecked Sendable {
            let base = InMemorySecretStore()
            var failOnSlot: KeychainSecretAccount?
            func saveSecret(_ value: String, account: KeychainSecretAccount) throws {
                if account == failOnSlot {
                    throw KeychainStoreError.encodingFailed
                }
                try base.saveSecret(value, account: account)
            }
            func loadSecret(account: KeychainSecretAccount) throws -> String? { try base.loadSecret(account: account) }
            func deleteSecret(account: KeychainSecretAccount) throws { try base.deleteSecret(account: account) }
        }
        let flakySecrets = FailOnSaveStore()
        let flakyStore = AppStore(
            core: actor,
            secrets: flakySecrets,
            syncCoordinator: nil,
            resetNotifier: QuotaResetNotifier(userDefaults: keyDefaults, installCenterDelegate: false),
            userDefaults: keyDefaults
        )
        let savedKimiKey = await flakyStore.upsertPaygAccount(movedToKimi, apiKey: "sk-kimi-1")
        XCTAssertTrue(savedKimiKey)
        _ = try await actor.applyOfficialBalancePayload(
            providerId: "kimi_code",
            endpoint: "https://api.moonshot.cn/v1/users/me/balance",
            bodyJSON: #"{"data":{"available_balance":88.0,"voucher_balance":0,"cash_balance":88.0}}"#,
            apiKey: "sk-kimi-1",
            nowMs: nowMs + 46_000
        )
        await flakyStore.reloadAllData()
        let flakyInitial = flakyStore.paygAccounts
        XCTAssertEqual(flakyInitial.first?.officialBalance?.totalBalanceMicro, 88_000_000)

        let moveToQcode = PaygAccountDTO(
            accountId: "manual_1",
            providerId: "qcode",
            accountName: "Manual QCode",
            enabled: true,
            manualBalanceMicroUsd: nil,
            balanceAnchorMs: nil,
            monthlyBudgetMicroUsd: nil,
            isAuto: false,
            updatedAtMs: nowMs + 47_000
        )
        flakySecrets.failOnSlot = moveToQcode.apiKeySlot
        let failedMoveSave = await flakyStore.upsertPaygAccount(moveToQcode, apiKey: "sk-qcode-fail")
        XCTAssertFalse(failedMoveSave)
        let afterFailedMove = flakyStore.paygAccounts
        XCTAssertEqual(afterFailedMove.map(\.account.accountId), ["manual_1"], "auto_kimi_code must not resurrect after failed save on new provider")
        XCTAssertEqual(afterFailedMove.first?.account.providerId, "qcode")

        // If `invalidateProviderApiKeyChange` itself throws (e.g. DELETE on `provider_balances` aborted),
        // `upsertPaygAccount` must report `false` and populate `lastErrorMessage` rather than swallowing it.
        let triggerDbPath = tempDir.appendingPathComponent("payg-inv-fail.sqlite").path
        let triggerActor = try CoreClientActor(
            dbPath: triggerDbPath,
            localDeviceName: "iPhone-Inv-Test",
            snapshotURL: tempDir.appendingPathComponent("widget-inv.json")
        )
        _ = try await triggerActor.applyOfficialBalancePayload(
            providerId: "deepseek_harness",
            endpoint: "https://api.deepseek.com/user/balance",
            bodyJSON: #"{"balance_infos":[{"currency":"CNY","total_balance":"55.00"}]}"#,
            apiKey: "sk-trigger-old",
            nowMs: nowMs + 48_000
        )
        var rawDb: OpaquePointer?
        XCTAssertEqual(sqlite3_open(triggerDbPath, &rawDb), SQLITE_OK)
        if let rawDb {
            _ = sqlite3_exec(
                rawDb,
                "CREATE TRIGGER block_bal_delete BEFORE DELETE ON provider_balances BEGIN SELECT RAISE(ABORT, 'simulated invalidation failure'); END;",
                nil,
                nil,
                nil
            )
            sqlite3_close(rawDb)
        }
        let invStore = AppStore(
            core: triggerActor,
            secrets: InMemorySecretStore(),
            syncCoordinator: nil,
            resetNotifier: QuotaResetNotifier(userDefaults: keyDefaults, installCenterDelegate: false),
            userDefaults: keyDefaults
        )
        await invStore.reloadAllData()
        let invSucceeded = await invStore.upsertPaygAccount(editedAuto, apiKey: "sk-trigger-new")
        XCTAssertFalse(invSucceeded, "invalidation failure must not report success")
        let reportedErr = invStore.lastErrorMessage
        XCTAssertNotNil(reportedErr)
    }

    private func encryptEnvelopeForTest(
        innerEnvelope: [String: Any],
        deviceId: String,
        seqMs: Int64,
        passphrase: String,
        salt: Data,
        nonce: Data
    ) throws -> [String: Any] {
        let plaintext = try JSONSerialization.data(withJSONObject: innerEnvelope)
        var derivedKey = Data(count: 32)
        let passData = Array(passphrase.utf8).map { Int8(bitPattern: $0) }
        let saltBytes = [UInt8](salt)
        let status = derivedKey.withUnsafeMutableBytes { keyBuf -> Int32 in
            CCKeyDerivationPBKDF(
                CCPBKDFAlgorithm(kCCPBKDF2),
                passData,
                passData.count,
                saltBytes,
                saltBytes.count,
                CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA256),
                210_000,
                keyBuf.bindMemory(to: UInt8.self).baseAddress,
                32
            )
        }
        XCTAssertEqual(status, Int32(kCCSuccess))

        let key = SymmetricKey(data: derivedKey)
        let gcmNonce = try AES.GCM.Nonce(data: nonce)
        let aad = Data("v1:\(deviceId):\(seqMs)".utf8)
        let sealed = try AES.GCM.seal(plaintext, using: key, nonce: gcmNonce, authenticating: aad)
        let combinedCiphertext = sealed.ciphertext + sealed.tag

        return [
            "schema_version": 1,
            "device_id": deviceId,
            "seq_ms": seqMs,
            "kdf_salt_hex": salt.map { String(format: "%02x", $0) }.joined(),
            "nonce_hex": nonce.map { String(format: "%02x", $0) }.joined(),
            "ciphertext_b64": combinedCiphertext.base64EncodedString()
        ]
    }

    func testProviderRowListsEveryQuotaWindow() throws {
        func row(_ quotaJSON: String) throws -> ProviderSummaryRowDTO {
            let json = """
            {"provider_id": "antigravity", "enabled": true, "period_tokens": 0, "period_cost_micro_usd": 0,
             "today_tokens": 0, "today_cost_micro_usd": 0, "month_tokens": 0, "month_cost_micro_usd": 0,
             "cache_hit_ratio": 0, "observable_steps": 0, "active_window_label": "Gemini 模型池 · 7d 周限额",
             "active_window_used_percent": 74\(quotaJSON)}
            """
            return try JSONDecoder().decode(ProviderSummaryRowDTO.self, from: Data(json.utf8))
        }
        let current = try row("""
        , "quota_windows": [{"label": "Gemini 模型池 · 5h 限额", "used_percent": 5},
                            {"label": "Gemini 模型池 · 7d 周限额", "used_percent": 74}]
        """)
        XCTAssertEqual(current.shownQuotaWindows.map(\.usedPercent), [5, 74])
        // A report saved before the list existed still shows its one window.
        XCTAssertEqual(try row("").shownQuotaWindows.map(\.label), ["Gemini 模型池 · 7d 周限额"])
    }

    @MainActor
    func testWindowLabelDeduplicationAndSilentPollingStateStability() async throws {
        // 1. Deduplicate redundant duration prefixes and unify 周额度/周限额 -> 周限额.
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("7d 周限额"), "周限额")
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("7d 周额度"), "周限额")
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("周额度"), "周限额")
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("Gemini 模型池 · 7d 周限额"), "Gemini 模型池 · 周限额")
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("Gemini 模型池 · 7d 周额度"), "Gemini 模型池 · 周限额")
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("7d 周额度窗口"), "周限额")
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("30d 月额度"), "月限额")
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("5h 滚动窗口"), "5h 滚动窗口")
        XCTAssertEqual(TokenVaneFormatters.formatWindowLabel("7d"), "7d")

        // 2. Silent background pull preserves .live state without emitting .syncing twitch.
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("sync-silent.sqlite").path,
            localDeviceName: "iPhone-Silent",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        _ = try await actor.updateSyncConfig(
            enabled: true,
            workerURL: "https://mock-silent.tokenvane.local",
            e2eeEnabled: false
        )
        let secrets = InMemorySecretStore(initial: [.syncBearerToken: "tok-silent"])
        let mockId = "silent-\(UUID().uuidString)"
        let counter = AtomicCounter()

        MockProtocolRegistry.shared.setHandler(id: mockId) { req in
            let count = counter.incrementAndGet()
            let seq = Int64(count * 10)
            let payload: [String: Any] = [
                "ok": true,
                "server_seq_ms": seq,
                "next_since_ms": seq + 1,
                "has_more": false,
                "items": []
            ]
            let data = try JSONSerialization.data(withJSONObject: payload)
            let resp = HTTPURLResponse(url: req.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
            return (resp, data)
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }

        let coordinator = SyncCoordinator(
            core: actor,
            secrets: secrets,
            session: makeMockSession(id: mockId),
            pollInterval: .seconds(300)
        )
        defer { coordinator.stopForegroundPolling() }

        var observedStates: [SyncConnectionState] = []
        coordinator.onStateChanged = { state in
            observedStates.append(state)
        }

        coordinator.handleScenePhaseChanged(toForeground: true)
        for _ in 0..<100 {
            if observedStates.last == .live { break }
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertEqual(observedStates.last, .live)
        observedStates.removeAll()

        let silentOk = await coordinator.pullIncremental(silent: true)
        XCTAssertTrue(silentOk)
        XCTAssertTrue(observedStates.isEmpty)
        XCTAssertGreaterThanOrEqual(counter.get(), 2)
    }

    private func trendsReport(_ rows: [String: (tokens: Int64, requests: Int64)]) throws -> TrendsReportDTO {
        let comparisons = rows.map { key, value in
            """
            {"key":"\(key)","label":"\(key)","current_tokens":\(value.tokens),"previous_tokens":0,"delta_pct":null,
             "current_cost_micro_usd":0,"previous_cost_micro_usd":0,"cost_delta_pct":null,"cache_hit_ratio":0,"requests":\(value.requests)}
            """
        }.joined(separator: ",")
        return try JSONDecoder().decode(TrendsReportDTO.self, from: Data("""
        {"effective_granularity":"daily","buckets":[],"series":[],"comparisons":[\(comparisons)]}
        """.utf8))
    }

    func testTrendChangeCountsSeriesThatWentQuiet() throws {
        let previous = try trendsReport(["a": (100, 10), "b": (100, 10)])
        let current = try trendsReport(["a": (150, 10)])
        // A alone grew, but B stopped: overall usage fell by a quarter.
        XCTAssertEqual(try XCTUnwrap(TrendComparison.change(.tokens, current: current, previous: previous, key: nil)), -25, accuracy: 0.001)
        XCTAssertEqual(try XCTUnwrap(TrendComparison.change(.requests, current: current, previous: previous, key: nil)), -50, accuracy: 0.001)
        XCTAssertEqual(try XCTUnwrap(TrendComparison.change(.tokens, current: current, previous: previous, key: "a")), 50, accuracy: 0.001)
        XCTAssertNil(TrendComparison.change(.tokens, current: current, previous: nil, key: nil))
        XCTAssertNil(TrendComparison.change(.cacheHit, current: current, previous: previous, key: nil))
    }

    func testHitRateLinesStopAtBucketsWithoutTokens() throws {
        let points = try JSONDecoder().decode([TrendPointDTO].self, from: Data("""
        [\([5, 7, 0, 0, 3].enumerated().map { "{\"bucket_start_ms\":\($0.offset),\"tokens\":\($0.element),\"cost_micro_usd\":0,\"requests\":1,\"cache_hit_ratio\":0.5}" }.joined(separator: ","))]
        """.utf8))
        XCTAssertEqual(TrendComparison.hitRateRuns(points, stepMs: 1).map { $0.map(\.bucketStartMs) }, [[0, 1], [4]])
        // Long ranges have no empty buckets at all, only a jump in time.
        XCTAssertEqual(TrendComparison.hitRateRuns(points.filter { $0.tokens > 0 }, stepMs: 1).map { $0.map(\.bucketStartMs) }, [[0, 1], [4]])
    }

    func testPreviousPeriodKeepsItsPlaceWhenEmptyBucketsAreMissing() {
        let hour: Int64 = 3_600_000
        func map(_ current: [Int64], _ previous: [Int64], _ windows: TrendWindows) -> [Int64: Int64] {
            Dictionary(uniqueKeysWithValues: TrendComparison.aligned(
                current: current.map { $0 * hour }, previous: previous.map { $0 * hour }, windows: windows, stepMs: hour
            ).map { ($0.previousMs / hour, $0.currentMs / hour) })
        }
        let long = TrendWindows(currentStartMs: 2_160 * hour, previousStartMs: 0)
        // Hour 48 of the previous period belongs over hour 48, whatever else either period recorded.
        XCTAssertEqual(map([2_160, 2_208], [48], long), [48: 2_208])
        XCTAssertEqual(map([2_160, 2_208], [0, 1], long), [0: 2_160, 1: 2_161])
        XCTAssertEqual(map([2_170, 2_208], [48, 60], long), [48: 2_208])
        // Complete lists still match one to one, also when a period starts within a bucket.
        XCTAssertEqual(map([10, 11, 12], [7, 8, 9], TrendWindows(currentStartMs: 10 * hour, previousStartMs: 7 * hour + 60_000)),
                       [7: 10, 8: 11, 9: 12])
        XCTAssertTrue(map([], [1], long).isEmpty && map([1], [], long).isEmpty)
    }

    func testCalendarAlignedPreviousPeriodFiltersAndLabels() throws {
        var cal = Calendar(identifier: .gregorian)
        let tz = try XCTUnwrap(TimeZone(secondsFromGMT: 8 * 3600))
        cal.timeZone = tz

        func date(_ y: Int, _ m: Int, _ d: Int, _ h: Int = 0, _ min: Int = 0, _ s: Int = 0) throws -> Date {
            try XCTUnwrap(cal.date(from: DateComponents(timeZone: tz, year: y, month: m, day: d, hour: h, minute: min, second: s)))
        }
        func ms(_ d: Date) -> Int64 { Int64(d.timeIntervalSince1970 * 1000) }
        func endOfDayMs(_ d: Date) throws -> Int64 {
            let next = try XCTUnwrap(cal.date(byAdding: .day, value: 1, to: cal.startOfDay(for: d)))
            return ms(next) - 1
        }
        func makeFilter(_ start: Date, _ endMs: Int64, allTime: Bool = false) -> AnalyticsFilterDTO {
            AnalyticsFilterDTO(startMs: ms(start), endMs: endMs, providerId: nil, deviceId: nil, tzOffsetMinutes: 480, allTime: allTime)
        }

        // Jan 1 05:02 — today compares against Dec 31 00:00–05:02 (not Dec 31 18:58–23:59).
        let jan1Morning = try date(2027, 1, 1, 5, 2, 0)
        let todayFilter = makeFilter(try date(2027, 1, 1), ms(jan1Morning))
        let todayPrev = try XCTUnwrap(TrendComparison.previousPeriodFilter(for: .today, from: todayFilter, now: jan1Morning, calendar: cal))
        XCTAssertEqual(todayPrev.startMs, ms(try date(2026, 12, 31, 0, 0, 0)))
        XCTAssertEqual(todayPrev.endMs, ms(try date(2026, 12, 31, 5, 2, 0)))
        let todayLegend = TrendComparison.legendLabel(
            for: TrendWindows(currentStartMs: todayFilter.startMs, previousStartMs: todayPrev.startMs, previousEndMs: todayPrev.endMs, preset: .today),
            calendar: cal
        )
        XCTAssertTrue(todayLegend.hasSuffix("· 12/31"), todayLegend)

        // Jan 1 05:03 — month compares against Dec 1 00:00–05:03 (same month-to-date progress).
        let jan1MonthNow = try date(2027, 1, 1, 5, 3, 0)
        let monthFilter = makeFilter(try date(2027, 1, 1), try endOfDayMs(jan1MonthNow))
        let monthPrev = try XCTUnwrap(TrendComparison.previousPeriodFilter(for: .month, from: monthFilter, now: jan1MonthNow, calendar: cal))
        XCTAssertEqual(monthPrev.startMs, ms(try date(2026, 12, 1, 0, 0, 0)))
        XCTAssertEqual(monthPrev.endMs, ms(try date(2026, 12, 1, 5, 3, 0)))
        let monthLegend = TrendComparison.legendLabel(
            for: TrendWindows(currentStartMs: monthFilter.startMs, previousStartMs: monthPrev.startMs, previousEndMs: monthPrev.endMs, preset: .month),
            calendar: cal
        )
        XCTAssertTrue(monthLegend.hasSuffix("· 12/1"), monthLegend)

        // Mar 31 14:30 — month clamps to full Feb (Feb 1–Feb 28 23:59:59.999).
        let mar31 = try date(2027, 3, 31, 14, 30, 0)
        let marFilter = makeFilter(try date(2027, 3, 1), try endOfDayMs(mar31))
        let febPrev = try XCTUnwrap(TrendComparison.previousPeriodFilter(for: .month, from: marFilter, now: mar31, calendar: cal))
        XCTAssertEqual(febPrev.startMs, ms(try date(2027, 2, 1, 0, 0, 0)))
        XCTAssertEqual(febPrev.endMs, try endOfDayMs(try date(2027, 2, 28)))
        let febLegend = TrendComparison.legendLabel(
            for: TrendWindows(currentStartMs: marFilter.startMs, previousStartMs: febPrev.startMs, previousEndMs: febPrev.endMs, preset: .month),
            calendar: cal
        )
        XCTAssertTrue(febLegend.hasSuffix("· 2/1–2/28"), febLegend)

        // Jan 15 05:02 — 7d shifts by 7 full calendar days, preserving day-of-week and time-of-day.
        let jan15 = try date(2027, 1, 15, 5, 2, 0)
        let sevenDayFilter = makeFilter(try date(2027, 1, 9), try endOfDayMs(jan15))
        let sevenDayPrev = try XCTUnwrap(TrendComparison.previousPeriodFilter(for: .sevenDays, from: sevenDayFilter, now: jan15, calendar: cal))
        XCTAssertEqual(sevenDayPrev.startMs, ms(try date(2027, 1, 2, 0, 0, 0)))
        XCTAssertEqual(sevenDayPrev.endMs, ms(try date(2027, 1, 8, 5, 2, 0)))
        let sevenDayLegend = TrendComparison.legendLabel(
            for: TrendWindows(currentStartMs: sevenDayFilter.startMs, previousStartMs: sevenDayPrev.startMs, previousEndMs: sevenDayPrev.endMs, preset: .sevenDays),
            calendar: cal
        )
        XCTAssertTrue(sevenDayLegend.hasSuffix("· 1/2–1/8"), sevenDayLegend)

        // Jan 15 05:02 — 30d shifts by 30 full calendar days.
        let thirtyDayFilter = makeFilter(try date(2026, 12, 17), try endOfDayMs(jan15))
        let thirtyDayPrev = try XCTUnwrap(TrendComparison.previousPeriodFilter(for: .thirtyDays, from: thirtyDayFilter, now: jan15, calendar: cal))
        XCTAssertEqual(thirtyDayPrev.startMs, ms(try date(2026, 11, 17, 0, 0, 0)))
        XCTAssertEqual(thirtyDayPrev.endMs, ms(try date(2026, 12, 16, 5, 2, 0)))
        let thirtyDayLegend = TrendComparison.legendLabel(
            for: TrendWindows(currentStartMs: thirtyDayFilter.startMs, previousStartMs: thirtyDayPrev.startMs, previousEndMs: thirtyDayPrev.endMs, preset: .thirtyDays),
            calendar: cal
        )
        XCTAssertTrue(thirtyDayLegend.hasSuffix("· 11/17–12/16"), thirtyDayLegend)

        // Custom and all-time presets intentionally disable automatic period comparison.
        XCTAssertNil(TrendComparison.previousPeriodFilter(for: .custom, from: sevenDayFilter, now: jan15, calendar: cal))
        XCTAssertNil(TrendComparison.previousPeriodFilter(for: .all, from: makeFilter(try date(2026, 1, 1), ms(jan15), allTime: true), now: jan15, calendar: cal))
    }

    func testAmountInputRejectsWhatItCannotRead() throws {
        XCTAssertNil(try AmountInput.micro("  ", decimalSeparator: "."))
        XCTAssertEqual(try AmountInput.micro("1.25", decimalSeparator: "."), 1_250_000)
        XCTAssertEqual(try AmountInput.micro("1,25", decimalSeparator: ","), 1_250_000)
        XCTAssertEqual(try AmountInput.micro("1.25", decimalSeparator: ","), 1_250_000)
        XCTAssertEqual(try AmountInput.micro("14.5", perUsd: 7.25, decimalSeparator: "."), 2_000_000)
        for bad in ["1,25", "10000000000000", "-1", "abc", "1e9", "1.2.3", "nan", "inf", "."] {
            XCTAssertThrowsError(try AmountInput.micro(bad, decimalSeparator: "."), bad)
        }
        for micro: Int64 in [0, 3_750, 300_000, 20_000_000, 12_345_678] {
            XCTAssertEqual(try AmountInput.micro(AmountInput.text(micro), decimalSeparator: "."), micro)
        }
    }

    @MainActor
    func testReportsKnowWhichRangeAndFilterTheyBelongTo() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let suiteName = "tokenvane.test.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("scope.sqlite").path,
            localDeviceName: "iPhone-Scope",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = InMemorySecretStore()
        let store = AppStore(
            core: actor,
            secrets: secrets,
            syncCoordinator: SyncCoordinator(core: actor, secrets: secrets, session: makeMockSession(id: "unused")),
            resetNotifier: QuotaResetNotifier(userDefaults: defaults, installCenterDelegate: false),
            userDefaults: defaults,
            demoMode: true,
            stageDemoPairing: false
        )
        await store.bootstrapAndSeedIfNeeded()
        XCTAssertTrue(store.trendsAreCurrent && store.monthlyIsCurrent && store.modelsAreCurrent && store.overviewIsCurrent)
        XCTAssertFalse(store.overviewIsFromEarlierDay)

        // From the overview only the overview follows a filter; the other pages must not pass off their old numbers.
        store.selectedTab = .overview
        await store.selectProvider("codex")
        XCTAssertTrue(store.overviewIsCurrent)
        XCTAssertFalse(store.trendsAreCurrent || store.monthlyIsCurrent || store.modelsAreCurrent)
        await store.ensureAnalyticsSubModeLoaded(.monthly)
        await store.ensureModelsLoaded()
        XCTAssertTrue(store.monthlyIsCurrent && store.modelsAreCurrent)
        XCTAssertEqual(store.monthly?.providerShares.map(\.key), ["codex"])

        // Both pages spread the same subscription fee over the same days.
        await store.selectProvider(nil)
        await store.ensureAnalyticsSubModeLoaded(.monthly)
        await store.ensureModelsLoaded()
        let allocated = (store.modelsReport?.subscriptionAllocations ?? []).reduce(0) { $0 + $1.periodFeeMicroUsd }
        XCTAssertGreaterThan(allocated, 0)
        XCTAssertEqual(Double(store.monthly?.subscriptionPeriodFeeMicroUsd ?? 0), Double(allocated), accuracy: Double(allocated) * 0.001)

        // Another grouping or bucket size is another report, also when the first attempt to load it failed.
        await store.ensureAnalyticsSubModeLoaded(.trends)
        XCTAssertTrue(store.trendsAreCurrent)
        store.trendGranularity = .weekly
        XCTAssertFalse(store.trendsAreCurrent)
        await store.ensureAnalyticsSubModeLoaded(.trends)
        XCTAssertTrue(store.trendsAreCurrent)

        // At midnight the old numbers stop counting as today's before anything new has loaded.
        XCTAssertTrue(store.accountsAreFrom(.day) && store.accountsAreFrom(.month))
        store.followCalendarDay(now: Date().addingTimeInterval(40 * 86_400))
        XCTAssertFalse(store.trendsAreCurrent || store.monthlyIsCurrent || store.modelsAreCurrent)
        XCTAssertTrue(store.overviewIsFromEarlierDay)
        XCTAssertFalse(store.accountsAreFrom(.day) || store.accountsAreFrom(.month))
        XCTAssertEqual(store.accountToday(5, "5"), "—")
        XCTAssertEqual(store.overviewMonth("5"), "—")
        await store.reloadAllData()
        XCTAssertTrue(store.trendsAreCurrent && store.monthlyIsCurrent && store.modelsAreCurrent && store.accountsAreFrom(.day))
        XCTAssertFalse(store.overviewIsFromEarlierDay)

        // A price per million can leave the range of an amount.
        XCTAssertEqual(store.price(2_500_000), store.money(2_500_000))
        XCTAssertEqual(store.price(1e30), "—")
        XCTAssertEqual(store.price(.infinity), "—")
    }

    func testConnectionTestNeverSendsTheToken() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("probe.sqlite").path,
            localDeviceName: "iPhone-Probe",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = InMemorySecretStore()
        try secrets.saveSecret("saved-token", account: .syncBearerToken)
        let session = makeMockSession(id: "probe")
        defer { MockProtocolRegistry.shared.setHandler(id: "probe", handler: nil) }
        MockProtocolRegistry.shared.setHandler(id: "probe") { request in
            XCTAssertEqual(request.url?.path, "/healthz")
            XCTAssertNil(request.value(forHTTPHeaderField: "Authorization"))
            let service = request.url?.host == "sync.example" ? "tokenvane-sync-worker" : "something-else"
            let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!
            return (response, Data(#"{"ok":true,"service":"\#(service)","protocol_version":1}"#.utf8))
        }
        let coordinator = await SyncCoordinator(core: actor, secrets: secrets, session: session)
        guard case .success = await coordinator.probeHealth(workerURL: "https://sync.example") else { return XCTFail("reachable") }
        guard case .failure = await coordinator.probeHealth(workerURL: "https://typo.example") else { return XCTFail("other server") }
    }

    @MainActor
    func testTextColorsStayReadableForAnyAccent() {
        func luminance(_ color: Color, _ style: UIUserInterfaceStyle) -> Double {
            var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
            UIColor(color).resolvedColor(with: UITraitCollection(userInterfaceStyle: style)).getRed(&r, green: &g, blue: &b, alpha: &a)
            return ThemeColorCodec.luminance((Double(r), Double(g), Double(b)))
        }
        let accents = ThemeColorCodec.presets.map(\.hex) + ["#000000", "#FFFFFF", "#FFF176", "#808080", "#FF0000", "#00FF00", "#0000FF"]
        for style in [UIUserInterfaceStyle.light, .dark] {
            let surfaces = [SemanticColors.surfaceCanvas, SemanticColors.surfaceCard].map { luminance($0, style) }
            for hex in accents {
                let fill = luminance(ThemeColorCodec.fill(forHex: hex), style)
                let label = luminance(ThemeColorCodec.contrastingForeground(forHex: hex), style)
                XCTAssertGreaterThanOrEqual(ThemeColorCodec.contrast(label, fill), 4.45, "button \(hex)")
                let text = luminance(ThemeColorCodec.text(forHex: hex), style)
                for surface in surfaces {
                    XCTAssertGreaterThanOrEqual(ThemeColorCodec.contrast(text, surface), 4.45, "link \(hex)")
                }
            }
            for color in [SemanticColors.textSecondary, SemanticColors.textWarning, SemanticColors.textDanger, SemanticColors.textLive] {
                for surface in surfaces {
                    XCTAssertGreaterThanOrEqual(ThemeColorCodec.contrast(luminance(color, style), surface), 4.5)
                }
            }
        }
    }

    @MainActor
    func testThemeColorCodecRoundtripAndPersistence() throws {
        XCTAssertEqual(ThemeColorCodec.normalizeHex(" 2b7bf4 "), "#2B7BF4")
        XCTAssertEqual(ThemeColorCodec.normalizeHex("#1da678"), "#1DA678")
        XCTAssertEqual(ThemeColorCodec.normalizeHex("invalid"), ThemeColorCodec.defaultHex)
        XCTAssertEqual(ThemeColorCodec.normalizeHex(nil), ThemeColorCodec.defaultHex)

        let emerald = ThemeColorCodec.color(fromHex: "#1DA678")
        XCTAssertEqual(ThemeColorCodec.hex(from: emerald), "#1DA678")

        XCTAssertEqual(ThemeColorCodec.contrastingForeground(forHex: "#2B7BF4"), .white)
        XCTAssertNotEqual(ThemeColorCodec.contrastingForeground(forHex: "#FFF176"), .white)

        let suiteName = "tokenvane.test.theme.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("theme.sqlite").path,
            localDeviceName: "iPhone-Theme",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = InMemorySecretStore()
        let store = AppStore(core: actor, secrets: secrets, userDefaults: defaults)
        XCTAssertEqual(store.themeAccentHex, ThemeColorCodec.defaultHex)

        store.setThemeAccentHex("#e8683c")
        XCTAssertEqual(store.themeAccentHex, "#E8683C")

        let reloaded = AppStore(core: actor, secrets: secrets, userDefaults: defaults)
        XCTAssertEqual(reloaded.themeAccentHex, "#E8683C")
    }

    func testQuotaResetNotificationCopyMatchesInAppWording() {
        let fiveHour = L10n.tr("notification.quota_reset.window.5h", default: "5h限额重置")
        let weekly = L10n.tr("notification.quota_reset.window.weekly", default: "周限额重置")
        let daily = L10n.tr("notification.quota_reset.window.daily", default: "日限额重置")
        let monthly = L10n.tr("notification.quota_reset.window.monthly", default: "月限额重置")

        for label in ["5h", "5h 限额", "5h 滚动窗口"] {
            let body = QuotaResetDetector.formatResetBody(windowLabel: label)
            XCTAssertEqual(body, fiveHour)
            XCTAssertFalse(body.contains("滚动窗口"))
            XCTAssertFalse(body.contains("已到"))
        }

        for label in ["7d", "7d 周限额", "7d 周额度", "周额度"] {
            let body = QuotaResetDetector.formatResetBody(windowLabel: label)
            XCTAssertEqual(body, weekly)
            XCTAssertFalse(body.contains("7d"))
            XCTAssertFalse(body.contains("周额度"))
        }

        XCTAssertEqual(QuotaResetDetector.formatResetBody(windowLabel: "24h 日限额"), daily)
        XCTAssertEqual(QuotaResetDetector.formatResetBody(windowLabel: "30d 月限额"), monthly)
        XCTAssertEqual(
            QuotaResetDetector.formatResetBody(windowLabel: "Gemini 模型池 · 5h 限额"),
            "Gemini 模型池 · \(fiveHour)"
        )
        XCTAssertEqual(
            QuotaResetDetector.formatResetBody(windowLabel: "Gemini 模型池 · 7d 周限额"),
            "Gemini 模型池 · \(weekly)"
        )

        XCTAssertEqual(
            QuotaResetDetector.formatNotificationTitle(planName: "Claude Max 5x", providerId: "claude_code"),
            "Claude Max 5x"
        )
        XCTAssertEqual(
            QuotaResetDetector.formatNotificationTitle(planName: "   ", providerId: "codex"),
            "Codex"
        )
    }

    @MainActor
    func testEarlyManualResetUsesDistinctNotificationAndCancelsStaleSchedule() async throws {
        func makeAntigravity(used: Double, resetsAt: Int64?, updatedAt: Int64) -> RemoteSubscriptionSnapshotDTO {
            RemoteSubscriptionSnapshotDTO(
                deviceId: "dev-agy",
                deviceDisplayName: "Workstation",
                planId: "auto_antigravity",
                windowId: "gemini_7d",
                providerId: "antigravity",
                planName: "Antigravity",
                windowLabel: "Gemini 模型池 · 7d 周限额",
                usedPercent: used,
                resetsAtMs: resetsAt,
                source: "official_cli",
                updatedAtMs: updatedAt
            )
        }

        let t0: Int64 = 1_800_000_000_000
        let hour: Int64 = 3_600_000
        let normalReset = t0 + 4 * 24 * hour

        let capture = ResetAlertCapture()
        let (notifier, cleanUp) = makeResetNotifier(capture)
        defer { cleanUp() }

        // 1. Active weekly usage arms the normal scheduled notification 4 days ahead.
        let initial = makeAntigravity(used: 85.0, resetsAt: normalReset, updatedAt: t0)
        _ = await notifier.processSubscriptions([initial], nowMs: t0)
        XCTAssertEqual(capture.plans.last?.map(\.resetsAtMs), [normalReset])

        // 2. Provider manually resets all Gemini quota 2 hours later (nearly 4 days early), clearing resetsAt.
        let manualAt = t0 + 2 * hour
        let earlyEvents = await notifier.processSubscriptions(
            [makeAntigravity(used: 0.0, resetsAt: nil, updatedAt: manualAt)],
            nowMs: manualAt
        )
        XCTAssertEqual(earlyEvents.count, 1)
        let earlyEvent = try XCTUnwrap(earlyEvents.first)
        XCTAssertEqual(earlyEvent.kind, .early)
        XCTAssertEqual(earlyEvent.expectedResetsAtMs, normalReset)
        XCTAssertEqual(capture.delivered.last?.kind, .early)
        // Stale scheduled notification for the old cycle is cancelled once quota returns to 0%.
        XCTAssertEqual(capture.plans.last, [])

        // 3. System notification & in-app banner content clearly distinguish early vs scheduled resets.
        let earlyContent = QuotaResetDetector.formatNotificationContent(for: earlyEvent)
        let expectedSubtitle = L10n.tr("notification.quota_reset.early.subtitle", default: "提前重置")
        let expectedDelta = L10n.trFormat("notification.quota_reset.early.remaining_delta", default: "剩余 %lld%% → %lld%%", Int64(15), Int64(100))
        XCTAssertEqual(earlyContent.title, "Antigravity")
        XCTAssertEqual(earlyContent.subtitle, expectedSubtitle)
        XCTAssertEqual(earlyContent.categoryIdentifier, QuotaResetDetector.earlyCategoryIdentifier)
        XCTAssertEqual(earlyContent.threadIdentifier, QuotaResetDetector.earlyCategoryIdentifier)
        XCTAssertEqual(earlyContent.relevanceScore, 1.0)
        XCTAssertTrue(earlyContent.body.contains("Gemini 模型池"))
        XCTAssertTrue(earlyContent.body.contains(expectedDelta))

        let scheduledEvent = QuotaResetEvent(
            id: earlyEvent.id,
            deviceDisplayName: earlyEvent.deviceDisplayName,
            providerId: earlyEvent.providerId,
            planName: earlyEvent.planName,
            windowLabel: earlyEvent.windowLabel,
            previousPercent: 85.0,
            currentPercent: 0.0,
            kind: .scheduled,
            expectedResetsAtMs: normalReset
        )
        let scheduledContent = QuotaResetDetector.formatNotificationContent(for: scheduledEvent)
        XCTAssertEqual(scheduledContent.subtitle, "")
        XCTAssertEqual(scheduledContent.categoryIdentifier, QuotaResetDetector.scheduledCategoryIdentifier)
        XCTAssertEqual(scheduledContent.threadIdentifier, QuotaResetDetector.scheduledCategoryIdentifier)
        XCTAssertEqual(scheduledContent.relevanceScore, 0.9)
        XCTAssertNotEqual(earlyContent.body, scheduledContent.body)

        let bannerItems = AppStore.resetBannerItems(for: [earlyEvent, scheduledEvent])
        XCTAssertEqual(bannerItems.map(\.kind), [.early, .scheduled])
        XCTAssertNotEqual(bannerItems[0].text, bannerItems[1].text)
        XCTAssertTrue(bannerItems[0].text.contains(expectedDelta))

        // 4. After an idle early reset cleared the old cycle, an untimed subsequent cycle resets as .scheduled.
        _ = await notifier.processSubscriptions(
            [makeAntigravity(used: 40.0, resetsAt: nil, updatedAt: manualAt + hour)],
            nowMs: manualAt + hour
        )
        let untimedEvents = await notifier.processSubscriptions(
            [makeAntigravity(used: 0.0, resetsAt: nil, updatedAt: manualAt + 2 * hour)],
            nowMs: manualAt + 2 * hour
        )
        XCTAssertEqual(untimedEvents.count, 1)
        XCTAssertEqual(untimedEvents.first?.kind, .scheduled)

        // 5. Early manual reset where the user already consumed 15% of the fresh cycle emits .early and arms the new cycle end.
        let cycleA = manualAt + 24 * hour
        let cycleB = manualAt + 7 * 24 * hour
        _ = await notifier.processSubscriptions(
            [makeAntigravity(used: 90.0, resetsAt: cycleA, updatedAt: manualAt + 3 * hour)],
            nowMs: manualAt + 3 * hour
        )
        let reusedEvents = await notifier.processSubscriptions(
            [makeAntigravity(used: 15.0, resetsAt: cycleB, updatedAt: manualAt + 4 * hour)],
            nowMs: manualAt + 4 * hour
        )
        XCTAssertEqual(reusedEvents.count, 1)
        XCTAssertEqual(reusedEvents.first?.kind, .early)
        XCTAssertEqual(capture.plans.last?.map(\.resetsAtMs), [cycleB])
    }

    @MainActor
    func testTimeRangeScrubberMathAndTargetedRangeCaching() async throws {
        let nowMs: Int64 = 1_800_000_000_000
        XCTAssertEqual(TimeRangeScrubberMath.pickWindow(startMs: nowMs - 3_600_000, nowMs: nowMs), .day24h)
        XCTAssertEqual(TimeRangeScrubberMath.pickWindow(startMs: nowMs - 3 * 86_400_000, nowMs: nowMs), .days7)
        XCTAssertEqual(TimeRangeScrubberMath.pickWindow(startMs: nowMs - 14 * 86_400_000, nowMs: nowMs), .days30)

        XCTAssertEqual(TimeRangeScrubberMath.snapToStep(1_800_000_140_000, stepMs: 300_000), 1_800_000_000_000)

        var utcCal = Calendar(identifier: .gregorian)
        utcCal.timeZone = TimeZone(secondsFromGMT: 0)!
        let ticks24h = TimeRangeScrubberMath.buildTicks(
            windowStartMs: nowMs - 86_400_000,
            windowEndMs: nowMs,
            calendar: utcCal
        )
        XCTAssertGreaterThanOrEqual(ticks24h.count, 3)
        XCTAssertTrue(ticks24h.allSatisfy { $0.label.hasSuffix(":00") })

        let ticks7d = TimeRangeScrubberMath.buildTicks(
            windowStartMs: nowMs - 7 * 86_400_000,
            windowEndMs: nowMs,
            calendar: utcCal
        )
        XCTAssertGreaterThanOrEqual(ticks7d.count, 6)
        XCTAssertTrue(ticks7d.allSatisfy { $0.label.contains("-") })

        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let suiteName = "tokenvane.test.range.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let actor = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("range.sqlite").path,
            localDeviceName: "iPhone-Range",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let secrets = InMemorySecretStore()
        let coordinator = SyncCoordinator(core: actor, secrets: secrets, session: makeMockSession(id: "unused-range"))
        let notifier = QuotaResetNotifier(userDefaults: defaults, installCenterDelegate: false)
        let store = AppStore(
            core: actor,
            secrets: secrets,
            syncCoordinator: coordinator,
            resetNotifier: notifier,
            userDefaults: defaults,
            demoMode: true,
            stageDemoPairing: false
        )
        await store.bootstrapAndSeedIfNeeded()

        let baselineOverview = store.overview
        let baselineMonthly = store.monthly
        store.selectedTab = .analytics
        store.selectedAnalyticsSubMode = .trends

        await store.selectTimeRange(.thirtyDays)
        XCTAssertEqual(store.overview, baselineOverview)
        XCTAssertEqual(store.monthly, baselineMonthly)
        XCTAssertNotNil(store.trends)

        // Switching back hits cache cleanly without throwing or mutating unrelated reports
        await store.selectTimeRange(.sevenDays)
        await store.selectTimeRange(.thirtyDays)
        XCTAssertEqual(store.overview, baselineOverview)

        // Lazy monthly load executes on sub-mode switch
        await store.ensureAnalyticsSubModeLoaded(.monthly)
        XCTAssertNotNil(store.monthly)
    }

    func testRemainingPercentFormattingFromUsedPercent() {
        XCTAssertEqual(TokenVaneFormatters.remainingPercent(fromUsed: 0.0), 100.0, accuracy: 0.001)
        XCTAssertEqual(TokenVaneFormatters.remainingPercent(fromUsed: 36.5), 63.5, accuracy: 0.001)
        XCTAssertEqual(TokenVaneFormatters.remainingPercent(fromUsed: 100.0), 0.0, accuracy: 0.001)
        XCTAssertEqual(TokenVaneFormatters.remainingPercent(fromUsed: 125.0), 0.0, accuracy: 0.001)
        XCTAssertEqual(TokenVaneFormatters.remainingPercent(fromUsed: -5.0), 100.0, accuracy: 0.001)
        XCTAssertEqual(TokenVaneFormatters.remainingPercent(fromUsed: .nan), 100.0, accuracy: 0.001)

        XCTAssertEqual(
            TokenVaneFormatters.formatRemainingPercent(fromUsed: 36.5, decimals: 1),
            L10n.trFormat("quota.remaining_pct", default: "剩余 %@", "63.5%")
        )
        XCTAssertEqual(
            TokenVaneFormatters.formatRemainingPercent(fromUsed: 42.0, decimals: 0),
            L10n.trFormat("quota.remaining_pct", default: "剩余 %@", "58%")
        )
    }

    @MainActor
    func testLiveRequestKeepsAddressAndToken() throws {
        let request = try XCTUnwrap(
            LiveSyncChannel.request(workerURL: "https://sync.tokenvane.local", deviceId: "a b", token: "tok")
        )
        XCTAssertEqual(request.url?.absoluteString, "wss://sync.tokenvane.local/v1/sync/live?device_id=a%20b")
        XCTAssertEqual(request.value(forHTTPHeaderField: "Authorization"), "Bearer tok")
        XCTAssertNil(LiveSyncChannel.request(workerURL: "ftp://x", deviceId: "a", token: "tok"))
        XCTAssertEqual(LiveSyncMessage("pong"), .other)
        XCTAssertEqual(LiveSyncMessage(#"{"type":"viewers","count":1}"#), .other)
        XCTAssertEqual(LiveSyncMessage(#"{"type":"sync_update","seq_ms":1,"device_id":"pc"}"#), .stored)
    }

    /// A live number that arrives during a regular refresh must not cost the widget its update.
    @MainActor
    func testLiveRefreshTakesOverWidgetUpdate() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let suiteName = "tokenvane.test.live-widget.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suiteName))
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let snapshot = tempDir.appendingPathComponent("snap.json")
        let core = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("widget.sqlite").path,
            localDeviceName: "iPhone-Widget",
            snapshotURL: snapshot
        )
        let secrets = InMemorySecretStore()
        let store = AppStore(
            core: core,
            secrets: secrets,
            syncCoordinator: SyncCoordinator(core: core, secrets: secrets, session: makeMockSession(id: "unused-widget")),
            resetNotifier: QuotaResetNotifier(userDefaults: defaults, installCenterDelegate: false),
            userDefaults: defaults,
            demoMode: false,
            stageDemoPairing: false
        )
        await store.reloadAllData(includingWidgets: false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: snapshot.path))
        let regular = Task { await store.reloadAllData() }
        while !store.isLoading { await Task.yield() }
        await store.reloadAllData(includingWidgets: false)
        await regular.value
        XCTAssertTrue(FileManager.default.fileExists(atPath: snapshot.path))
    }

    /// On screen: numbers of another device are stored and shown without a pull and without moving the pull
    /// position. Off screen: the connection closes, so the other devices stop sending.
    @MainActor
    func testLiveNumbersArriveWhileOnScreenOnly() async throws {
        let tempDir = try makeTempDir()
        defer { try? FileManager.default.removeItem(at: tempDir) }
        let core = try CoreClientActor(
            dbPath: tempDir.appendingPathComponent("live.sqlite").path,
            localDeviceName: "iPhone-Live",
            snapshotURL: tempDir.appendingPathComponent("snap.json")
        )
        let server = try LiveServer()
        let port = try await server.start()
        defer { server.stop() }
        _ = try await core.updateSyncConfig(
            enabled: true, workerURL: "http://127.0.0.1:\(port)", e2eeEnabled: false
        )
        let mockId = "live-\(UUID().uuidString)"
        let pulls = AtomicCounter()
        let slowPulls = AtomicCounter()
        MockProtocolRegistry.shared.setHandler(id: mockId) { request in
            if request.url?.path == "/v1/sync/pull" {
                _ = pulls.incrementAndGet()
                if slowPulls.get() > 0 { Thread.sleep(forTimeInterval: 0.5) }
            }
            let body = #"{"ok":true,"server_seq_ms":500,"next_since_ms":500,"has_more":false,"items":[]}"#
            return (HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: nil)!, Data(body.utf8))
        }
        defer { MockProtocolRegistry.shared.setHandler(id: mockId, handler: nil) }
        let secrets = InMemorySecretStore(initial: [.syncBearerToken: "tok"])
        let coordinator = SyncCoordinator(
            core: core,
            secrets: secrets,
            session: makeMockSession(id: mockId),
            pollInterval: .seconds(300)
        )
        var refreshes = 0
        coordinator.onLiveDataUpdated = { refreshes += 1 }
        func wait(_ what: String, until condition: () async -> Bool) async throws {
            for _ in 0..<300 {
                if await condition() { return }
                try await Task.sleep(for: .milliseconds(20))
            }
            XCTFail("timed out: \(what)")
        }

        coordinator.handleScenePhaseChanged(toForeground: true)
        try await wait("announces the viewer") { server.received.contains(#"{"type":"watch","on":true}"#) }
        server.send(#"{"type":"viewers","count":0}"#)
        try await wait("connected") { coordinator.isLiveConnected && pulls.get() >= 2 }
        try await Task.sleep(for: .milliseconds(200))
        let pullsBefore = pulls.get()

        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        for requests in [3, 4] {
            server.send("""
            {"type":"usage","item":{"mode":"plaintext","seq_ms":\(nowMs),"device_id":"pc","encrypted_envelope":null,
            "envelope":{"schema_version":1,"device_id":"pc","device_display_name":"PC","generated_at_ms":\(nowMs),
            "since_watermark_ms":0,"subscription_snapshots":[],"payg_snapshots":[],"hourly_deltas":[{
            "provider_id":"claude_code","model_id":"claude-sonnet-4-5","bucket_start_ms":\(nowMs / 3_600_000 * 3_600_000),
            "request_count":\(requests),"observable_step_count":0,"input_tokens":\(requests * 1000),"output_tokens":0,
            "cache_read_tokens":0,"cache_write_tokens":0,"reasoning_tokens":0,"estimated_cost_micro_usd":0,
            "cache_saved_micro_usd":0,"total_duration_ms":0,"tps_sample_count":0,"tps_sum":0.5,"max_output_tps":0.1,
            "updated_at_ms":\(nowMs + Int64(requests))}]}}}
            """)
            let shown = refreshes
            try await wait("\(requests) requests") {
                let total = try? await core.getBootstrap().syncedDevices.first { $0.deviceId == "pc" }?.totalTokens
                return total == Int64(requests * 1000) && refreshes > shown
            }
        }
        XCTAssertEqual(pulls.get(), pullsBefore)
        let position = try await core.getBootstrap().syncConfig.lastPullWatermarkMs
        XCTAssertEqual(position, 500)

        server.send(#"{"type":"sync_update","seq_ms":501,"device_id":"pc","mode":"plaintext"}"#)
        try await wait("pulls stored uploads") { pulls.get() > pullsBefore }

        // A new token ends the old connection, and a pull that still runs with the old one cannot bring it back.
        try await Task.sleep(for: .milliseconds(200))
        _ = slowPulls.incrementAndGet()
        let watches = { server.received.filter { $0.contains("watch") }.count }
        XCTAssertEqual(watches(), 1)
        let pullsBeforeChange = pulls.get()
        let outdated = Task { await coordinator.pullIncremental(silent: true) }
        try await wait("pull is running") { pulls.get() > pullsBeforeChange }
        try await coordinator.changingConnection {
            try await core.saveSyncConnection(
                enabled: true, workerURL: "http://127.0.0.1:\(port)", bearerToken: "new", e2eeEnabled: false,
                passphrase: "", secrets: secrets
            )
        }
        let outdatedFinished = await outdated.value
        XCTAssertFalse(outdatedFinished)
        try await wait("old connection closes") { server.openConnections == 0 }
        XCTAssertEqual(watches(), 1)
        await coordinator.pullIncremental(silent: true)
        try await wait("reconnects") { watches() == 2 }

        coordinator.handleScenePhaseChanged(toForeground: false)
        try await wait("disconnects") { server.openConnections == 0 }
        XCTAssertFalse(coordinator.isLiveConnected)
    }
}
