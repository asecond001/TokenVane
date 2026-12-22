import Foundation
@preconcurrency import TokenVaneCore
import UIKit
import WidgetKit

public struct SyncIngestOutcomeDTO: Equatable, Sendable {
    public let itemsReceived: UInt64
    public let envelopesApplied: UInt64
    public let hourlyBucketsApplied: UInt64
    public let subscriptionSnapshotsApplied: UInt64
    public let paygSnapshotsApplied: UInt64
    public let nextSinceMs: Int64
    public let serverSeqMs: Int64
    public let hasMore: Bool
    public let appliedDeviceIds: [String]

    public init(
        itemsReceived: UInt64,
        envelopesApplied: UInt64,
        hourlyBucketsApplied: UInt64,
        subscriptionSnapshotsApplied: UInt64,
        paygSnapshotsApplied: UInt64 = 0,
        nextSinceMs: Int64,
        serverSeqMs: Int64,
        hasMore: Bool,
        appliedDeviceIds: [String]
    ) {
        self.itemsReceived = itemsReceived
        self.envelopesApplied = envelopesApplied
        self.hourlyBucketsApplied = hourlyBucketsApplied
        self.subscriptionSnapshotsApplied = subscriptionSnapshotsApplied
        self.paygSnapshotsApplied = paygSnapshotsApplied
        self.nextSinceMs = nextSinceMs
        self.serverSeqMs = serverSeqMs
        self.hasMore = hasMore
        self.appliedDeviceIds = appliedDeviceIds
    }
}

public actor CoreClientActor {
    private let engine: MobileCoreEngine
    private let snapshotURL: URL?
    private let encoder = JSONEncoder()
    private let decoder = JSONDecoder()
    /// Cached Worker URL so live messages & pull pages verify the active Worker without a full bootstrap query.
    private var cachedWorkerURL: String??
    /// Last written widget snapshot for disk write dedup, and last reloaded snapshot for WidgetKit budget.
    private var lastWrittenWidgetSnapshot: WidgetDashboardSnapshot?
    private var lastReloadedWidgetSnapshot: WidgetDashboardSnapshot?

    public init(dbPath: String, localDeviceName: String = "iPhone", snapshotURL: URL? = nil) throws {
        self.engine = try MobileCoreEngine.open(dbPath: dbPath, localDeviceName: localDeviceName)
        self.snapshotURL = snapshotURL
    }

    @MainActor
    public static func openDefault() throws -> CoreClientActor {
        let dbURL = try AppGroupPaths.databaseFileURL()
        return try CoreClientActor(dbPath: dbURL.path, localDeviceName: UIDevice.current.name, snapshotURL: nil)
    }

    private static var currentTzOffsetMinutes: Int32 {
        Int32(TimeZone.current.secondsFromGMT() / 60)
    }

    private static func nowMs() -> Int64 {
        Int64(Date().timeIntervalSince1970 * 1000)
    }

    public func getBootstrap(nowMs: Int64? = nil) throws -> MobileBootstrapStateDTO {
        let raw = try engine.getBootstrapJson(
            nowMs: nowMs ?? Self.nowMs(),
            tzOffsetMinutes: Self.currentTzOffsetMinutes
        )
        let dto: MobileBootstrapStateDTO = try decodeJSON(raw)
        cachedWorkerURL = .some(dto.syncConfig.workerUrl)
        return dto
    }

    private func currentWorkerURL() throws -> String? {
        if let cached = cachedWorkerURL {
            return cached
        }
        return try getBootstrap().syncConfig.workerUrl
    }

    /// - Parameter workerURL: the Worker that answered. Its position must not be stored once another Worker is
    ///   configured: the new one's older records would be skipped for good.
    @discardableResult
    public func ingestPullResponse(
        bodyJSON: String,
        e2eePassphrase: String?,
        workerURL: String? = nil,
        nowMs: Int64? = nil,
        refreshSnapshot: Bool = true
    ) async throws -> SyncIngestOutcomeDTO {
        try await withBackgroundTime {
            try storePullResponse(
                bodyJSON: bodyJSON,
                e2eePassphrase: e2eePassphrase,
                workerURL: workerURL,
                nowMs: nowMs,
                refreshSnapshot: refreshSnapshot
            )
        }
    }

    /// Stores one item of the live channel. Widgets follow with the next regular sync.
    /// - Returns: whether it was newer than what is known of that device.
    func ingestLiveItem(_ itemJSON: String, e2eePassphrase: String?, workerURL: String) async throws -> Bool {
        try await withBackgroundTime {
            guard try currentWorkerURL() == workerURL else { return false }
            return try engine.ingestLiveItemJson(
                itemJson: itemJSON, e2eePassphrase: e2eePassphrase, nowMs: Self.nowMs()
            )
        }
    }

    /// Keeps the app from being suspended in the middle of a write. `work` has no suspension point, so the
    /// configuration cannot change while it runs.
    private func withBackgroundTime<T>(_ work: () throws -> T) async rethrows -> T {
        let rawTaskID = await MainActor.run {
            UIApplication.shared.beginBackgroundTask(withName: "tokenvane.ingest", expirationHandler: nil).rawValue
        }
        defer {
            let invalidRaw = UIBackgroundTaskIdentifier.invalid.rawValue
            if rawTaskID != invalidRaw {
                Task { @MainActor in
                    UIApplication.shared.endBackgroundTask(UIBackgroundTaskIdentifier(rawValue: rawTaskID))
                }
            }
        }
        return try work()
    }

    private func storePullResponse(
        bodyJSON: String,
        e2eePassphrase: String?,
        workerURL: String?,
        nowMs: Int64? = nil,
        refreshSnapshot: Bool = true
    ) throws -> SyncIngestOutcomeDTO {
        if let workerURL, try currentWorkerURL() != workerURL {
            throw CancellationError()
        }
        let outcome = try engine.ingestPullResponseJson(
            pullBodyJson: bodyJSON,
            e2eePassphrase: e2eePassphrase,
            nowMs: nowMs ?? Self.nowMs()
        )
        if refreshSnapshot {
            _ = try? refreshWidgetSnapshot(reloadTimelines: false)
        }
        return SyncIngestOutcomeDTO(
            itemsReceived: outcome.itemsReceived,
            envelopesApplied: outcome.envelopesApplied,
            hourlyBucketsApplied: outcome.hourlyBucketsApplied,
            subscriptionSnapshotsApplied: outcome.subscriptionSnapshotsApplied,
            paygSnapshotsApplied: outcome.paygSnapshotsApplied,
            nextSinceMs: outcome.nextSinceMs,
            serverSeqMs: outcome.serverSeqMs,
            hasMore: outcome.hasMore,
            appliedDeviceIds: outcome.appliedDeviceIds
        )
    }

    public func queryOverview(filter: AnalyticsFilterDTO) throws -> OverviewReportDTO {
        let filterJSON = try encodeJSON(filter)
        let raw = try engine.queryOverviewJson(filterJson: filterJSON, nowMs: Self.nowMs())
        return try decodeJSON(raw)
    }

    public func queryTrends(query: TrendsQueryDTO) throws -> TrendsReportDTO {
        let queryJSON = try encodeJSON(query)
        let raw = try engine.queryTrendsJson(queryJson: queryJSON)
        return try decodeJSON(raw)
    }

    public func queryTrendsWithPrevious(
        query: TrendsQueryDTO,
        previousFilter: AnalyticsFilterDTO?
    ) throws -> (current: TrendsReportDTO, previous: TrendsReportDTO?) {
        let current = try queryTrends(query: query)
        guard let previousFilter else {
            return (current, nil)
        }
        let prevQuery = TrendsQueryDTO(
            filter: previousFilter,
            granularity: current.effectiveGranularity,
            dimension: query.dimension
        )
        let previous = try? queryTrends(query: prevQuery)
        return (current, previous)
    }

    public func queryMonthly(query: MonthlyQueryDTO) throws -> MonthlyReportDTO {
        let queryJSON = try encodeJSON(query)
        let raw = try engine.queryMonthlyJson(queryJson: queryJSON)
        return try decodeJSON(raw)
    }

    public func queryModelsPricing(filter: AnalyticsFilterDTO) throws -> ModelStatsReportDTO {
        let filterJSON = try encodeJSON(filter)
        let raw = try engine.queryModelsPricingJson(filterJson: filterJSON)
        return try decodeJSON(raw)
    }

    public func querySpeedLatency(filter: AnalyticsFilterDTO) throws -> SpeedLatencyReportDTO {
        let filterJSON = try encodeJSON(filter)
        let raw = try engine.querySpeedLatencyJson(filterJson: filterJSON)
        return try decodeJSON(raw)
    }

    public func queryRemoteSubscriptions() throws -> [RemoteSubscriptionSnapshotDTO] {
        let raw = try engine.queryRemoteSubscriptionsJson()
        return try decodeJSON(raw)
    }

    public func exportMonthlyReport(query: MonthlyQueryDTO, format: String) throws -> String {
        let queryJSON = try encodeJSON(query)
        return try engine.exportMonthlyReport(queryJson: queryJSON, format: format)
    }

    @discardableResult
    public func updatePreferences(_ patch: MobilePreferencesPatchDTO) throws -> AppPreferencesDTO {
        let patchJSON = try encodeJSON(patch)
        let raw = try engine.updateMobilePreferencesJson(patchJson: patchJSON, nowMs: Self.nowMs())
        let prefs: AppPreferencesDTO = try decodeJSON(raw)
        _ = try? refreshWidgetSnapshot(reloadTimelines: false)
        return prefs
    }

    /// Configuration and credentials of one Worker, read in a single step. Together with `saveSyncConnection`,
    /// which runs on the same actor, this keeps one Worker's token from being sent to another. The token is nil
    /// while sync is off or incomplete.
    func syncConnection(
        secrets: SecretStoring
    ) throws -> (bootstrap: MobileBootstrapStateDTO, token: String?, passphrase: String?) {
        let bootstrap = try getBootstrap()
        guard bootstrap.syncConfig.enabled, bootstrap.syncConfig.workerUrl != nil else { return (bootstrap, nil, nil) }
        return (
            bootstrap,
            try secrets.loadSecret(account: .syncBearerToken),
            try secrets.loadSecret(account: .e2eePassphrase)
        )
    }

    /// Switches configuration and credentials in a single step. A blank token or passphrase keeps the saved one,
    /// but only for the same Worker (and the passphrase only while encryption stays on). Old secrets are out of the
    /// way before the address changes, so no failure can leave them with a foreign Worker.
    func saveSyncConnection(
        enabled: Bool,
        workerURL: String?,
        bearerToken: String,
        e2eeEnabled: Bool,
        passphrase: String,
        secrets: SecretStoring
    ) throws {
        let token = bearerToken.trimmingCharacters(in: .whitespacesAndNewlines)
        let previousToken = try secrets.loadSecret(account: .syncBearerToken)
        let previousURL = try currentWorkerURL()
        // Same clean-up as the core applies before storing the address.
        var newURL = workerURL?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        while newURL.hasSuffix("/") { newURL.removeLast() }
        let switchesWorker = !newURL.isEmpty && newURL != previousURL
        let replacesToken = token.isEmpty ? switchesWorker : token != previousToken
        // With encryption off the passphrase field is hidden, so whatever it still holds is ignored. A passphrase
        // kept from another Worker would upload data the devices there cannot read, so switching always removes it
        // first and only a passphrase given now is written once the new address is stored.
        let dropsPassphrase = !e2eeEnabled || switchesWorker
        let newPassphrase = e2eeEnabled && !passphrase.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? passphrase : nil

        // Everything removed so far, to put back while the old address is still the stored one.
        var removed: [(account: KeychainSecretAccount, value: String)] = []
        func restoreRemoved() {
            for item in removed {
                try? secrets.saveSecret(item.value, account: item.account)
            }
        }
        do {
            if replacesToken {
                try secrets.deleteSecret(account: .syncBearerToken)
                if let previousToken { removed.append((.syncBearerToken, previousToken)) }
            }
            if dropsPassphrase, let previousPassphrase = try secrets.loadSecret(account: .e2eePassphrase) {
                try secrets.deleteSecret(account: .e2eePassphrase)
                removed.append((.e2eePassphrase, previousPassphrase))
            }
        } catch {
            restoreRemoved()
            throw error
        }
        do {
            try updateSyncConfig(enabled: enabled, workerURL: workerURL, e2eeEnabled: e2eeEnabled)
        } catch {
            // The core may have stored the new address and failed afterwards; restore only when the
            // stored address is confirmed to be the old one.
            if let state = try? getBootstrap(), state.syncConfig.workerUrl == previousURL {
                restoreRemoved()
            }
            throw error
        }
        if let newPassphrase {
            try secrets.saveSecret(newPassphrase, account: .e2eePassphrase)
        }
        if replacesToken {
            // Stores nothing when blank.
            try secrets.saveSecret(token, account: .syncBearerToken)
        }
    }

    @discardableResult
    public func updateSyncConfig(enabled: Bool, workerURL: String?, e2eeEnabled: Bool) throws -> SyncConfigStateDTO {
        let raw = try engine.updateSyncConfig(
            enabled: enabled,
            workerUrl: workerURL,
            e2eeEnabled: e2eeEnabled,
            nowMs: Self.nowMs()
        )
        let state: SyncConfigStateDTO = try decodeJSON(raw)
        cachedWorkerURL = .some(state.workerUrl)
        return state
    }

    @discardableResult
    public func resetSyncWatermark() throws -> SyncConfigStateDTO {
        let raw = try engine.resetSyncWatermark(nowMs: Self.nowMs())
        let state: SyncConfigStateDTO = try decodeJSON(raw)
        lastWrittenWidgetSnapshot = nil
        lastReloadedWidgetSnapshot = nil
        _ = try? refreshWidgetSnapshot(reloadTimelines: false)
        return state
    }

    @discardableResult
    public func applyExchangeRatePayload(source: String, bodyJSON: String) throws -> Double {
        let updated = try engine.applyExchangeRatePayload(source: source, bodyJson: bodyJSON, nowMs: Self.nowMs())
        _ = try? refreshWidgetSnapshot(reloadTimelines: false)
        return updated
    }

    @discardableResult
    public func applyPricingCatalogPayload(
        source: String,
        bodyJSON: String,
        effectiveDate: String,
        nowMs: Int64? = nil
    ) throws -> UInt64 {
        try engine.applyPricingCatalogPayload(
            source: source,
            bodyJson: bodyJSON,
            effectiveDate: effectiveDate,
            nowMs: nowMs ?? Self.nowMs()
        )
    }

    @discardableResult
    public func applySubscriptionCatalogPayload(bodyJSON: String, nowMs: Int64? = nil) throws -> UInt64 {
        try engine.applySubscriptionCatalogPayload(
            bodyJson: bodyJSON,
            nowMs: nowMs ?? Self.nowMs()
        )
    }

    public func upsertModelPricing(_ entry: ModelPricingEntryDTO) throws {
        let json = try encodeJSON(entry)
        try engine.upsertModelPricingJson(entryJson: json)
    }

    public func deleteModelPricingOverride(modelPattern: String) throws {
        try engine.deleteModelPricingOverride(modelPattern: modelPattern)
    }

    public func queryPaygAccounts(nowMs: Int64? = nil) throws -> [PaygAccountStatusDTO] {
        let raw = try engine.queryPaygAccountsJson(
            nowMs: nowMs ?? Self.nowMs(),
            tzOffsetMinutes: Self.currentTzOffsetMinutes
        )
        return try decodeJSON(raw)
    }

    public func upsertPaygAccount(_ account: PaygAccountDTO) throws {
        let json = try encodeJSON(account)
        try engine.upsertPaygAccountJson(accountJson: json)
    }

    public func deletePaygAccount(accountId: String) throws {
        try engine.deletePaygAccount(accountId: accountId)
    }

    public func invalidateProviderApiKeyChange(
        providerId: String,
        newApiKey: String?,
        purgeAutoPayg: Bool = true
    ) throws {
        try engine.invalidateProviderApiKeyChange(
            providerId: providerId,
            newApiKey: newApiKey,
            purgeAutoPayg: purgeAutoPayg
        )
    }

    @discardableResult
    public func applyOfficialBalancePayload(
        providerId: String,
        endpoint: String,
        bodyJSON: String,
        apiKey: String? = nil,
        nowMs: Int64? = nil
    ) throws -> OfficialBalanceApplyResultDTO {
        let raw = try engine.applyOfficialBalancePayloadJson(
            providerId: providerId,
            endpoint: endpoint,
            bodyJson: bodyJSON,
            apiKey: apiKey,
            nowMs: nowMs ?? Self.nowMs()
        )
        return try decodeJSON(raw)
    }

    public func listSubscriptionTemplates(nowMs: Int64? = nil) throws -> [SubscriptionPlanTemplateDTO] {
        let raw = try engine.listSubscriptionTemplatesJson(nowMs: nowMs ?? Self.nowMs())
        return try decodeJSON(raw)
    }

    public func queryLocalSubscriptions(nowMs: Int64? = nil) throws -> [SubscriptionPlanStatusDTO] {
        let raw = try engine.queryLocalSubscriptionsJson(
            nowMs: nowMs ?? Self.nowMs(),
            tzOffsetMinutes: Self.currentTzOffsetMinutes
        )
        return try decodeJSON(raw)
    }

    public func upsertSubscriptionPlan(_ plan: SubscriptionPlanDTO) throws {
        let json = try encodeJSON(plan)
        try engine.upsertSubscriptionPlanJson(planJson: json)
    }

    public func setSubscriptionPlanEnabled(planId: String, enabled: Bool) throws {
        try engine.setSubscriptionPlanEnabled(planId: planId, enabled: enabled)
    }

    public func deleteSubscriptionPlan(planId: String) throws {
        try engine.deleteSubscriptionPlan(planId: planId)
    }

    public func buildWorkerUploadBundle(
        workerName: String? = nil,
        bearerToken: String? = nil,
        e2eeEnabled: Bool = false,
        e2eePassphrase: String? = nil,
        includeMigration: Bool = true
    ) throws -> CloudflareWorkerUploadBundleDTO {
        let raw = try engine.buildWorkerUploadBundleJson(
            workerName: workerName,
            bearerToken: bearerToken,
            e2eeEnabled: e2eeEnabled,
            e2eePassphrase: e2eePassphrase,
            includeMigration: includeMigration
        )
        return try decodeJSON(raw)
    }

    /// Writes the < 8 KB App Group snapshot. Intermediate writes (preference patches,
    /// standalone pulls) pass `reloadTimelines: false`; `AppStore` asks WidgetKit to reload
    /// once per refresh cycle, and skips redundant reloads when visible fields are unchanged.
    @discardableResult
    public func refreshWidgetSnapshot(reloadTimelines: Bool = true) throws -> WidgetDashboardSnapshot {
        let raw = try engine.buildWidgetSnapshotJson(
            nowMs: Self.nowMs(),
            tzOffsetMinutes: Self.currentTzOffsetMinutes
        )
        let rawData = Data(raw.utf8)
        let snapshot: WidgetDashboardSnapshot = try decoder.decode(WidgetDashboardSnapshot.self, from: rawData)
        let needsWrite = lastWrittenWidgetSnapshot.map { !$0.semanticallyEquals(snapshot) } ?? true
        if needsWrite {
            try AppGroupPaths.writeWidgetSnapshotData(rawData, to: snapshotURL)
            lastWrittenWidgetSnapshot = snapshot
        }
        if reloadTimelines {
            let needsReload = lastReloadedWidgetSnapshot.map { !$0.semanticallyEquals(snapshot) } ?? true
            if needsReload {
                WidgetCenter.shared.reloadAllTimelines()
                lastReloadedWidgetSnapshot = snapshot
            }
        }
        return snapshot
    }

    /// Today's figures across all devices and providers, whatever the pages are filtered to.
    public func buildWidgetSnapshot() throws -> WidgetDashboardSnapshot {
        let raw = try engine.buildWidgetSnapshotJson(
            nowMs: Self.nowMs(),
            tzOffsetMinutes: Self.currentTzOffsetMinutes
        )
        return try decodeJSON(raw)
    }

    public func checkpointForSuspend() {
        try? engine.checkpointForSuspend()
    }

    private func encodeJSON<T: Encodable>(_ value: T) throws -> String {
        let data = try encoder.encode(value)
        guard let str = String(data: data, encoding: .utf8) else {
            throw NSError(domain: "TokenVaneCore", code: 1, userInfo: [NSLocalizedDescriptionKey: "Failed to encode JSON"])
        }
        return str
    }

    private func decodeJSON<T: Decodable>(_ raw: String) throws -> T {
        guard let data = raw.data(using: .utf8) else {
            throw NSError(domain: "TokenVaneCore", code: 2, userInfo: [NSLocalizedDescriptionKey: "Invalid UTF-8 JSON"])
        }
        return try decoder.decode(T.self, from: data)
    }
}
