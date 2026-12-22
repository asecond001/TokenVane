@preconcurrency import BackgroundTasks
import Foundation
@preconcurrency import Network
import UIKit

public enum SyncConnectionState: Equatable, Sendable {
    case offline
    case syncing
    case live
    case error(String)
}

public struct CatalogRefreshSummary: Equatable, Sendable {
    public let rateUpdated: Double?
    public let pricingCount: UInt64?
    public let subscriptionCount: UInt64?

    public init(rateUpdated: Double? = nil, pricingCount: UInt64? = nil, subscriptionCount: UInt64? = nil) {
        self.rateUpdated = rateUpdated
        self.pricingCount = pricingCount
        self.subscriptionCount = subscriptionCount
    }
}

public enum CloudSyncProvisionStep: String, CaseIterable, Sendable {
    case preparing
    case resolvingAccount = "resolving_account"
    case deploying
    case enablingSubdomain = "enabling_subdomain"
    case initialSync = "initial_sync"

    public var label: String {
        switch self {
        case .preparing: return L10n.tr("provision.step.preparing", default: "生成配置与脚本包")
        case .resolvingAccount: return L10n.tr("provision.step.resolving_account", default: "解析 Cloudflare 账户")
        case .deploying: return L10n.tr("provision.step.deploying", default: "部署云同步服务")
        case .enablingSubdomain: return L10n.tr("provision.step.enabling_subdomain", default: "启用 workers.dev 访问域")
        case .initialSync: return L10n.tr("provision.step.initial_sync", default: "保存配置并测试同步")
        }
    }
}

public struct CloudSyncProvisionOutcome: Equatable, Sendable {
    public let workerName: String
    public let workerURL: String
    public let bearerToken: String
    public let e2eeEnabled: Bool
    public let e2eePassphrase: String?
    public let pairingURI: String
    public let initialSyncOK: Bool

    public init(
        workerName: String,
        workerURL: String,
        bearerToken: String,
        e2eeEnabled: Bool,
        e2eePassphrase: String?,
        pairingURI: String,
        initialSyncOK: Bool
    ) {
        self.workerName = workerName
        self.workerURL = workerURL
        self.bearerToken = bearerToken
        self.e2eeEnabled = e2eeEnabled
        self.e2eePassphrase = e2eePassphrase
        self.pairingURI = pairingURI
        self.initialSyncOK = initialSyncOK
    }
}

private struct UncheckedSendableBox<T>: @unchecked Sendable {
    let value: T
}

private final class LockedTaskBag: @unchecked Sendable {
    private let lock = NSLock()
    private var pollTask: Task<Void, Never>?
    private var pullTask: Task<Bool, Never>?
    private var liveTask: Task<Void, Never>?

    func setLiveTask(_ task: Task<Void, Never>?) {
        lock.lock()
        let prev = liveTask
        liveTask = task
        lock.unlock()
        prev?.cancel()
    }

    func setPollTask(_ task: Task<Void, Never>?) {
        lock.lock()
        let prev = pollTask
        pollTask = task
        lock.unlock()
        prev?.cancel()
    }

    func getPullTask() -> Task<Bool, Never>? {
        lock.lock()
        defer { lock.unlock() }
        return pullTask
    }

    func setPullTask(_ task: Task<Bool, Never>?) {
        lock.lock()
        pullTask = task
        lock.unlock()
    }

    func cancelPull() {
        lock.lock()
        let pull = pullTask
        lock.unlock()
        pull?.cancel()
    }

    func cancelAll() {
        lock.lock()
        let poll = pollTask
        let pull = pullTask
        let live = liveTask
        pollTask = nil
        pullTask = nil
        liveTask = nil
        lock.unlock()
        live?.cancel()
        poll?.cancel()
        pull?.cancel()
    }
}

extension PaygAccountDTO {
    /// Automatic accounts carry their provider in the id ("auto_<provider>"). Earlier versions allowed switching
    /// such an account to another provider while its key stayed behind. That key's owner is unknown, so a
    /// switched account gets a slot of its own and asks for the key again.
    var apiKeySlot: KeychainSecretAccount {
        guard accountId.hasPrefix("auto_"), accountId != "auto_\(providerId)" else {
            return .providerApiKey(accountId)
        }
        return .providerApiKey("\(accountId)@\(providerId)")
    }
}

/// Every balance endpoint refused the saved API key. A missing key, rate limits, server errors and network
/// failures are deliberately not reported this way.
public struct ProviderKeyRejectedError: LocalizedError, Equatable, Sendable {
    public init() {}

    public var errorDescription: String? {
        L10n.tr("payg.error.key_rejected", default: "API Key 已失效或被服务商拒绝，请更新密钥")
    }
}

/// Reports a background task's completion exactly once, whichever of "work finished" and "time expired"
/// comes first.
final class BackgroundTaskCompletion: @unchecked Sendable {
    private let lock = NSLock()
    private var handler: (@Sendable (Bool) -> Void)?

    init(_ handler: @escaping @Sendable (Bool) -> Void) {
        self.handler = handler
    }

    func finish(success: Bool) {
        lock.lock()
        let pending = handler
        handler = nil
        lock.unlock()
        pending?(success)
    }
}

/// Keeps the app running briefly after it leaves the screen. `end()` is safe to call more than once.
@MainActor
private final class SuspensionAssertion {
    private var identifier: UIBackgroundTaskIdentifier = .invalid

    func begin(name: String, onExpire: @escaping @MainActor @Sendable () -> Void) {
        identifier = UIApplication.shared.beginBackgroundTask(withName: name) { [weak self] in
            onExpire()
            self?.end()
        }
    }

    func end() {
        guard identifier != .invalid else { return }
        UIApplication.shared.endBackgroundTask(identifier)
        identifier = .invalid
    }
}

@MainActor
public final class SyncCoordinator {
    public static let exchangeRateThrottleMs: Int64 = 12 * 3_600_000
    public static let balanceCooldownMs: Int64 = 300_000
    public static let lastBackgroundSyncKey = "tokenvane.last_background_sync_ms"
    /// While live numbers arrive, regular pulls only guard against a missed message.
    private static let liveCatchUpInterval: Duration = .seconds(300)
    private static let liveRetryDelays: [Duration] = [.seconds(2), .seconds(5), .seconds(15), .seconds(60)]
    private static let cloudflareApiBase = "https://api.cloudflare.com/client/v4"

    private let core: CoreClientActor
    private let secrets: SecretStoring
    private let session: URLSession
    private let pollInterval: Duration
    private let pathMonitor = NWPathMonitor()
    private let monitorQueue = DispatchQueue(label: "com.asecond.tokenvane.network")
    private let taskBag = LockedTaskBag()

    private var pullRequestedWhileRunning = false
    private var pullSilentWhileRunning = true
    private static var didRegisterBackgroundTasks = false
    private var isForeground = false
    private var isNetworkSatisfied = true
    private var hasCompletedForegroundPull = false
    private var backgroundPullWaiters = Set<UUID>()
    private var lastEmittedState: SyncConnectionState = .offline
    private var lastBalanceFetchAtMs: [String: Int64] = [:]
    private var nextResetHintMs: Int64? = nil

    /// The connection data a live channel was opened with.
    private struct LiveTarget: Equatable {
        let workerURL: String
        let token: String
        let passphrase: String?
        let deviceId: String
    }

    /// Counts changes of the sync connection. Work started with an earlier one must not store data or reconnect.
    private var connectionGeneration = 0
    private var liveTarget: LiveTarget?
    private(set) var isLiveConnected = false
    private var liveRefreshPending = false
    private var liveRefreshRunning = false
    private var lastPullAt: ContinuousClock.Instant?

    /// Live numbers were stored. Far more frequent than `onDataUpdated`.
    var onLiveDataUpdated: (() async -> Void)?
    /// Periodic foreground tick while live channel is healthy (checks midnight rollover without DB queries).
    var onClockTick: (() -> Void)?
    public var onStateChanged: ((SyncConnectionState) -> Void)?
    public var onDataUpdated: (() async -> Void)?
    public var onBackgroundSyncCompleted: (() async -> Void)?

    private func emitState(_ next: SyncConnectionState) {
        guard next != lastEmittedState else { return }
        lastEmittedState = next
        onStateChanged?(next)
    }

    public init(
        core: CoreClientActor,
        secrets: SecretStoring = KeychainStore.shared,
        session: URLSession = .shared,
        pollInterval: Duration = .seconds(30)
    ) {
        self.core = core
        self.secrets = secrets
        self.session = session
        self.pollInterval = pollInterval
        startNetworkMonitor()
    }

    deinit {
        pathMonitor.cancel()
        taskBag.cancelAll()
    }

    /// Must be called before the application finishes launching (see `TokenVaneApp.init`).
    /// Registering twice raises an exception inside BGTaskScheduler, so the call is idempotent.
    public func registerBackgroundTasks() {
        guard !Self.didRegisterBackgroundTasks else { return }
        Self.didRegisterBackgroundTasks = true
        // `@Sendable` keeps this closure nonisolated: the system calls it on a background queue, and a
        // MainActor-inferred closure would trip Swift 6's runtime isolation check (dispatch_assert_queue crash).
        BGTaskScheduler.shared.register(
            forTaskWithIdentifier: AppGroupPaths.syncRefreshTaskIdentifier,
            using: nil
        ) { @Sendable [weak self] task in
            guard let refreshTask = task as? BGAppRefreshTask else {
                task.setTaskCompleted(success: false)
                return
            }
            let box = UncheckedSendableBox(value: refreshTask)
            Task { @MainActor [weak self] in
                guard let self else {
                    box.value.setTaskCompleted(success: false)
                    return
                }
                self.handleBackgroundRefresh(box.value)
            }
        }
    }

    public func handleScenePhaseChanged(toForeground: Bool) {
        isForeground = toForeground
        if toForeground {
            Task { [weak self] in
                guard let self else { return }
                await self.pullIncremental(silent: self.lastEmittedState == .live)
                self.startForegroundPolling()
                _ = await self.refreshPublicCatalogs(force: false)
            }
        } else {
            stopForegroundPolling()
            updateLiveChannel(nil)
            scheduleBackgroundRefresh()
            syncBeforeSuspension()
        }
    }

    /// iOS wakes the app in the background only now and then, so a short visit is often the last chance for
    /// hours to learn the newest reset times. Finish one pull before suspension and arm alerts from it.
    private func syncBeforeSuspension() {
        let assertion = SuspensionAssertion()
        let waiter = UUID()
        let work = Task { [weak self] in
            defer { assertion.end() }
            guard let self, !Task.isCancelled else { return }
            let ok = await self.pullInBackground(waiter: waiter, silent: true)
            guard !Task.isCancelled, !self.isForeground else { return }
            if !ok {
                // Earlier pages may have been stored before a later one failed.
                await self.onBackgroundSyncCompleted?()
                guard !Task.isCancelled else { return }
            }
            await self.core.checkpointForSuspend()
        }
        assertion.begin(name: "tokenvane.sync-before-suspend") { [weak self] in
            work.cancel()
            self?.backgroundTimeExpired(waiter: waiter)
        }
    }

    /// Pulls on behalf of one stretch of background time. The pull itself may be shared with others, so only
    /// `backgroundTimeExpired` with the same `waiter` decides whether it has to stop.
    func pullInBackground(waiter: UUID, silent: Bool) async -> Bool {
        backgroundPullWaiters.insert(waiter)
        defer { backgroundPullWaiters.remove(waiter) }
        return await pullIncremental(silent: silent)
    }

    /// Stops the running pull unless `waiter` is already done with it, another stretch of background time still
    /// covers it, or the app is back on screen and relies on it.
    func backgroundTimeExpired(waiter: UUID) {
        guard backgroundPullWaiters.remove(waiter) != nil, backgroundPullWaiters.isEmpty, !isForeground else { return }
        taskBag.cancelPull()
    }

    public func startForegroundPolling() {
        stopForegroundPolling()
        guard isForeground else { return }

        let interval = pollInterval
        let task = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: interval)
                guard !Task.isCancelled, let self, self.isForeground else { break }
                if self.isLiveConnected, let last = self.lastPullAt,
                   ContinuousClock.now - last < Self.liveCatchUpInterval {
                    // Countdowns run via SwiftUI TimelineViews; only check calendar day rollover here.
                    self.onClockTick?()
                } else {
                    _ = await self.pullIncremental(silent: true)
                }
            }
        }
        taskBag.setPollTask(task)
    }

    public func stopForegroundPolling() {
        taskBag.setPollTask(nil)
    }

    /// Keeps a live channel open to `target`, or closes it. Unchanged targets keep their connection.
    private func updateLiveChannel(_ target: LiveTarget?) {
        guard target != liveTarget else { return }
        liveTarget = target
        isLiveConnected = false
        guard let target,
              let request = LiveSyncChannel.request(
                  workerURL: target.workerURL, deviceId: target.deviceId, token: target.token
              ) else {
            taskBag.setLiveTask(nil)
            return
        }
        let session = session
        taskBag.setLiveTask(Task { [weak self] in
            var failures = 0
            while !Task.isCancelled {
                if self?.isNetworkSatisfied == false {
                    try? await Task.sleep(for: .seconds(5))
                    continue
                }
                let openedAt = ContinuousClock.now
                await LiveSyncChannel(session: session, request: request).run { [weak self] message in
                    await self?.receiveLive(message, from: target)
                }
                guard !Task.isCancelled, self != nil else { return }
                self?.isLiveConnected = false
                if ContinuousClock.now - openedAt >= .seconds(60) { failures = 0 }
                try? await Task.sleep(for: Self.liveRetryDelays[min(failures, Self.liveRetryDelays.count - 1)])
                failures += 1
            }
        })
    }

    /// Runs `change`, which replaces the address or the secrets. Everything still using the previous ones ends,
    /// including a pull that begins while they are being replaced.
    func changingConnection(_ change: () async throws -> Void) async rethrows {
        dropConnection()
        defer { dropConnection() }
        try await change()
    }

    private func dropConnection() {
        connectionGeneration += 1
        hasCompletedForegroundPull = false
        updateLiveChannel(nil)
    }

    private func receiveLive(_ message: LiveSyncMessage, from target: LiveTarget) async {
        guard target == liveTarget else { return }
        if !isLiveConnected {
            isLiveConnected = true
            // Covers uploads stored between the last pull and this connection.
            Task { await pullIncremental(silent: true) }
        }
        switch message {
        case .usage(let item):
            let isNews = try? await core.ingestLiveItem(
                item, e2eePassphrase: target.passphrase, workerURL: target.workerURL
            )
            if isNews == true { refreshAfterLiveData() }
        case .stored:
            Task { await pullIncremental(silent: true) }
        case .other:
            break
        }
    }

    /// Refreshes the screen at most once a second, however many devices are sending.
    private func refreshAfterLiveData() {
        liveRefreshPending = true
        guard !liveRefreshRunning else { return }
        liveRefreshRunning = true
        Task {
            while liveRefreshPending, isForeground {
                liveRefreshPending = false
                await onLiveDataUpdated?()
                try? await Task.sleep(for: .seconds(1))
            }
            liveRefreshRunning = false
        }
    }

    /// Single-flight incremental pull. Concurrent callers (foreground, polling, network recovery,
    /// pull-to-refresh) share the running pull; a request that arrives mid-flight schedules exactly
    /// one follow-up pass so the newest server state is never missed.
    @discardableResult
    public func pullIncremental(silent: Bool = false) async -> Bool {
        if let running = taskBag.getPullTask() {
            pullRequestedWhileRunning = true
            pullSilentWhileRunning = pullSilentWhileRunning && silent
            let ok = await running.value
            // The running pull belonged to a background wake-up whose time ran out. Anyone who still has time
            // (the app on screen, or a newer wake-up) gets a real one instead of that cancellation.
            if !ok && running.isCancelled && !Task.isCancelled && (isForeground || !backgroundPullWaiters.isEmpty) {
                return await pullIncremental(silent: silent)
            }
            return ok
        }
        let task = Task { [weak self] () -> Bool in
            guard let self else { return false }
            var ok = false
            var currentSilent = silent
            repeat {
                self.pullRequestedWhileRunning = false
                self.pullSilentWhileRunning = true
                ok = await self.performPull(silent: currentSilent)
                currentSilent = self.pullSilentWhileRunning
            } while self.pullRequestedWhileRunning && !Task.isCancelled
            self.taskBag.setPullTask(nil)
            return ok
        }
        taskBag.setPullTask(task)
        return await task.value
    }

    private func performPull(silent: Bool) async -> Bool {
        let generation = connectionGeneration
        func checkStillWanted() throws {
            try Task.checkCancellation()
            if generation != connectionGeneration { throw CancellationError() }
        }
        var appliedAny = false
        do {
            let (bootstrap, savedToken, passphrase) = try await core.syncConnection(secrets: secrets)
            try checkStillWanted()
            guard bootstrap.syncConfig.enabled,
                  let rawURL = bootstrap.syncConfig.workerUrl,
                  let baseURL = URL(string: rawURL),
                  let token = savedToken,
                  !token.isEmpty else {
                updateLiveChannel(nil)
                emitState(.offline)
                return false
            }

            if !silent || lastEmittedState != .live {
                emitState(.syncing)
            }
            let initialSinceMs = max(0, bootstrap.syncConfig.lastPullWatermarkMs)
            let historySinceMs = max(0, min(initialSinceMs, bootstrap.syncConfig.pullHistorySinceMs ?? initialSinceMs))
            var sinceMs = initialSinceMs
            let viewerId = bootstrap.viewerDeviceId
            var hasMore = true
            var iterations = 0

            while hasMore && iterations < 50 {
                try checkStillWanted()
                iterations += 1
                guard let url = Self.pullURL(
                    base: baseURL,
                    since: sinceMs,
                    excludeDevice: viewerId,
                    limit: 200,
                    historySince: sinceMs != historySinceMs ? historySinceMs : nil
                ) else {
                    throw URLError(.badURL)
                }

                var req = URLRequest(url: url)
                req.httpMethod = "GET"
                req.timeoutInterval = 20
                req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")

                let (data, response) = try await session.data(for: req)
                guard let httpResp = response as? HTTPURLResponse, (200..<300).contains(httpResp.statusCode) else {
                    let statusCode = (response as? HTTPURLResponse)?.statusCode ?? -1
                    throw NSError(domain: "SyncCoordinator", code: statusCode, userInfo: [NSLocalizedDescriptionKey: "Worker HTTP \(statusCode)"])
                }
                guard let bodyText = String(data: data, encoding: .utf8) else {
                    throw URLError(.cannotDecodeContentData)
                }
                try checkStillWanted()
                let outcome = try await core.ingestPullResponse(
                    bodyJSON: bodyText,
                    e2eePassphrase: passphrase,
                    workerURL: rawURL,
                    refreshSnapshot: false
                )
                if outcome.envelopesApplied > 0
                    || outcome.hourlyBucketsApplied > 0
                    || outcome.subscriptionSnapshotsApplied > 0
                    || outcome.paygSnapshotsApplied > 0 {
                    appliedAny = true
                }
                hasMore = outcome.hasMore
                sinceMs = outcome.nextSinceMs
            }

            try checkStillWanted()
            lastPullAt = .now
            if isForeground {
                emitState(.live)
                updateLiveChannel(
                    LiveTarget(workerURL: rawURL, token: token, passphrase: passphrase, deviceId: viewerId)
                )
                let shouldRefreshUI = appliedAny || !silent || !hasCompletedForegroundPull
                hasCompletedForegroundPull = true
                if shouldRefreshUI {
                    if let onDataUpdated {
                        await onDataUpdated()
                    } else if appliedAny {
                        _ = try? await core.refreshWidgetSnapshot(reloadTimelines: false)
                    }
                }
            } else {
                if !silent || lastEmittedState == .syncing {
                    emitState(.offline)
                }
                if let onBackgroundSyncCompleted {
                    await onBackgroundSyncCompleted()
                } else if appliedAny {
                    _ = try? await core.refreshWidgetSnapshot(reloadTimelines: false)
                }
            }
            return !Task.isCancelled
        } catch {
            if appliedAny {
                _ = try? await core.refreshWidgetSnapshot(reloadTimelines: false)
            }
            // Running out of background time or switching to another Worker is not a sync error worth showing.
            emitState(Task.isCancelled || error is CancellationError ? .offline : .error(error.localizedDescription))
            return false
        }
    }

    /// The pull endpoint, built the same way for real pulls and for the token check so both reach the same route.
    static func pullURL(
        base: URL,
        since: Int64,
        excludeDevice: String?,
        limit: Int,
        historySince: Int64? = nil
    ) -> URL? {
        var components = URLComponents(url: base.appendingPathComponent("v1/sync/pull"), resolvingAgainstBaseURL: false)
        components?.queryItems = [URLQueryItem(name: "since", value: String(since))]
            + (historySince.map { [URLQueryItem(name: "history_since", value: String($0))] } ?? [])
            + (excludeDevice.map { [URLQueryItem(name: "exclude_device", value: $0)] } ?? [])
            + [URLQueryItem(name: "limit", value: String(limit))]
        return components?.url
    }

    /// Whether the Worker turns this token away, asked with a pull past the newest record so no data comes back.
    /// Only an explicit 401/403 counts: being offline or any other answer must not block connecting.
    public func workerRejectsToken(workerURL: String, bearerToken: String) async -> Bool {
        // Stored addresses lose every trailing slash; check the same one the pulls will use.
        var address = workerURL.trimmingCharacters(in: .whitespacesAndNewlines)
        while address.hasSuffix("/") { address.removeLast() }
        guard let base = URL(string: address),
              let url = Self.pullURL(base: base, since: 9_007_199_254_740_991, excludeDevice: nil, limit: 1) else {
            return false
        }
        var req = URLRequest(url: url)
        req.timeoutInterval = 10
        req.setValue("Bearer \(bearerToken.trimmingCharacters(in: .whitespacesAndNewlines))", forHTTPHeaderField: "Authorization")
        guard let (_, response) = try? await session.data(for: req), let http = response as? HTTPURLResponse else {
            return false
        }
        return http.statusCode == 401 || http.statusCode == 403
    }

    /// Checks that a sync service answers at this address. The address may be a typo or someone else's server,
    /// so the token is never sent along.
    public func probeHealth(workerURL: String) async -> Result<Void, Error> {
        do {
            guard let base = URL(string: workerURL.trimmingCharacters(in: .whitespacesAndNewlines)) else {
                throw URLError(.badURL)
            }
            var req = URLRequest(url: base.appendingPathComponent("healthz"))
            req.timeoutInterval = 10
            let (data, response) = try await session.data(for: req)
            guard let httpResp = response as? HTTPURLResponse, (200..<300).contains(httpResp.statusCode) else {
                let code = (response as? HTTPURLResponse)?.statusCode ?? -1
                return .failure(NSError(domain: "SyncCoordinator", code: code, userInfo: [NSLocalizedDescriptionKey: "HTTP \(code)"]))
            }
            struct Health: Decodable { let service: String }
            guard let health = try? JSONDecoder().decode(Health.self, from: data), health.service == "tokenvane-sync-worker" else {
                return .failure(NSError(domain: "SyncCoordinator", code: 0, userInfo: [
                    NSLocalizedDescriptionKey: L10n.tr("settings.diag.not_a_service", default: "这个地址不是 TokenVane 同步服务")
                ]))
            }
            return .success(())
        } catch {
            return .failure(error)
        }
    }

    public func syncExchangeRateNow() async -> Double? {
        if let updated = await fetchAndApplyExchangeRate(nowMs: nil) {
            await onDataUpdated?()
            return updated
        }
        return nil
    }

    private func fetchAndApplyExchangeRate(nowMs: Int64?) async -> Double? {
        let sources: [(String, String)] = [
            ("frankfurter", "https://api.frankfurter.dev/v1/latest?base=USD&symbols=CNY"),
            ("frankfurter", "https://api.frankfurter.app/latest?from=USD&to=CNY"),
            ("open_er", "https://open.er-api.com/v6/latest/USD")
        ]
        for (source, urlString) in sources {
            guard let url = URL(string: urlString) else { continue }
            var req = URLRequest(url: url)
            req.timeoutInterval = 10
            guard let (data, response) = try? await session.data(for: req),
                  let http = response as? HTTPURLResponse,
                  (200..<300).contains(http.statusCode),
                  let rawJSON = String(data: data, encoding: .utf8) else {
                continue
            }
            if let updated = try? await core.applyExchangeRatePayload(source: source, bodyJSON: rawJSON) {
                return updated
            }
        }
        return nil
    }

    @discardableResult
    public func syncExchangeRateIfAuto(nowMs: Int64? = nil) async -> Bool {
        guard let bootstrap = try? await core.getBootstrap(),
              bootstrap.preferences.exchangeRateAuto else {
            return false
        }
        let now = nowMs ?? Int64(Date().timeIntervalSince1970 * 1000)
        if let lastSync = bootstrap.preferences.lastRateSyncAtMs,
           lastSync > 0,
           (now - lastSync) < Self.exchangeRateThrottleMs {
            return false
        }
        return await syncExchangeRateNow() != nil
    }

    @discardableResult
    public func refreshPublicCatalogs(
        force: Bool = false,
        nowMs: Int64? = nil
    ) async -> CatalogRefreshSummary {
        let now = nowMs ?? Int64(Date().timeIntervalSince1970 * 1000)
        let bootstrap = try? await core.getBootstrap()

        func needsSync(_ lastMs: Int64?) -> Bool {
            if force { return true }
            guard let lastMs, lastMs > 0 else { return true }
            return (now - lastMs) >= Self.exchangeRateThrottleMs
        }

        let shouldSyncRate = force || ((bootstrap?.preferences.exchangeRateAuto ?? false) && needsSync(bootstrap?.preferences.lastRateSyncAtMs))
        let shouldSyncPricing = force || ((bootstrap?.preferences.autoSyncPricing ?? false) && needsSync(bootstrap?.preferences.lastPricingSyncAtMs))
        let shouldSyncSubs = force || ((bootstrap?.preferences.autoSyncPricing ?? false) && needsSync(bootstrap?.preferences.lastSubscriptionSyncAtMs))

        async let rateTask: Double? = shouldSyncRate
            ? fetchAndApplyExchangeRate(nowMs: now)
            : nil
        async let pricingTask: UInt64? = shouldSyncPricing
            ? fetchAndApplyPricingCatalog(nowMs: now)
            : nil
        async let subsTask: UInt64? = shouldSyncSubs
            ? fetchAndApplySubscriptionCatalog(nowMs: now)
            : nil

        let (updatedRate, updatedPricing, updatedSubscriptions) = await (rateTask, pricingTask, subsTask)

        if updatedRate != nil || updatedPricing != nil || updatedSubscriptions != nil {
            await onDataUpdated?()
        }
        return CatalogRefreshSummary(
            rateUpdated: updatedRate,
            pricingCount: updatedPricing,
            subscriptionCount: updatedSubscriptions
        )
    }

    private func fetchAndApplyPricingCatalog(nowMs now: Int64) async -> UInt64? {
        let effectiveDate = TokenVaneFormatters.formatDayKey(Date(timeIntervalSince1970: Double(now) / 1000.0))
        let pricingSources: [(String, String)] = [
            ("models_dev", "https://models.dev/api.json"),
            ("litellm", "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json")
        ]
        for (source, urlString) in pricingSources {
            guard let url = URL(string: urlString) else { continue }
            var req = URLRequest(url: url)
            req.timeoutInterval = 20
            guard let (data, response) = try? await session.data(for: req),
                  let http = response as? HTTPURLResponse,
                  (200..<300).contains(http.statusCode),
                  let bodyText = String(data: data, encoding: .utf8),
                  let count = try? await core.applyPricingCatalogPayload(
                      source: source,
                      bodyJSON: bodyText,
                      effectiveDate: effectiveDate,
                      nowMs: now
                  ),
                  count > 0 else {
                continue
            }
            return count
        }
        return nil
    }

    private func fetchAndApplySubscriptionCatalog(nowMs now: Int64) async -> UInt64? {
        let subURLs = [
            "https://asecond001.github.io/ai-subscription-catalog/v1/plans.json",
            "https://cdn.jsdelivr.net/gh/asecond001/ai-subscription-catalog@main/catalog/subscription-plans.json",
            "https://raw.githubusercontent.com/asecond001/ai-subscription-catalog/main/catalog/subscription-plans.json"
        ]
        for urlString in subURLs {
            guard let url = URL(string: urlString) else { continue }
            var req = URLRequest(url: url)
            req.timeoutInterval = 15
            guard let (data, response) = try? await session.data(for: req),
                  let http = response as? HTTPURLResponse,
                  (200..<300).contains(http.statusCode),
                  let bodyText = String(data: data, encoding: .utf8),
                  let count = try? await core.applySubscriptionCatalogPayload(
                      bodyJSON: bodyText,
                      nowMs: now
                  ),
                  count > 0 else {
                continue
            }
            return count
        }
        return nil
    }

    public static func balanceEndpoints(for providerId: String, apiKey: String = "") -> [String] {
        switch providerId {
        case "kimi_code":
            if apiKey.trimmingCharacters(in: .whitespacesAndNewlines).hasPrefix("sk-kimi-") {
                return ["https://api.kimi.com/coding/v1/usages"]
            }
            return [
                "https://api.moonshot.cn/v1/users/me/balance",
                "https://api.moonshot.ai/v1/users/me/balance",
                "https://api.kimi.com/coding/v1/usages"
            ]
        case "deepseek_harness":
            return ["https://api.deepseek.com/user/balance"]
        case "qcode":
            return ["https://api.qcode.cc/api/v1/usage"]
        case "minimax_code":
            return ["https://www.minimaxi.com/v1/token_plan/remains"]
        default:
            return []
        }
    }

    /// MiniMax answers HTTP 200 and puts the rejection in the body.
    static func isKeyRejected(providerId: String, statusCode: Int, body: Data) -> Bool {
        if statusCode == 401 || statusCode == 403 {
            return true
        }
        guard providerId == "minimax_code",
              let root = try? JSONSerialization.jsonObject(with: body) as? [String: Any],
              let baseResp = root["base_resp"] as? [String: Any],
              let code = (baseResp["status_code"] as? NSNumber)?.intValue else {
            return false
        }
        return code == 1004 || code == 2049
    }

    public func refreshOfficialBalance(
        account: PaygAccountDTO,
        bypassCooldown: Bool = false,
        nowMs: Int64? = nil
    ) async throws -> OfficialBalanceApplyResultDTO {
        let now = nowMs ?? Int64(Date().timeIntervalSince1970 * 1000)
        if !bypassCooldown, let lastFetch = lastBalanceFetchAtMs[account.accountId] {
            let elapsed = now - lastFetch
            if elapsed >= 0 && elapsed < Self.balanceCooldownMs {
                let remainingSecs = Int64(ceil(Double(Self.balanceCooldownMs - elapsed) / 1000.0))
                throw NSError(
                    domain: "SyncCoordinator",
                    code: 429,
                    userInfo: [
                        NSLocalizedDescriptionKey: L10n.trFormat(
                            "payg.error.cooldown",
                            default: "请求过于频繁，请 %lld 秒后再试",
                            remainingSecs
                        )
                    ]
                )
            }
        }

        guard !Self.balanceEndpoints(for: account.providerId).isEmpty else {
            throw NSError(
                domain: "SyncCoordinator",
                code: 400,
                userInfo: [
                    NSLocalizedDescriptionKey: L10n.tr(
                        "payg.error.unsupported_provider",
                        default: "此服务商采用手动余额或月度预算追踪"
                    )
                ]
            )
        }

        let keySlot = account.apiKeySlot
        let accountKey = try secrets.loadSecret(account: keySlot)
        // `account` may be an outdated row. Saving stores a new provider before its key, so checking the provider
        // after reading the key guarantees that the two belong together.
        if let saved = try await core.queryPaygAccounts().first(where: { $0.account.accountId == account.accountId }),
           saved.account.providerId != account.providerId {
            throw CancellationError()
        }
        // An answer about a key that was replaced meanwhile says nothing about the account.
        func requireSameKey() throws {
            guard try secrets.loadSecret(account: keySlot) == accountKey else { throw CancellationError() }
        }
        let providerKey = try secrets.loadSecret(account: .providerApiKey(account.providerId))
        guard let apiKey = [accountKey, providerKey]
            .compactMap({ $0?.trimmingCharacters(in: .whitespacesAndNewlines) })
            .first(where: { !$0.isEmpty }) else {
            throw NSError(
                domain: "SyncCoordinator",
                code: 401,
                userInfo: [
                    NSLocalizedDescriptionKey: L10n.tr(
                        "payg.error.missing_key",
                        default: "请先在账户设置中配置 API Key"
                    )
                ]
            )
        }

        let candidates = Self.balanceEndpoints(for: account.providerId, apiKey: apiKey)

        var lastError: Error?
        var rejectedCount = 0
        for endpoint in candidates {
            guard let url = URL(string: endpoint) else { continue }
            var req = URLRequest(url: url)
            req.httpMethod = "GET"
            req.timeoutInterval = 15
            req.setValue("Bearer \(apiKey)", forHTTPHeaderField: "Authorization")
            req.setValue("application/json", forHTTPHeaderField: "Accept")

            do {
                let (data, response) = try await session.data(for: req)
                try requireSameKey()
                guard let http = response as? HTTPURLResponse else {
                    throw URLError(.badServerResponse)
                }
                if Self.isKeyRejected(providerId: account.providerId, statusCode: http.statusCode, body: data) {
                    rejectedCount += 1
                    continue
                }
                let bodyText = String(data: data, encoding: .utf8) ?? ""
                guard (200..<300).contains(http.statusCode) else {
                    throw NSError(
                        domain: "SyncCoordinator",
                        code: http.statusCode,
                        userInfo: [
                            NSLocalizedDescriptionKey: "HTTP \(http.statusCode): \(bodyText.prefix(160))"
                        ]
                    )
                }
                let result = try await core.applyOfficialBalancePayload(
                    providerId: account.providerId,
                    endpoint: endpoint,
                    bodyJSON: bodyText,
                    apiKey: apiKey,
                    nowMs: now
                )
                lastBalanceFetchAtMs[account.accountId] = now
                await onDataUpdated?()
                return result
            } catch let error as CancellationError {
                throw error
            } catch {
                try requireSameKey()
                lastError = error
            }
        }

        // Regional endpoints refuse each other's keys, so only a unanimous refusal means the key is bad.
        if rejectedCount == candidates.count {
            throw ProviderKeyRejectedError()
        }
        throw lastError ?? NSError(
            domain: "SyncCoordinator",
            code: -1,
            userInfo: [
                NSLocalizedDescriptionKey: L10n.tr("payg.error.refresh_failed", default: "刷新余额失败")
            ]
        )
    }

    public func provisionCloudflareWorker(
        workerName: String?,
        cfApiToken: String?,
        cfAccountId: String?,
        bearerToken: String?,
        e2eeEnabled: Bool,
        e2eePassphrase: String?,
        onProgress: (@MainActor (CloudSyncProvisionStep) -> Void)? = nil
    ) async throws -> CloudSyncProvisionOutcome {
        onProgress?(.preparing)

        let explicitCFToken = cfApiToken?.trimmingCharacters(in: .whitespacesAndNewlines)
        let storedCFToken = try secrets.loadSecret(account: .cloudflareApiToken)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedCFToken: String
        if let explicitCFToken, !explicitCFToken.isEmpty {
            try secrets.saveSecret(explicitCFToken, account: .cloudflareApiToken)
            resolvedCFToken = explicitCFToken
        } else if let storedCFToken, !storedCFToken.isEmpty {
            resolvedCFToken = storedCFToken
        } else {
            throw NSError(
                domain: "SyncCoordinator",
                code: 400,
                userInfo: [
                    NSLocalizedDescriptionKey: L10n.tr(
                        "provision.error.missing_cf_token",
                        default: "请填写具备 Workers 编辑权限的 Cloudflare API 令牌"
                    )
                ]
            )
        }

        let explicitBearer = bearerToken?.trimmingCharacters(in: .whitespacesAndNewlines)
        let storedBearer = try secrets.loadSecret(account: .syncBearerToken)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let seedBearer = (explicitBearer?.isEmpty == false ? explicitBearer : nil)
            ?? (storedBearer?.isEmpty == false ? storedBearer : nil)

        let explicitPassphrase = e2eePassphrase?.trimmingCharacters(in: .whitespacesAndNewlines)
        let storedPassphrase = try secrets.loadSecret(account: .e2eePassphrase)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let seedPassphrase: String? = if e2eeEnabled {
            (explicitPassphrase?.isEmpty == false ? explicitPassphrase : nil)
                ?? (storedPassphrase?.isEmpty == false ? storedPassphrase : nil)
        } else {
            nil
        }

        let initialBundle = try await core.buildWorkerUploadBundle(
            workerName: workerName,
            bearerToken: seedBearer,
            e2eeEnabled: e2eeEnabled,
            e2eePassphrase: seedPassphrase,
            includeMigration: true
        )

        onProgress?(.resolvingAccount)

        let accountId: String
        let trimmedExplicitAccount = cfAccountId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !trimmedExplicitAccount.isEmpty {
            let validChars = trimmedExplicitAccount.unicodeScalars.allSatisfy {
                CharacterSet.alphanumerics.contains($0) || $0 == "_" || $0 == "-"
            }
            guard validChars else {
                throw NSError(
                    domain: "SyncCoordinator",
                    code: 400,
                    userInfo: [
                        NSLocalizedDescriptionKey: L10n.tr(
                            "provision.error.invalid_account_id",
                            default: "Cloudflare Account ID 仅支持字母、数字、下划线与连字符"
                        )
                    ]
                )
            }
            accountId = trimmedExplicitAccount
        } else {
            let (_, accJSON) = try await performCloudflareJSON(
                method: "GET",
                urlString: "\(Self.cloudflareApiBase)/accounts?per_page=5",
                token: resolvedCFToken
            )
            let accounts = accJSON["result"] as? [[String: Any]]
            guard let id = (accounts?.first?["id"] as? String)?
                .trimmingCharacters(in: .whitespacesAndNewlines),
                  !id.isEmpty else {
                throw NSError(
                    domain: "SyncCoordinator",
                    code: 400,
                    userInfo: [
                        NSLocalizedDescriptionKey: L10n.tr(
                            "provision.error.account_resolve_failed",
                            default: "请确认 Cloudflare API 令牌具备 Account:Read 与 Workers Scripts:Edit 权限，或手动填入 Account ID"
                        )
                    ]
                )
            }
            accountId = id
        }

        let subdomainURL = "\(Self.cloudflareApiBase)/accounts/\(accountId)/workers/subdomain"
        let (subStatus, subData, _) = try await performCloudflareRaw(
            method: "GET",
            urlString: subdomainURL,
            token: resolvedCFToken
        )

        let subdomain: String
        if (200..<300).contains(subStatus),
           let json = try parseCloudflareSuccessJSON(status: subStatus, data: subData),
           let result = json["result"] as? [String: Any],
           let existing = (result["subdomain"] as? String)?
               .trimmingCharacters(in: .whitespacesAndNewlines),
           !existing.isEmpty {
            subdomain = existing
        } else if subStatus == 404 {
            let suffix = String(
                accountId.lowercased().filter { $0.isASCII && ($0.isLetter || $0.isNumber) }.prefix(8)
            )
            let candidate = "tokenvane-\(suffix)"
            let bodyData = try JSONSerialization.data(withJSONObject: ["subdomain": candidate])
            let (putStatus, putData, _) = try await performCloudflareRaw(
                method: "PUT",
                urlString: subdomainURL,
                token: resolvedCFToken,
                contentType: "application/json",
                body: bodyData
            )
            guard let putJSON = try? parseCloudflareSuccessJSON(status: putStatus, data: putData) else {
                throw NSError(
                    domain: "SyncCoordinator",
                    code: putStatus,
                    userInfo: [
                        NSLocalizedDescriptionKey: L10n.tr(
                            "provision.error.subdomain_required",
                            default: "请先在 Cloudflare 控制台 Workers & Pages 中激活一次默认 workers.dev 子域名后重试"
                        )
                    ]
                )
            }
            let result = putJSON["result"] as? [String: Any]
            let resolved = (result?["subdomain"] as? String)?
                .trimmingCharacters(in: .whitespacesAndNewlines)
            subdomain = (resolved?.isEmpty == false ? resolved! : candidate)
        } else {
            let msg = parseCloudflareErrorText(status: subStatus, data: subData)
            throw NSError(
                domain: "SyncCoordinator",
                code: subStatus,
                userInfo: [NSLocalizedDescriptionKey: msg]
            )
        }

        let settingsURL = "\(Self.cloudflareApiBase)/accounts/\(accountId)/workers/scripts/\(initialBundle.workerName)/settings"
        let (settingsStatus, settingsData, _) = try await performCloudflareRaw(
            method: "GET",
            urlString: settingsURL,
            token: resolvedCFToken
        )
        let alreadyMigrated: Bool = {
            guard settingsStatus == 200,
                  let obj = try? JSONSerialization.jsonObject(with: settingsData) as? [String: Any],
                  let res = obj["result"] as? [String: Any],
                  let tag = res["migration_tag"] as? String else {
                return false
            }
            return !tag.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }()

        onProgress?(.deploying)
        let scriptURL = "\(Self.cloudflareApiBase)/accounts/\(accountId)/workers/scripts/\(initialBundle.workerName)"
        var uploadBundle = initialBundle
        if alreadyMigrated {
            uploadBundle = try await core.buildWorkerUploadBundle(
                workerName: initialBundle.workerName,
                bearerToken: initialBundle.bearerToken,
                e2eeEnabled: initialBundle.e2eeEnabled,
                e2eePassphrase: initialBundle.e2eePassphrase,
                includeMigration: false
            )
        }

        guard let uploadData = Data(base64Encoded: uploadBundle.multipartBodyBase64) else {
            throw NSError(
                domain: "SyncCoordinator",
                code: 500,
                userInfo: [NSLocalizedDescriptionKey: "Invalid worker bundle payload"]
            )
        }

        var (putStatus, putData, putText) = try await performCloudflareRaw(
            method: "PUT",
            urlString: scriptURL,
            token: resolvedCFToken,
            contentType: uploadBundle.contentType,
            body: uploadData
        )

        if !alreadyMigrated && Self.isMigrationPreconditionError(status: putStatus, bodyText: putText) {
            let retryBundle = try await core.buildWorkerUploadBundle(
                workerName: initialBundle.workerName,
                bearerToken: initialBundle.bearerToken,
                e2eeEnabled: initialBundle.e2eeEnabled,
                e2eePassphrase: initialBundle.e2eePassphrase,
                includeMigration: false
            )
            if let retryData = Data(base64Encoded: retryBundle.multipartBodyBase64) {
                (putStatus, putData, putText) = try await performCloudflareRaw(
                    method: "PUT",
                    urlString: scriptURL,
                    token: resolvedCFToken,
                    contentType: retryBundle.contentType,
                    body: retryData
                )
            }
        }
        _ = try parseCloudflareSuccessJSON(status: putStatus, data: putData)

        onProgress?(.enablingSubdomain)
        let enableURL = "\(Self.cloudflareApiBase)/accounts/\(accountId)/workers/scripts/\(initialBundle.workerName)/subdomain"
        let enableBody = try JSONSerialization.data(withJSONObject: ["enabled": true])
        _ = try await performCloudflareJSON(
            method: "POST",
            urlString: enableURL,
            token: resolvedCFToken,
            contentType: "application/json",
            body: enableBody
        )

        let workerURL = "https://\(initialBundle.workerName).\(subdomain).workers.dev"

        onProgress?(.initialSync)
        try await changingConnection {
            try await core.saveSyncConnection(
                enabled: true,
                workerURL: workerURL,
                bearerToken: initialBundle.bearerToken,
                e2eeEnabled: initialBundle.e2eeEnabled,
                passphrase: initialBundle.e2eeEnabled ? initialBundle.e2eePassphrase ?? "" : "",
                secrets: secrets
            )
        }
        let initialSyncOK = await pullIncremental()
        let pairingURI = DesktopPairingPayload.makePairingURI(
            url: workerURL,
            token: initialBundle.bearerToken,
            e2ee: initialBundle.e2eeEnabled,
            key: initialBundle.e2eePassphrase
        ) ?? ""

        return CloudSyncProvisionOutcome(
            workerName: initialBundle.workerName,
            workerURL: workerURL,
            bearerToken: initialBundle.bearerToken,
            e2eeEnabled: initialBundle.e2eeEnabled,
            e2eePassphrase: initialBundle.e2eePassphrase,
            pairingURI: pairingURI,
            initialSyncOK: initialSyncOK
        )
    }

    private static func isMigrationPreconditionError(status: Int, bodyText: String) -> Bool {
        guard !(200..<300).contains(status) else { return false }
        let lower = bodyText.lowercased()
        return bodyText.contains("10079") || lower.contains("migration") || lower.contains("already")
    }

    private func performCloudflareRaw(
        method: String,
        urlString: String,
        token: String,
        contentType: String? = nil,
        body: Data? = nil
    ) async throws -> (status: Int, data: Data, text: String) {
        guard let url = URL(string: urlString) else {
            throw URLError(.badURL)
        }
        var req = URLRequest(url: url)
        req.httpMethod = method
        req.timeoutInterval = 30
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        if let contentType {
            req.setValue(contentType, forHTTPHeaderField: "Content-Type")
        }
        req.httpBody = body

        let (data, response) = try await session.data(for: req)
        let status = (response as? HTTPURLResponse)?.statusCode ?? -1
        let text = String(data: data, encoding: .utf8) ?? ""
        return (status, data, text)
    }

    private func performCloudflareJSON(
        method: String,
        urlString: String,
        token: String,
        contentType: String? = nil,
        body: Data? = nil
    ) async throws -> (Int, [String: Any]) {
        let (status, data, _) = try await performCloudflareRaw(
            method: method,
            urlString: urlString,
            token: token,
            contentType: contentType,
            body: body
        )
        guard let json = try parseCloudflareSuccessJSON(status: status, data: data) else {
            throw NSError(
                domain: "SyncCoordinator",
                code: status,
                userInfo: [NSLocalizedDescriptionKey: parseCloudflareErrorText(status: status, data: data)]
            )
        }
        return (status, json)
    }

    private func parseCloudflareSuccessJSON(status: Int, data: Data) throws -> [String: Any]? {
        guard (200..<300).contains(status) else {
            throw NSError(
                domain: "SyncCoordinator",
                code: status,
                userInfo: [NSLocalizedDescriptionKey: parseCloudflareErrorText(status: status, data: data)]
            )
        }
        guard let json = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            return nil
        }
        if let success = json["success"] as? Bool, !success {
            throw NSError(
                domain: "SyncCoordinator",
                code: status,
                userInfo: [NSLocalizedDescriptionKey: parseCloudflareErrorText(status: status, data: data)]
            )
        }
        return json
    }

    private func parseCloudflareErrorText(status: Int, data: Data) -> String {
        if let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let errors = json["errors"] as? [[String: Any]],
           let first = errors.first {
            let msg = (first["message"] as? String) ?? "Cloudflare API 请求异常"
            if let code = first["code"] as? Int {
                return "HTTP \(status): [\(code)] \(msg)"
            }
            return "HTTP \(status): \(msg)"
        }
        let raw = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if raw.isEmpty {
            return "HTTP \(status)"
        }
        return "HTTP \(status): \(String(raw.prefix(200)))"
    }

    private func startNetworkMonitor() {
        // `@Sendable` keeps this handler nonisolated: the system calls it on a background queue, and a
        // MainActor-inferred closure would trip Swift 6's runtime isolation check (dispatch_assert_queue crash).
        pathMonitor.pathUpdateHandler = { @Sendable [weak self] path in
            let satisfied = path.status == .satisfied
            Task { @MainActor [weak self] in
                guard let self else { return }
                let wasOffline = !self.isNetworkSatisfied
                self.isNetworkSatisfied = satisfied
                guard satisfied, self.isForeground else { return }
                if wasOffline, let target = self.liveTarget, !self.isLiveConnected {
                    // Restart the live channel immediately instead of sitting in exponential backoff.
                    self.liveTarget = nil
                    self.updateLiveChannel(target)
                }
                await self.pullIncremental(silent: true)
            }
        }
        pathMonitor.start(queue: monitorQueue)
    }

    public func updateNextResetHint(earliestResetMs: Int64?) {
        nextResetHintMs = earliestResetMs
    }

    private func scheduleBackgroundRefresh() {
        let request = BGAppRefreshTaskRequest(identifier: AppGroupPaths.syncRefreshTaskIdentifier)
        let now = Date()
        let defaultDate = now.addingTimeInterval(15 * 60)
        if let hintMs = nextResetHintMs {
            let resetDate = Date(timeIntervalSince1970: Double(hintMs) / 1000.0).addingTimeInterval(30)
            let floorDate = now.addingTimeInterval(60)
            if resetDate > now && resetDate < defaultDate {
                request.earliestBeginDate = max(floorDate, resetDate)
            } else {
                request.earliestBeginDate = defaultDate
            }
        } else {
            request.earliestBeginDate = defaultDate
        }
        try? BGTaskScheduler.shared.submit(request)
    }

    private func handleBackgroundRefresh(_ task: BGAppRefreshTask) {
        // Queue the next wake-up first: if this run is cut short, the chain of background syncs survives.
        scheduleBackgroundRefresh()

        let box = UncheckedSendableBox(value: task)
        let completion = BackgroundTaskCompletion { @Sendable success in
            box.value.setTaskCompleted(success: success)
        }
        let waiter = UUID()
        let workTask = Task { @MainActor [weak self] in
            // Time may already have run out before this got its turn.
            guard let self, !Task.isCancelled else {
                completion.finish(success: false)
                return
            }
            let ok = await self.pullInBackground(waiter: waiter, silent: false)
            guard !Task.isCancelled else { return }
            if ok {
                UserDefaults.standard.set(
                    Int64(Date().timeIntervalSince1970 * 1000),
                    forKey: Self.lastBackgroundSyncKey
                )
            } else {
                await self.onBackgroundSyncCompleted?()
                guard !Task.isCancelled else { return }
            }
            // Re-submit with the reset times this pull just learned.
            self.scheduleBackgroundRefresh()
            await self.core.checkpointForSuspend()
            completion.finish(success: ok)
        }
        task.expirationHandler = { @Sendable [weak self] in
            workTask.cancel()
            // Answer right away: overrunning the deadline makes iOS wake the app less often.
            completion.finish(success: false)
            // The pull runs in its own shared task, so cancelling only `workTask` would leave it running.
            Task { @MainActor [weak self] in
                self?.backgroundTimeExpired(waiter: waiter)
            }
        }
    }
}
