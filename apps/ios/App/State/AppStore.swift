import Foundation
import Observation
import SwiftUI

public struct CustomTimeRangeState: Equatable, Sendable {
    public var startDate: Date
    public var endDate: Date
    public var isPrecise: Bool
    public var startMs: Int64?
    public var endMs: Int64?

    public init(
        startDate: Date,
        endDate: Date,
        isPrecise: Bool = false,
        startMs: Int64? = nil,
        endMs: Int64? = nil
    ) {
        self.startDate = startDate
        self.endDate = endDate
        self.isPrecise = isPrecise
        self.startMs = startMs
        self.endMs = endMs
    }
}

public enum TimeRangePreset: String, CaseIterable, Identifiable, Sendable {
    case today
    case sevenDays
    case thirtyDays
    case month
    case all
    case custom

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .today: return L10n.tr("range.today", default: "今日")
        case .sevenDays: return L10n.tr("range.7d", default: "7日")
        case .thirtyDays: return L10n.tr("range.30d", default: "30日")
        case .month: return L10n.tr("range.month", default: "本月")
        case .all: return L10n.tr("range.all", default: "全部")
        case .custom: return L10n.tr("range.custom", default: "自定义")
        }
    }

    public var supportsPreviousComparison: Bool {
        switch self {
        case .today, .sevenDays, .thirtyDays, .month: return true
        case .all, .custom: return false
        }
    }

    public func makeFilter(
        providerId: String?,
        deviceId: String?,
        customRange: CustomTimeRangeState? = nil,
        now: Date = Date()
    ) -> AnalyticsFilterDTO {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let cal = Calendar.current
        let tzOffset = Int32(TimeZone.current.secondsFromGMT(for: now) / 60)
        let todayStart = cal.startOfDay(for: now)
        let startMs: Int64
        let endMs: Int64

        switch self {
        case .today:
            startMs = Int64(todayStart.timeIntervalSince1970 * 1000)
            endMs = nowMs
        case .sevenDays:
            let startDate = cal.date(byAdding: .day, value: -6, to: todayStart) ?? now.addingTimeInterval(-6 * 86_400)
            startMs = Int64(startDate.timeIntervalSince1970 * 1000)
            endMs = Self.endOfDayMs(for: now, calendar: cal)
        case .thirtyDays:
            let startDate = cal.date(byAdding: .day, value: -29, to: todayStart) ?? now.addingTimeInterval(-29 * 86_400)
            startMs = Int64(startDate.timeIntervalSince1970 * 1000)
            endMs = Self.endOfDayMs(for: now, calendar: cal)
        case .month:
            let comps = cal.dateComponents([.year, .month], from: now)
            let startDate = cal.date(from: comps) ?? todayStart
            startMs = Int64(startDate.timeIntervalSince1970 * 1000)
            endMs = Self.endOfDayMs(for: now, calendar: cal)
        case .all:
            startMs = 0
            endMs = nowMs
        case .custom:
            if let customRange, customRange.isPrecise, let preciseStart = customRange.startMs {
                let rawEnd = customRange.endMs ?? nowMs
                startMs = min(preciseStart, rawEnd)
                endMs = max(preciseStart, rawEnd)
            } else if let customRange {
                let d1 = cal.startOfDay(for: customRange.startDate)
                let d2 = cal.startOfDay(for: customRange.endDate)
                let firstDay = min(d1, d2)
                let lastDay = max(d1, d2)
                startMs = Int64(firstDay.timeIntervalSince1970 * 1000)
                endMs = Self.endOfDayMs(for: lastDay, calendar: cal)
            } else {
                let startDate = cal.date(byAdding: .day, value: -6, to: todayStart) ?? now.addingTimeInterval(-6 * 86_400)
                startMs = Int64(startDate.timeIntervalSince1970 * 1000)
                endMs = Self.endOfDayMs(for: now, calendar: cal)
            }
        }

        return AnalyticsFilterDTO(
            startMs: startMs,
            endMs: endMs,
            providerId: providerId,
            deviceId: deviceId,
            tzOffsetMinutes: tzOffset,
            allTime: self == .all
        )
    }

    private static func endOfDayMs(for date: Date, calendar: Calendar) -> Int64 {
        let dayStart = calendar.startOfDay(for: date)
        let nextDay = calendar.date(byAdding: .day, value: 1, to: dayStart) ?? dayStart.addingTimeInterval(86_400)
        return Int64(nextDay.timeIntervalSince1970 * 1000) - 1
    }
}

public enum TrendMetricMode: String, CaseIterable, Identifiable, Sendable {
    case tokens
    case cost
    case cacheHit = "cache_hit"
    case requests

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .tokens: return L10n.tr("trends.metric.tokens", default: "Token 用量")
        case .cost: return L10n.tr("trends.metric.cost", default: "费用")
        case .cacheHit: return L10n.tr("trends.metric.cache_hit", default: "命中率")
        case .requests: return L10n.tr("trends.metric.requests", default: "请求")
        }
    }
}

public enum TrendChartStyleMode: String, CaseIterable, Identifiable, Sendable {
    case line
    case bar

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .line: return L10n.tr("trends.style.line", default: "折线")
        case .bar: return L10n.tr("trends.style.bar", default: "柱状")
        }
    }
}

public enum AnalyticsSubMode: String, CaseIterable, Identifiable, Sendable {
    case trends
    case monthly

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .trends: return L10n.tr("analytics.mode.trends", default: "趋势")
        case .monthly: return L10n.tr("analytics.mode.monthly", default: "统计")
        }
    }
}

public enum MainTab: String, CaseIterable, Identifiable, Hashable, Sendable {
    case overview
    case analytics
    case models
    case quotas
    case settings

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .overview: return L10n.tr("tab.overview", default: "概览")
        case .analytics: return L10n.tr("tab.analytics", default: "趋势")
        case .models: return L10n.tr("tab.models", default: "模型")
        case .quotas: return L10n.tr("tab.quotas", default: "订阅")
        case .settings: return L10n.tr("tab.settings", default: "设置")
        }
    }

    public var systemImage: String {
        switch self {
        case .overview: return "gauge.with.dots.needle.33percent"
        case .analytics: return "chart.bar.xaxis"
        case .models: return "square.stack.3d.up"
        case .quotas: return "creditcard"
        case .settings: return "gearshape"
        }
    }
}

public struct LiveActivityFeedback: Equatable, Sendable {
    public let message: String
    public let canOpenSettings: Bool

    public init(message: String, canOpenSettings: Bool) {
        self.message = message
        self.canOpenSettings = canOpenSettings
    }
}

public struct QuotaResetBanner: Equatable, Hashable, Sendable {
    public let text: String
    public let kind: QuotaResetKind

    public init(text: String, kind: QuotaResetKind = .scheduled) {
        self.text = text
        self.kind = kind
    }
}

@Observable
@MainActor
public final class AppStore {
    private static let manualRateDraftKey = "tokenvane.manual_usd_to_cny_rate_draft"
    private static let themeAccentHexKey = "tokenvane.theme.accent_hex"
    private static let rejectedPaygKeysKey = "tokenvane.payg.rejected_key_account_ids"

    let appearance: WorkspaceAppearance
    public var selectedTab: MainTab = .overview
    public var selectedAnalyticsSubMode: AnalyticsSubMode = .trends
    public var selectedDeviceId: String? = nil
    public var selectedProviderId: String? = nil
    public var timeRange: TimeRangePreset = .sevenDays
    public var customStartDate: Date
    public var customEndDate: Date
    public var customPrecise = false
    public var customStartMs: Int64? = nil
    public var customEndMs: Int64? = nil

    public var trendGranularity: TrendGranularityDTO = .auto
    public var trendDimension: StackDimensionDTO = .provider
    public var trendMetric: TrendMetricMode = .tokens
    public var trendChartStyle: TrendChartStyleMode = .bar
    public var comparePreviousPeriod = true
    public var focusedSeriesKey: String? = nil
    public var selectedYear: Int32
    public var selectedMonth: UInt32

    public var bootstrap: MobileBootstrapStateDTO?
    public var overview: OverviewReportDTO?
    public var trends: TrendsReportDTO?
    public var previousPeriodTrends: TrendsReportDTO?
    private(set) var trendWindows: TrendWindows?
    public var monthly: MonthlyReportDTO?
    public var modelsReport: ModelStatsReportDTO?
    public var speedReport: SpeedLatencyReportDTO?
    public var localSubscriptions: [SubscriptionPlanStatusDTO] = []
    public var subscriptionTemplates: [SubscriptionPlanTemplateDTO] = []
    public var paygAccounts: [PaygAccountStatusDTO] = []
    public var connectionState: SyncConnectionState = .offline
    public var pinnedWatchKeys: Set<String> = []
    public var lastErrorMessage: String? {
        didSet {
            if lastErrorMessage != nil { errorRevision &+= 1 }
        }
    }
    public var isLoading = false
    public var isSyncingCatalogs = false
    public var isProvisioning = false
    public var provisionStep: CloudSyncProvisionStep? = nil
    public var latestPairingURI: String? = nil
    public var refreshingPaygAccountIds: Set<String> = []
    /// Accounts whose saved API key the provider refused; cleared by a new key or a successful refresh.
    public private(set) var rejectedPaygKeyAccountIds: Set<String> = []
    /// Set when the local SQLite core fails to open; views surface it instead of a blank screen.
    public private(set) var coreInitError: String?
    /// Pairing payload parsed from a deep link / QR / clipboard, awaiting user confirmation.
    public var pendingPairing: DesktopPairingPayload?
    public var pairingStatusMessage: String?
    /// Bumped by every change of the sync connection, so a pairing whose token check is still running
    /// cannot overwrite a connection made after it started.
    private var syncSetupGeneration = 0
    /// Bumped after every successful sync-config save so editors can re-hydrate their fields.
    public private(set) var syncConfigRevision = 0
    /// Feedback surfaced when Live Activities cannot be started (e.g., disabled in Settings).
    public var liveActivityFeedback: LiveActivityFeedback?
    /// In-app banner shown when a subscription window resets or receives bonus quota.
    public var latestResetBannerItem: QuotaResetBanner?
    public var latestResetBanner: String? { latestResetBannerItem?.text }
    /// Preserved manual USD -> CNY rate so enabling auto FX does not erase user input.
    public var manualRateDraft: String
    /// Latest local notification permission and armed quota schedule state.
    public var notificationStatus = NotificationStatusSnapshot(permission: .notDetermined, pendingCount: 0, nextFireAtMs: nil)
    /// Whether iOS lets the app sync while it is closed; without it new reset times only arrive on launch.
    public private(set) var isBackgroundRefreshAvailable = true
    /// Last time iOS woke the app in the background and the sync succeeded.
    public private(set) var lastBackgroundSyncAtMs: Int64?
    /// User-selected app-wide theme accent hex (Telegram-style coverage across tabs, toggles, buttons, heatmap).
    public var themeAccentHex: String
    /// Precomputed accent palette refreshed only when `themeAccentHex` changes.
    public private(set) var themeAccentColor: Color
    public private(set) var themeAccentFill: Color
    public private(set) var themeAccentText: Color
    public private(set) var themeAccentForeground: Color
    public private(set) var themeAccentControlTint: Color
    /// Lightweight integer revisions bumped when analytics reports change, avoiding deep array diffs in views.
    public private(set) var trendsDataRevision = 0
    public private(set) var monthlyDataRevision = 0
    /// Cached model & provider comparisons rebuilt only when `modelsReport` or `speedReport` changes.
    public private(set) var cachedModelComparison: [ModelComparisonRow] = []
    public private(set) var cachedProviderComparison: [ProviderComparisonRow] = []

    public var resetNotificationsEnabled: Bool {
        get { resetNotifier.notificationsEnabled }
        set {
            resetNotifier.notificationsEnabled = newValue
            Task { [weak self, resetNotifier] in
                if newValue {
                    _ = await resetNotifier.requestAuthorizationExplicitly()
                    await self?.processResetNotifications()
                } else {
                    await resetNotifier.cancelAllScheduledNotifications()
                }
                await self?.refreshNotificationStatus()
            }
        }
    }

    /// Monotonic tokens: newer loads drop stale results; targeted reloads avoid full queries.
    private var reloadGeneration = 0
    private var trendsGeneration = 0
    private var monthlyGeneration = 0
    private var modelsGeneration = 0
    private var overviewGeneration = 0
    /// Counts reported errors, so that a refresh only clears the ones it started after.
    private var errorRevision = 0

    /// Epoch bumped whenever underlying DB/sync/preferences change; rangeRevision tracks scope/time changes.
    private var dataEpoch = 0
    private(set) var rangeRevision = 0
    // What the reports on screen were loaded for. They outlive a change of range until the next ones arrive.
    private var shownTrends: (revision: Int, dimension: StackDimensionDTO, granularity: TrendGranularityDTO)?
    private var shownMonthlyRevision: Int?
    private var shownModelsRevision: Int?
    private var shownOverviewFilter: AnalyticsFilterDTO?
    /// When the numbers in `bootstrap` and `paygAccounts` were added up.
    private var accountsCountedAt: Date?
    /// The day the reports belong to; see `followCalendarDay`.
    private var reportDay = Calendar.current.startOfDay(for: Date())
    private var loadedOverviewDataEpoch = -1
    private var loadedTrendsDataEpoch = -1
    private var loadedMonthlyDataEpoch = -1
    private var loadedModelsDataEpoch = -1
    private var loadedQuotasDataEpoch = -1
    private var loadedTrendsRangeRevision = -1
    private var loadedMonthlyRangeRevision = -1
    private var loadedModelsRangeRevision = -1
    private var quotasGeneration = 0
    /// Monotonic counter bumped on local preference mutations so an older in-flight
    /// `reloadAllData` cannot overwrite newer preferences when it commits its bootstrap.
    private var preferencesVersion = 0
    /// O(1) lookup from any member subscription ID to its canonical merged subscription row.
    @ObservationIgnored private var mergedSubscriptionByMemberId: [String: RemoteSubscriptionSnapshotDTO] = [:]
    /// Cached Keychain presence flags per PAYG API key slot so SwiftUI row rendering avoids XPC calls.
    @ObservationIgnored private var savedPaygKeyCache: [KeychainSecretAccount: Bool] = [:]

    private static let maxReportCacheEntries = 24
    private var trendsCache: [String: (current: TrendsReportDTO, previous: TrendsReportDTO?, windows: TrendWindows?)] = [:]
    private var monthlyCache: [String: MonthlyReportDTO] = [:]
    private var modelsCache: [String: (models: ModelStatsReportDTO, speed: SpeedLatencyReportDTO)] = [:]

    private let core: CoreClientActor?
    private let secrets: SecretStoring
    private var syncCoordinator: SyncCoordinator?
    private var widgetRefreshPending = false
    private let resetNotifier: QuotaResetNotifier
    private var isSceneActive = false
    private var queuedResetBanners: [QuotaResetBanner] = []
    private let userDefaults: UserDefaults
    private let isDemoMode: Bool
    private let stageDemoPairing: Bool

    public init(
        core: CoreClientActor? = nil,
        secrets: SecretStoring? = nil,
        syncCoordinator: SyncCoordinator? = nil,
        resetNotifier: QuotaResetNotifier? = nil,
        userDefaults: UserDefaults = .standard,
        demoMode: Bool = ProcessInfo.processInfo.arguments.contains("--uitest-seed-demo"),
        stageDemoPairing: Bool = ProcessInfo.processInfo.arguments.contains("--uitest-stage-pairing")
    ) {
        let now = Date()
        let cal = Calendar.current
        let todayStart = cal.startOfDay(for: now)
        let comps = cal.dateComponents([.year, .month], from: now)
        self.selectedYear = Int32(comps.year ?? 2026)
        self.selectedMonth = UInt32(comps.month ?? 1)
        self.customStartDate = cal.date(byAdding: .day, value: -6, to: todayStart) ?? todayStart
        self.customEndDate = todayStart
        self.userDefaults = userDefaults
        self.appearance = WorkspaceAppearance(defaults: userDefaults)
        self.isDemoMode = demoMode
        self.stageDemoPairing = stageDemoPairing
        self.manualRateDraft = userDefaults.string(forKey: Self.manualRateDraftKey) ?? "7.25"
        let normalizedAccent = ThemeColorCodec.normalizeHex(userDefaults.string(forKey: Self.themeAccentHexKey))
        self.themeAccentHex = normalizedAccent
        self.themeAccentColor = ThemeColorCodec.color(fromHex: normalizedAccent)
        self.themeAccentFill = ThemeColorCodec.fill(forHex: normalizedAccent)
        self.themeAccentText = ThemeColorCodec.text(forHex: normalizedAccent)
        self.themeAccentForeground = ThemeColorCodec.contrastingForeground(forHex: normalizedAccent)
        self.themeAccentControlTint = ThemeColorCodec.controlTint(forHex: normalizedAccent)
        self.rejectedPaygKeyAccountIds = Set(userDefaults.stringArray(forKey: Self.rejectedPaygKeysKey) ?? [])
        self.resetNotifier = resetNotifier ?? QuotaResetNotifier.shared

        if let secrets {
            self.secrets = secrets
        } else if demoMode || stageDemoPairing {
            self.secrets = InMemorySecretStore()
        } else {
            self.secrets = KeychainStore.shared
        }

        var resolvedCore: CoreClientActor?
        var initError: String?
        if let provided = core {
            resolvedCore = provided
        } else {
            do {
                if demoMode || stageDemoPairing {
                    let demoURL = FileManager.default.temporaryDirectory
                        .appendingPathComponent("tokenvane-uitest-\(UUID().uuidString).sqlite")
                    resolvedCore = try CoreClientActor(dbPath: demoURL.path, localDeviceName: "iPhone-UITest")
                } else {
                    resolvedCore = try CoreClientActor.openDefault()
                }
            } catch {
                initError = error.localizedDescription
            }
        }
        self.core = resolvedCore
        self.coreInitError = initError

        if let providedSync = syncCoordinator {
            self.syncCoordinator = providedSync
        } else if let core = self.core {
            self.syncCoordinator = SyncCoordinator(core: core, secrets: self.secrets)
        }

        if let coordinator = self.syncCoordinator {
            coordinator.onStateChanged = { [weak self] state in
                if self?.connectionState != state {
                    self?.connectionState = state
                }
            }
            coordinator.onDataUpdated = { [weak self] in
                guard let self else { return }
                await self.reloadAllData(includingWidgets: true, visibleTabOnly: self.bootstrap != nil)
            }
            coordinator.onLiveDataUpdated = { [weak self] in
                await self?.reloadAllData(includingWidgets: false, visibleTabOnly: true)
            }
            coordinator.onClockTick = { [weak self] in
                self?.handleClockTick()
            }
            coordinator.onBackgroundSyncCompleted = { [weak self] in
                await self?.refreshWidgetsAndActivitiesFromLocal()
            }
        }
    }

    public var currency: String {
        bootstrap?.preferences.currency ?? "USD"
    }

    public var usdToCnyRate: String {
        bootstrap?.preferences.usdToCnyRate ?? "7.25"
    }

    public var preferredColorScheme: ColorScheme? {
        switch bootstrap?.preferences.theme {
        case "light": return .light
        case "dark": return .dark
        default: return nil
        }
    }

    public var syncConfigConfigured: Bool {
        guard let cfg = bootstrap?.syncConfig, cfg.enabled, let url = cfg.workerUrl else { return false }
        return !url.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    public var customRangeState: CustomTimeRangeState {
        CustomTimeRangeState(
            startDate: customStartDate,
            endDate: customEndDate,
            isPrecise: customPrecise,
            startMs: customStartMs,
            endMs: customEndMs
        )
    }

    public var currentFilter: AnalyticsFilterDTO {
        timeRange.makeFilter(
            providerId: selectedProviderId,
            deviceId: selectedDeviceId,
            customRange: customRangeState
        )
    }

    public var overviewTodayFilter: AnalyticsFilterDTO {
        TimeRangePreset.today.makeFilter(
            providerId: selectedProviderId,
            deviceId: selectedDeviceId
        )
    }

    public var resolvedDateSpanLabel: String {
        let filter = currentFilter
        if timeRange == .all {
            return L10n.tr("range.span.all", default: "全部记录")
        }
        if timeRange == .custom && customPrecise, customStartMs != nil {
            let sLabel = TokenVaneFormatters.formatBucketTimestamp(filter.startMs, isDateOnly: false)
            let eLabel = customEndMs == nil
                ? L10n.tr("range.span.now", default: "现在")
                : TokenVaneFormatters.formatBucketTimestamp(filter.endMs, isDateOnly: false)
            return "\(sLabel) ~ \(eLabel)"
        }
        let sStr = TokenVaneFormatters.formatDayKey(Date(timeIntervalSince1970: Double(filter.startMs) / 1000.0))
        let eStr = TokenVaneFormatters.formatDayKey(Date(timeIntervalSince1970: Double(filter.endMs) / 1000.0))
        return sStr == eStr ? sStr : "\(sStr) ~ \(eStr)"
    }

    public var availableProviders: [String] {
        var seen = Set<String>()
        var result: [String] = []
        func appendIfNew(_ pid: String) {
            let trimmed = pid.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty, seen.insert(trimmed).inserted else { return }
            result.append(trimmed)
        }
        for row in overview?.providers ?? [] { appendIfNew(row.providerId) }
        for row in modelsReport?.rows ?? [] { appendIfNew(row.providerId) }
        for sub in bootstrap?.remoteSubscriptions ?? [] { appendIfNew(sub.providerId) }
        for payg in bootstrap?.remotePaygAccounts ?? [] { appendIfNew(payg.providerId) }
        for sub in localSubscriptions { appendIfNew(sub.plan.providerId) }
        for payg in paygAccounts { appendIfNew(payg.account.providerId) }
        for builtIn in ["claude_code", "codex", "antigravity", "kimi_code", "deepseek_harness", "qcode", "minimax_code", "workbuddy"] {
            appendIfNew(builtIn)
        }
        return result
    }

    public func registerBackgroundTasks() {
        syncCoordinator?.registerBackgroundTasks()
    }

    public func bootstrapAndSeedIfNeeded() async {
        if isDemoMode {
            await seedDemoDataIntoEngine()
        }
        await reloadAllData()
        pinnedWatchKeys = LiveActivityManager.shared.watchedRowIds(in: bootstrap?.mergedSubscriptions ?? [])
        if stageDemoPairing && pendingPairing == nil {
            _ = stagePairing(
                raw: "tokenvane://pair?v=1&url=https%3A%2F%2Fuitest-sync.tokenvane.local&token=uitest-pairing-token&e2ee=0"
            )
        }
    }

    public func handleScenePhase(_ phase: ScenePhase) {
        switch phase {
        case .active:
            isSceneActive = true
            if !isDemoMode && !stageDemoPairing {
                syncCoordinator?.handleScenePhaseChanged(toForeground: true)
            }
            Task {
                // Skip duplicate reload during initial launch while `bootstrapAndSeedIfNeeded` is running.
                if bootstrap != nil && !isLoading {
                    await reloadAllData(includingWidgets: true, visibleTabOnly: true)
                }
                if selectedTab == .settings {
                    await refreshNotificationStatus()
                }
            }
        case .background:
            isSceneActive = false
            if !isDemoMode && !stageDemoPairing {
                syncCoordinator?.handleScenePhaseChanged(toForeground: false)
            } else {
                let coreRef = core
                Task { await coreRef?.checkpointForSuspend() }
            }
        case .inactive:
            break
        @unknown default:
            break
        }
    }

    private func handleClockTick() {
        let prevDay = reportDay
        followCalendarDay()
        if reportDay != prevDay {
            Task { await reloadAllData(includingWidgets: true, visibleTabOnly: true) }
        }
    }

    /// - Parameter includingWidgets: widgets, Live Activities and reset alerts follow with every regular sync;
    ///   refreshing them for each live number would cost battery without a visible gain.
    public func reloadAllData(
        includingWidgets: Bool = true,
        visibleTabOnly: Bool = false
    ) async {
        await reloadAllData(includingWidgets: includingWidgets, visibleTabOnly: visibleTabOnly) { core, filter in
            try await core.queryOverview(filter: filter)
        }
    }

    func reloadAllData(
        includingWidgets: Bool,
        visibleTabOnly: Bool = false,
        queryOverview: @Sendable (CoreClientActor, AnalyticsFilterDTO) async throws -> OverviewReportDTO
    ) async {
        followCalendarDay()
        guard let core else { return }
        // Stays set if a live number supersedes this reload, so the one that finishes takes care of it.
        if includingWidgets { widgetRefreshPending = true }
        dataEpoch &+= 1
        let targetDataEpoch = dataEpoch
        invalidateReportCaches()
        savedPaygKeyCache.removeAll(keepingCapacity: true)
        reloadGeneration &+= 1
        let generation = reloadGeneration
        let startPrefsVersion = preferencesVersion
        let errorRev = errorRevision
        let targetRangeRev = rangeRevision
        let countedAt = Date()
        let activeTab = selectedTab
        let activeAnalyticsSubMode = selectedAnalyticsSubMode

        let loadOverview = !visibleTabOnly || activeTab == .overview
        let loadTrends = !visibleTabOnly || (activeTab == .analytics && activeAnalyticsSubMode == .trends)
        let loadMonthly = !visibleTabOnly || (activeTab == .analytics && activeAnalyticsSubMode == .monthly)
        let loadModels = !visibleTabOnly || activeTab == .models
        let loadQuotas = !visibleTabOnly || activeTab == .quotas

        if loadOverview { overviewGeneration &+= 1 }
        if loadTrends { trendsGeneration &+= 1 }
        if loadMonthly { monthlyGeneration &+= 1 }
        if loadModels { modelsGeneration &+= 1 }
        if loadQuotas { quotasGeneration &+= 1 }

        let ovGen = overviewGeneration
        let tGen = trendsGeneration
        let mGen = monthlyGeneration
        let mdGen = modelsGeneration
        let qGen = quotasGeneration

        isLoading = true
        defer {
            if generation == reloadGeneration {
                isLoading = false
            }
        }
        do {
            let boot = try await core.getBootstrap()

            if userDefaults.string(forKey: Self.manualRateDraftKey) == nil && !boot.preferences.exchangeRateAuto {
                manualRateDraft = boot.preferences.usdToCnyRate
                userDefaults.set(manualRateDraft, forKey: Self.manualRateDraftKey)
            }

            let filter = currentFilter
            let ovFilter = overviewTodayFilter
            let trendsQuery = TrendsQueryDTO(
                filter: filter,
                granularity: trendGranularity,
                dimension: trendDimension
            )
            let monthlyQuery = makeMonthlyQuery(from: filter)

            var ovResult: OverviewReportDTO?
            var trResult: TrendsReportDTO?
            var prevTrendsResult: TrendsReportDTO?
            var windowsResult: TrendWindows?
            var moResult: MonthlyReportDTO?
            var mdResult: ModelStatsReportDTO?
            var spResult: SpeedLatencyReportDTO?
            var localSubsResult: [SubscriptionPlanStatusDTO]?
            var templatesResult: [SubscriptionPlanTemplateDTO]?
            var paygResult: [PaygAccountStatusDTO]?

            if !visibleTabOnly {
                async let ov = queryOverview(core, ovFilter)
                async let tr = core.queryTrends(query: trendsQuery)
                async let mo = core.queryMonthly(query: monthlyQuery)
                async let md = core.queryModelsPricing(filter: filter)
                async let sp = core.querySpeedLatency(filter: filter)
                async let localSubs = core.queryLocalSubscriptions()
                async let templates = core.listSubscriptionTemplates()
                async let payg = core.queryPaygAccounts()

                let results = try await (ov, tr, mo, md, sp, localSubs, templates, payg)
                ovResult = results.0
                trResult = results.1
                moResult = results.2
                mdResult = results.3
                spResult = results.4
                localSubsResult = results.5
                templatesResult = results.6
                paygResult = results.7

                if comparePreviousPeriod,
                   let prevFilter = makePreviousPeriodFilter(from: filter, now: Date()) {
                    windowsResult = TrendWindows(
                        currentStartMs: filter.startMs,
                        previousStartMs: prevFilter.startMs,
                        previousEndMs: prevFilter.endMs,
                        preset: timeRange
                    )
                    let prevQuery = TrendsQueryDTO(
                        filter: prevFilter,
                        granularity: results.1.effectiveGranularity,
                        dimension: trendDimension
                    )
                    prevTrendsResult = try? await core.queryTrends(query: prevQuery)
                }
            } else {
                switch activeTab {
                case .overview:
                    ovResult = try await queryOverview(core, ovFilter)
                case .analytics:
                    if activeAnalyticsSubMode == .trends {
                        let prevFilter = comparePreviousPeriod
                            ? makePreviousPeriodFilter(from: filter, now: Date())
                            : nil
                        windowsResult = prevFilter.map {
                            TrendWindows(
                                currentStartMs: filter.startMs,
                                previousStartMs: $0.startMs,
                                previousEndMs: $0.endMs,
                                preset: timeRange
                            )
                        }
                        let outcome = try await core.queryTrendsWithPrevious(query: trendsQuery, previousFilter: prevFilter)
                        trResult = outcome.current
                        prevTrendsResult = outcome.previous
                    } else {
                        moResult = try await core.queryMonthly(query: monthlyQuery)
                    }
                case .models:
                    async let md = core.queryModelsPricing(filter: filter)
                    async let sp = core.querySpeedLatency(filter: filter)
                    (mdResult, spResult) = try await (md, sp)
                case .quotas:
                    async let localSubs = core.queryLocalSubscriptions()
                    async let templates = core.listSubscriptionTemplates()
                    async let payg = core.queryPaygAccounts()
                    (localSubsResult, templatesResult, paygResult) = try await (localSubs, templates, payg)
                case .settings:
                    break
                }
            }

            // A newer reload (filter change, sync update) superseded this one; drop stale results.
            guard generation == reloadGeneration else { return }

            let mergedBoot: MobileBootstrapStateDTO
            if preferencesVersion != startPrefsVersion, let currentPrefs = self.bootstrap?.preferences {
                mergedBoot = boot.replacingPreferences(currentPrefs)
            } else {
                mergedBoot = boot
            }
            updateBootstrap(mergedBoot)
            accountsCountedAt = countedAt
            // A scope change refreshes just the overview, without cancelling the rest of this sync.
            if loadOverview, let ovResult, ovGen == overviewGeneration {
                if self.overview != ovResult {
                    self.overview = ovResult
                }
                shownOverviewFilter = ovFilter
                loadedOverviewDataEpoch = targetDataEpoch
            }
            if loadTrends, let trResult, tGen == trendsGeneration {
                updateTrendsState(current: trResult, previous: prevTrendsResult, windows: windowsResult)
                shownTrends = (targetRangeRev, trendsQuery.dimension, trendsQuery.granularity)
                loadedTrendsDataEpoch = targetDataEpoch
                if targetRangeRev == rangeRevision {
                    loadedTrendsRangeRevision = targetRangeRev
                }
            }
            if loadMonthly, let moResult, mGen == monthlyGeneration {
                updateMonthlyState(moResult)
                shownMonthlyRevision = targetRangeRev
                loadedMonthlyDataEpoch = targetDataEpoch
                if targetRangeRev == rangeRevision {
                    loadedMonthlyRangeRevision = targetRangeRev
                }
            }
            if loadModels, let mdResult, let spResult, mdGen == modelsGeneration {
                updateModelsState(models: mdResult, speed: spResult)
                shownModelsRevision = targetRangeRev
                loadedModelsDataEpoch = targetDataEpoch
                if targetRangeRev == rangeRevision {
                    loadedModelsRangeRevision = targetRangeRev
                }
            }
            if loadQuotas, let localSubsResult, let templatesResult, let paygResult, qGen == quotasGeneration {
                if self.localSubscriptions != localSubsResult { self.localSubscriptions = localSubsResult }
                if self.subscriptionTemplates != templatesResult { self.subscriptionTemplates = templatesResult }
                if self.paygAccounts != paygResult { self.paygAccounts = paygResult }
                loadedQuotasDataEpoch = targetDataEpoch
            }
            clearError(ifUnchangedSince: errorRev)

            if widgetRefreshPending && !isDemoMode && !stageDemoPairing {
                widgetRefreshPending = false
                let snapshot = try? await core.refreshWidgetSnapshot()
                await LiveActivityManager.shared.refreshActiveActivities(
                    subscriptions: boot.mergedSubscriptions,
                    snapshot: snapshot
                )
                let nextWatched = LiveActivityManager.shared.watchedRowIds(in: boot.mergedSubscriptions)
                if pinnedWatchKeys != nextWatched {
                    pinnedWatchKeys = nextWatched
                }
                await processResetNotifications(preloadedSubscriptions: boot.mergedSubscriptions)
            }
        } catch {
            if generation == reloadGeneration {
                self.lastErrorMessage = error.localizedDescription
            }
        }
    }

    private func updateBootstrap(_ next: MobileBootstrapStateDTO) {
        let mergedChanged = bootstrap?.mergedSubscriptions != next.mergedSubscriptions
        if bootstrap != next {
            bootstrap = next
        }
        if mergedChanged || (mergedSubscriptionByMemberId.isEmpty && !next.mergedSubscriptions.isEmpty) {
            var lookup: [String: RemoteSubscriptionSnapshotDTO] = [:]
            lookup.reserveCapacity(next.mergedSubscriptions.count * 2)
            for row in next.mergedSubscriptions {
                lookup[row.id] = row
                for memberId in row.memberIds {
                    lookup[memberId] = row
                }
            }
            mergedSubscriptionByMemberId = lookup
        }
    }

    private func updateTrendsState(
        current: TrendsReportDTO,
        previous: TrendsReportDTO?,
        windows: TrendWindows?
    ) {
        let changed = self.trends != current || self.previousPeriodTrends != previous || self.trendWindows != windows
        guard changed else { return }
        self.trends = current
        self.previousPeriodTrends = previous
        self.trendWindows = windows
        self.trendsDataRevision &+= 1
    }

    private func updateMonthlyState(_ next: MonthlyReportDTO) {
        guard self.monthly != next else { return }
        self.monthly = next
        self.monthlyDataRevision &+= 1
    }

    private func updateModelsState(models: ModelStatsReportDTO, speed: SpeedLatencyReportDTO) {
        let modelsChanged = self.modelsReport != models
        let speedChanged = self.speedReport != speed
        guard modelsChanged || speedChanged else { return }
        if modelsChanged { self.modelsReport = models }
        if speedChanged { self.speedReport = speed }
        let builtModels = ModelComparisonBuilder.buildModelComparison(models: models, speed: speed)
        let builtProviders = ModelComparisonBuilder.buildProviderComparison(rows: builtModels, speed: speed, models: models)
        if cachedModelComparison != builtModels { cachedModelComparison = builtModels }
        if cachedProviderComparison != builtProviders { cachedProviderComparison = builtProviders }
    }

    /// Keeps an error that was reported while the refresh was still running.
    private func clearError(ifUnchangedSince revision: Int) {
        if revision == errorRevision { lastErrorMessage = nil }
    }

    private func invalidateReportCaches() {
        trendsCache.removeAll(keepingCapacity: true)
        monthlyCache.removeAll(keepingCapacity: true)
        modelsCache.removeAll(keepingCapacity: true)
        loadedTrendsRangeRevision = -1
        loadedMonthlyRangeRevision = -1
        loadedModelsRangeRevision = -1
    }

    private func baseRangeCacheKey(filter: AnalyticsFilterDTO, nowMs: Int64) -> String {
        let timeKey: String
        if timeRange == .custom {
            if customPrecise && customEndMs == nil {
                timeKey = "custom-live:\(customStartMs ?? filter.startMs):\(nowMs / 60_000)"
            } else {
                timeKey = "custom:\(filter.startMs)-\(filter.endMs):\(customPrecise)"
            }
        } else {
            timeKey = "\(timeRange.rawValue):\(nowMs / 60_000)"
        }
        return "\(dataEpoch)|\(timeKey)|\(selectedProviderId ?? "*")|\(selectedDeviceId ?? "*")"
    }

    public func reloadTrendsOnly(useCache: Bool = true) async {
        guard let core else { return }
        trendsGeneration &+= 1
        let gen = trendsGeneration
        let errorRev = errorRevision
        let targetRev = rangeRevision
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let filter = currentFilter
        let cacheKey = "\(baseRangeCacheKey(filter: filter, nowMs: nowMs))|\(trendGranularity.rawValue)|\(trendDimension.rawValue)|\(comparePreviousPeriod)"

        if useCache, let cached = trendsCache[cacheKey] {
            updateTrendsState(current: cached.current, previous: cached.previous, windows: cached.windows)
            shownTrends = (targetRev, trendDimension, trendGranularity)
            loadedTrendsDataEpoch = dataEpoch
            if targetRev == rangeRevision {
                loadedTrendsRangeRevision = targetRev
            }
            self.lastErrorMessage = nil
            return
        }

        let query = TrendsQueryDTO(
            filter: filter,
            granularity: trendGranularity,
            dimension: trendDimension
        )
        let prevFilter = comparePreviousPeriod
            ? makePreviousPeriodFilter(from: filter, now: Date(timeIntervalSince1970: Double(nowMs) / 1000.0))
            : nil
        let windows = prevFilter.map {
            TrendWindows(
                currentStartMs: filter.startMs,
                previousStartMs: $0.startMs,
                previousEndMs: $0.endMs,
                preset: timeRange
            )
        }
        let targetEpoch = dataEpoch

        do {
            let outcome = try await core.queryTrendsWithPrevious(query: query, previousFilter: prevFilter)
            guard gen == trendsGeneration else { return }
            if trendsCache.count >= Self.maxReportCacheEntries {
                trendsCache.removeAll(keepingCapacity: true)
            }
            trendsCache[cacheKey] = (outcome.current, outcome.previous, windows)
            updateTrendsState(current: outcome.current, previous: outcome.previous, windows: windows)
            shownTrends = (targetRev, query.dimension, query.granularity)
            loadedTrendsDataEpoch = targetEpoch
            if targetRev == rangeRevision {
                loadedTrendsRangeRevision = targetRev
            }
            clearError(ifUnchangedSince: errorRev)
        } catch {
            if gen == trendsGeneration {
                self.lastErrorMessage = error.localizedDescription
            }
        }
    }

    public func reloadMonthlyOnly(useCache: Bool = true) async {
        guard let core else { return }
        monthlyGeneration &+= 1
        let gen = monthlyGeneration
        let errorRev = errorRevision
        let targetRev = rangeRevision
        let targetEpoch = dataEpoch
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let filter = currentFilter
        let cacheKey = baseRangeCacheKey(filter: filter, nowMs: nowMs)

        if useCache, let cached = monthlyCache[cacheKey] {
            updateMonthlyState(cached)
            shownMonthlyRevision = targetRev
            loadedMonthlyDataEpoch = targetEpoch
            if targetRev == rangeRevision {
                loadedMonthlyRangeRevision = targetRev
            }
            self.lastErrorMessage = nil
            return
        }

        let query = makeMonthlyQuery(from: filter)
        do {
            let report = try await core.queryMonthly(query: query)
            guard gen == monthlyGeneration else { return }
            if monthlyCache.count >= Self.maxReportCacheEntries {
                monthlyCache.removeAll(keepingCapacity: true)
            }
            monthlyCache[cacheKey] = report
            updateMonthlyState(report)
            shownMonthlyRevision = targetRev
            loadedMonthlyDataEpoch = targetEpoch
            if targetRev == rangeRevision {
                loadedMonthlyRangeRevision = targetRev
            }
            clearError(ifUnchangedSince: errorRev)
        } catch {
            if gen == monthlyGeneration {
                self.lastErrorMessage = error.localizedDescription
            }
        }
    }

    public func reloadModelsOnly(useCache: Bool = true) async {
        guard let core else { return }
        modelsGeneration &+= 1
        let gen = modelsGeneration
        let errorRev = errorRevision
        let targetRev = rangeRevision
        let targetEpoch = dataEpoch
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let filter = currentFilter
        let cacheKey = baseRangeCacheKey(filter: filter, nowMs: nowMs)

        if useCache, let cached = modelsCache[cacheKey] {
            updateModelsState(models: cached.models, speed: cached.speed)
            shownModelsRevision = targetRev
            loadedModelsDataEpoch = targetEpoch
            if targetRev == rangeRevision {
                loadedModelsRangeRevision = targetRev
            }
            self.lastErrorMessage = nil
            return
        }

        do {
            async let md = core.queryModelsPricing(filter: filter)
            async let sp = core.querySpeedLatency(filter: filter)
            let (models, speed) = try await (md, sp)
            guard gen == modelsGeneration else { return }
            if modelsCache.count >= Self.maxReportCacheEntries {
                modelsCache.removeAll(keepingCapacity: true)
            }
            modelsCache[cacheKey] = (models, speed)
            updateModelsState(models: models, speed: speed)
            shownModelsRevision = targetRev
            loadedModelsDataEpoch = targetEpoch
            if targetRev == rangeRevision {
                loadedModelsRangeRevision = targetRev
            }
            clearError(ifUnchangedSince: errorRev)
        } catch {
            if gen == modelsGeneration {
                self.lastErrorMessage = error.localizedDescription
            }
        }
    }

    public func ensureAnalyticsSubModeLoaded(_ mode: AnalyticsSubMode) async {
        switch mode {
        case .trends:
            guard loadedTrendsRangeRevision != rangeRevision
                || loadedTrendsDataEpoch != dataEpoch
                || !trendsAreCurrent else { return }
            await reloadTrendsOnly(useCache: true)
        case .monthly:
            guard loadedMonthlyRangeRevision != rangeRevision
                || loadedMonthlyDataEpoch != dataEpoch else { return }
            await reloadMonthlyOnly(useCache: true)
        }
    }

    var trendsAreCurrent: Bool {
        shownTrends?.revision == rangeRevision && shownTrends?.dimension == trendDimension
            && shownTrends?.granularity == trendGranularity
    }

    var monthlyIsCurrent: Bool { shownMonthlyRevision == rangeRevision }

    var modelsAreCurrent: Bool { shownModelsRevision == rangeRevision }

    var overviewIsCurrent: Bool {
        shownOverviewFilter?.providerId == selectedProviderId && shownOverviewFilter?.deviceId == selectedDeviceId
            && shownOverviewFilter != nil
    }

    /// The overview on screen was counted on an earlier day, so its "today" is over.
    var overviewIsFromEarlierDay: Bool {
        guard let shownOverviewFilter else { return false }
        return !isCurrent(.day, countedAt: Date(timeIntervalSince1970: Double(shownOverviewFilter.startMs) / 1000))
    }

    /// Whether a figure added up at `date` still covers this day or month.
    func isCurrent(_ period: Calendar.Component, countedAt date: Date?) -> Bool {
        guard let date else { return false }
        return Calendar.current.isDate(date, equalTo: max(Date(), reportDay), toGranularity: period)
    }

    /// Today's figure of a device or an account on this phone, or a dash once that day is over.
    func accountToday(_ amount: Int64, _ text: String) -> String {
        accountsAreFrom(.day) ? today(amount, text) : "—"
    }

    func accountsAreFrom(_ period: Calendar.Component) -> Bool { isCurrent(period, countedAt: accountsCountedAt) }

    /// This month's figure of the overview, or a dash once that month is over.
    func overviewMonth(_ text: String) -> String {
        let day = shownOverviewFilter.map { Date(timeIntervalSince1970: Double($0.startMs) / 1000) }
        return isCurrent(.month, countedAt: day) ? text : "—"
    }

    /// Ranges such as "today" or "7 days" move at midnight. Reports from before it stop being current right away,
    /// so they do not pass for the new day's when the reload that follows fails.
    func followCalendarDay(now: Date = Date()) {
        let day = Calendar.current.startOfDay(for: now)
        guard day != reportDay else { return }
        reportDay = day
        rangeRevision &+= 1
    }

    public func ensureOverviewLoaded() async {
        guard loadedOverviewDataEpoch != dataEpoch else { return }
        await reloadOverviewOnly()
    }

    public func ensureModelsLoaded() async {
        guard loadedModelsRangeRevision != rangeRevision || loadedModelsDataEpoch != dataEpoch else { return }
        await reloadModelsOnly(useCache: true)
    }

    public func ensureQuotasLoaded() async {
        guard loadedQuotasDataEpoch != dataEpoch else { return }
        guard let core else { return }
        quotasGeneration &+= 1
        let gen = quotasGeneration
        let targetEpoch = dataEpoch
        do {
            async let localSubs = core.queryLocalSubscriptions()
            async let templates = core.listSubscriptionTemplates()
            async let payg = core.queryPaygAccounts()
            let (subs, tpls, accounts) = try await (localSubs, templates, payg)
            guard gen == quotasGeneration else { return }
            if self.localSubscriptions != subs { self.localSubscriptions = subs }
            if self.subscriptionTemplates != tpls { self.subscriptionTemplates = tpls }
            if self.paygAccounts != accounts { self.paygAccounts = accounts }
            loadedQuotasDataEpoch = targetEpoch
        } catch {
            if gen == quotasGeneration {
                self.lastErrorMessage = error.localizedDescription
            }
        }
    }

    public func reloadVisibleRangeData() async {
        switch selectedTab {
        case .overview:
            await ensureOverviewLoaded()
        case .analytics:
            await ensureAnalyticsSubModeLoaded(selectedAnalyticsSubMode)
        case .models:
            await ensureModelsLoaded()
        case .quotas:
            await ensureQuotasLoaded()
        case .settings:
            break
        }
    }

    func reloadOverviewOnly() async {
        await reloadOverviewOnly { core, filter in
            try await core.queryOverview(filter: filter)
        }
    }

    func reloadOverviewOnly(
        queryOverview: @Sendable (CoreClientActor, AnalyticsFilterDTO) async throws -> OverviewReportDTO
    ) async {
        guard let core else { return }
        overviewGeneration &+= 1
        let gen = overviewGeneration
        let errorRev = errorRevision
        let targetEpoch = dataEpoch
        do {
            let filter = overviewTodayFilter
            let report = try await queryOverview(core, filter)
            guard gen == overviewGeneration else { return }
            if self.overview != report {
                self.overview = report
            }
            shownOverviewFilter = filter
            loadedOverviewDataEpoch = targetEpoch
            clearError(ifUnchangedSince: errorRev)
        } catch {
            if gen == overviewGeneration {
                self.lastErrorMessage = error.localizedDescription
            }
        }
    }

    private func makePreviousPeriodFilter(from filter: AnalyticsFilterDTO, now: Date) -> AnalyticsFilterDTO? {
        TrendComparison.previousPeriodFilter(for: timeRange, from: filter, now: now)
    }

    private func makeMonthlyQuery(from filter: AnalyticsFilterDTO, now: Date = Date()) -> MonthlyQueryDTO {
        let nowMs = Int64(now.timeIntervalSince1970 * 1000)
        let anchorMs = filter.allTime ? nowMs : min(filter.endMs, nowMs)
        let anchor = Date(timeIntervalSince1970: Double(anchorMs) / 1000.0)
        let comps = Calendar.current.dateComponents([.year, .month], from: anchor)
        return MonthlyQueryDTO(
            year: Int32(comps.year ?? Int(selectedYear)),
            month: UInt32(comps.month ?? Int(selectedMonth)),
            providerId: filter.providerId,
            deviceId: filter.deviceId,
            tzOffsetMinutes: filter.tzOffsetMinutes,
            startMs: filter.startMs,
            // Subscription fees are spread over the range, and the rest of today has not happened yet.
            endMs: max(filter.startMs, anchorMs)
        )
    }

    /// Lazily refreshes the shareable pairing URI (avoids synchronous Keychain XPC on every data reload).
    public func refreshPairingURI() {
        guard let boot = bootstrap else {
            if latestPairingURI != nil { latestPairingURI = nil }
            return
        }
        let next = buildCurrentPairingURI(from: boot)
        if latestPairingURI != next {
            latestPairingURI = next
        }
    }

    private func buildCurrentPairingURI(from boot: MobileBootstrapStateDTO) -> String? {
        guard boot.syncConfig.enabled,
              let url = boot.syncConfig.workerUrl,
              !url.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            return nil
        }
        let token = loadSecretMasked(account: .syncBearerToken)
        guard !token.isEmpty else { return nil }
        let pass = boot.syncConfig.e2eeEnabled ? loadSecretMasked(account: .e2eePassphrase) : nil
        return DesktopPairingPayload.makePairingURI(
            url: url,
            token: token,
            e2ee: boot.syncConfig.e2eeEnabled,
            key: pass
        )
    }

    @discardableResult
    public func performBackgroundSyncRefresh() async -> Bool {
        guard !isDemoMode, let core else { return false }
        let ok = await syncCoordinator?.pullInBackground(waiter: UUID(), silent: false) ?? false
        if !ok {
            await refreshWidgetsAndActivitiesFromLocal()
        }
        await core.checkpointForSuspend()
        return ok
    }

    private func refreshWidgetsAndActivitiesFromLocal() async {
        guard let core, !isDemoMode else { return }
        if let boot = try? await core.getBootstrap() {
            let snapshot = try? await core.refreshWidgetSnapshot(reloadTimelines: true)
            await LiveActivityManager.shared.refreshActiveActivities(
                subscriptions: boot.mergedSubscriptions,
                snapshot: snapshot
            )
            await processResetNotifications(preloadedSubscriptions: boot.mergedSubscriptions)
        }
    }

    private func processResetNotifications(
        preloadedSubscriptions: [RemoteSubscriptionSnapshotDTO]? = nil
    ) async {
        guard let core else { return }
        var wasOnScreen = false
        let events = await resetNotifier.processLatestSubscriptions(
            isOnScreen: { [weak self] in
                wasOnScreen = self?.isSceneActive ?? false
                return wasOnScreen
            },
            fetch: { [weak self] in
                let subscriptions: [RemoteSubscriptionSnapshotDTO]?
                if let preloadedSubscriptions {
                    subscriptions = preloadedSubscriptions
                } else {
                    subscriptions = try? await core.getBootstrap().mergedSubscriptions
                }
                guard let subscriptions else { return nil }
                let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
                let earliestFutureResetMs = subscriptions
                    .filter { $0.usedPercent > 0.0 }
                    .compactMap(\.resetsAtMs)
                    .filter { $0 > nowMs }
                    .min()
                self?.syncCoordinator?.updateNextResetHint(earliestResetMs: earliestFutureResetMs)
                return subscriptions
            }
        )
        // Off screen the system alert already covers these; a banner would only greet the user late.
        if wasOnScreen {
            enqueueResetBannerItems(Self.resetBannerItems(for: events))
        }
        if selectedTab == .settings {
            let nextStatus = await resetNotifier.currentStatusSnapshot()
            if notificationStatus != nextStatus {
                notificationStatus = nextStatus
            }
        }
    }

    /// The same plan on two separate accounts gets the computer's name, so both resets are shown.
    static func resetBannerItems(for events: [QuotaResetEvent]) -> [QuotaResetBanner] {
        let texts = events.map { QuotaResetDetector.formatBannerText(for: $0) }
        return zip(events, texts).map { event, text in
            let disambiguated = texts.filter { $0 == text }.count > 1 ? "\(text) · \(event.deviceDisplayName)" : text
            return QuotaResetBanner(text: disambiguated, kind: event.kind)
        }
    }

    /// The same plan on two separate accounts gets the computer's name, so both resets are shown.
    static func resetBanners(for events: [QuotaResetEvent]) -> [String] {
        resetBannerItems(for: events).map(\.text)
    }

    /// Several windows can reset between two visits; show their banners one after another.
    func enqueueResetBanners(_ banners: [String]) {
        enqueueResetBannerItems(banners.map { QuotaResetBanner(text: $0, kind: .scheduled) })
    }

    /// Several windows can reset between two visits; show their banners one after another.
    func enqueueResetBannerItems(_ banners: [QuotaResetBanner]) {
        for banner in banners where banner != latestResetBannerItem && !queuedResetBanners.contains(banner) {
            queuedResetBanners.append(banner)
        }
        if latestResetBannerItem == nil {
            dismissResetBanner()
        }
    }

    public func refreshNotificationStatus() async {
        isBackgroundRefreshAvailable = UIApplication.shared.backgroundRefreshStatus == .available
        lastBackgroundSyncAtMs = (userDefaults.object(forKey: SyncCoordinator.lastBackgroundSyncKey) as? NSNumber)?.int64Value
        notificationStatus = await resetNotifier.currentStatusSnapshot()
    }

    @discardableResult
    public func requestNotificationPermissionAndReconcile() async -> Bool {
        let granted = await resetNotifier.requestAuthorizationExplicitly()
        if granted {
            await processResetNotifications()
        }
        await refreshNotificationStatus()
        return granted
    }

    @discardableResult
    public func sendTestResetNotification() async -> Bool {
        let sent = await resetNotifier.sendTestNotification(delaySeconds: 0)
        await refreshNotificationStatus()
        return sent
    }

    public func dismissResetBanner() {
        latestResetBannerItem = queuedResetBanners.isEmpty ? nil : queuedResetBanners.removeFirst()
    }

    public func dismissLiveActivityFeedback() {
        liveActivityFeedback = nil
    }

    public func toggleCurrency() async {
        let next = currency.uppercased() == "USD" ? "CNY" : "USD"
        await applyPreferencesPatch(MobilePreferencesPatchDTO(currency: next))
    }

    public func applyPreferencesPatch(_ patch: MobilePreferencesPatchDTO) async {
        guard let core else { return }
        do {
            let updated = try await core.updatePreferences(patch)
            preferencesVersion &+= 1
            if let existing = bootstrap {
                updateBootstrap(existing.replacingPreferences(updated))
            } else {
                let boot = try await core.getBootstrap()
                updateBootstrap(boot)
            }
            let affectsWidgetDisplay = patch.currency != nil || patch.usdToCnyRate != nil
            if affectsWidgetDisplay && !isDemoMode && !stageDemoPairing {
                let snapshot = try? await core.refreshWidgetSnapshot(reloadTimelines: true)
                await LiveActivityManager.shared.refreshActiveActivities(
                    subscriptions: bootstrap?.mergedSubscriptions ?? [],
                    snapshot: snapshot
                )
            }
        } catch {
            lastErrorMessage = error.localizedDescription
        }
    }

    @discardableResult
    public func applyManualExchangeRate(_ rawRate: String) async -> Bool {
        let trimmed = rawRate.trimmingCharacters(in: .whitespacesAndNewlines)
        guard TokenVaneFormatters.validateExchangeRate(trimmed) != nil else {
            return false
        }
        manualRateDraft = trimmed
        userDefaults.set(trimmed, forKey: Self.manualRateDraftKey)
        await applyPreferencesPatch(MobilePreferencesPatchDTO(usdToCnyRate: trimmed))
        return true
    }

    public func setAutoExchangeRate(_ enabled: Bool) async {
        if enabled {
            await applyPreferencesPatch(MobilePreferencesPatchDTO(exchangeRateAuto: true))
            _ = await syncCoordinator?.syncExchangeRateIfAuto()
        } else {
            let validDraft = TokenVaneFormatters.validateExchangeRate(manualRateDraft) != nil
                ? manualRateDraft
                : nil
            await applyPreferencesPatch(
                MobilePreferencesPatchDTO(
                    usdToCnyRate: validDraft,
                    exchangeRateAuto: false
                )
            )
        }
    }

    public func selectDevice(_ deviceId: String?) async {
        selectedDeviceId = deviceId
        rangeRevision &+= 1
        if selectedTab == .overview {
            await reloadOverviewOnly()
        } else {
            async let visible: Void = reloadVisibleRangeData()
            await reloadOverviewOnly()
            await visible
        }
    }

    public func selectProvider(_ providerId: String?) async {
        selectedProviderId = providerId
        rangeRevision &+= 1
        if selectedTab == .overview {
            await reloadOverviewOnly()
        } else {
            async let visible: Void = reloadVisibleRangeData()
            await reloadOverviewOnly()
            await visible
        }
    }

    public func clearScope() async {
        selectedDeviceId = nil
        await selectProvider(nil)
    }

    public func selectTimeRange(_ range: TimeRangePreset) async {
        timeRange = range
        if range != .custom {
            customPrecise = false
            customStartMs = nil
            customEndMs = nil
        }
        rangeRevision &+= 1
        await reloadVisibleRangeData()
    }

    public func applyCustomDateRange(start: Date, end: Date) async {
        let cal = Calendar.current
        let d1 = cal.startOfDay(for: start)
        let d2 = cal.startOfDay(for: end)
        customStartDate = min(d1, d2)
        customEndDate = max(d1, d2)
        customPrecise = false
        customStartMs = nil
        customEndMs = nil
        timeRange = .custom
        rangeRevision &+= 1
        await reloadVisibleRangeData()
    }

    public func applyPreciseTimeRange(startMs: Int64, endMs: Int64?) async {
        let effectiveEndMs = endMs ?? Int64(Date().timeIntervalSince1970 * 1000)
        customStartDate = Date(timeIntervalSince1970: Double(min(startMs, effectiveEndMs)) / 1000.0)
        customEndDate = Date(timeIntervalSince1970: Double(max(startMs, effectiveEndMs)) / 1000.0)
        customPrecise = true
        customStartMs = min(startMs, endMs ?? startMs)
        customEndMs = endMs
        timeRange = .custom
        rangeRevision &+= 1
        await reloadVisibleRangeData()
    }

    public func selectTrendDimension(_ dimension: StackDimensionDTO) async {
        trendDimension = dimension
        focusedSeriesKey = nil
        await reloadTrendsOnly()
    }

    public func selectTrendGranularity(_ granularity: TrendGranularityDTO) async {
        trendGranularity = granularity
        await reloadTrendsOnly()
    }

    public func setComparePreviousPeriod(_ enabled: Bool) async {
        comparePreviousPeriod = enabled
        await reloadTrendsOnly()
    }

    public func shiftMonth(by delta: Int) async {
        var year = Int(selectedYear)
        var month = Int(selectedMonth) + delta
        while month < 1 {
            month += 12
            year -= 1
        }
        while month > 12 {
            month -= 12
            year += 1
        }
        selectedYear = Int32(year)
        selectedMonth = UInt32(month)

        var comps = DateComponents()
        comps.year = year
        comps.month = month
        comps.day = 1
        let cal = Calendar.current
        if let firstDay = cal.date(from: comps),
           let nextMonth = cal.date(byAdding: .month, value: 1, to: firstDay),
           let lastDay = cal.date(byAdding: .day, value: -1, to: nextMonth) {
            customStartDate = firstDay
            customEndDate = lastDay
            customPrecise = false
            customStartMs = nil
            customEndMs = nil
            timeRange = .custom
            await reloadAllData()
        } else {
            await reloadMonthlyOnly()
        }
    }

    public func triggerManualSync() async {
        if isDemoMode || stageDemoPairing {
            await reloadAllData()
            return
        }
        guard let syncCoordinator else { return }
        _ = await syncCoordinator.pullIncremental()
    }

    public func saveSyncSettings(
        enabled: Bool,
        workerURL: String,
        bearerToken: String,
        e2eeEnabled: Bool,
        e2eePassphrase: String
    ) async -> Bool {
        guard let core else { return false }
        syncSetupGeneration &+= 1
        do {
            let save = {
                try await core.saveSyncConnection(
                    enabled: enabled,
                    workerURL: workerURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : workerURL,
                    bearerToken: bearerToken,
                    e2eeEnabled: e2eeEnabled,
                    passphrase: e2eePassphrase,
                    secrets: self.secrets
                )
            }
            if let syncCoordinator {
                try await syncCoordinator.changingConnection(save)
            } else {
                try await save()
            }
            // Publish the new config before bumping the revision so editors re-hydrate from it,
            // and invalidate any in-flight reload that still carries the previous config.
            let nextBoot = try await core.getBootstrap()
            updateBootstrap(nextBoot)
            latestPairingURI = buildCurrentPairingURI(from: nextBoot)
            reloadGeneration &+= 1
            syncConfigRevision &+= 1
            await reloadAllData()
            if enabled && !isDemoMode && !stageDemoPairing {
                await triggerManualSync()
                syncCoordinator?.startForegroundPolling()
            } else if !enabled {
                syncCoordinator?.stopForegroundPolling()
            }
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    /// Parses a pairing link / QR / clipboard payload and stages it for explicit confirmation.
    /// Nothing is written until `confirmPairing(_:)` runs, so an untrusted link cannot silently
    /// redirect sync to another Worker.
    @discardableResult
    public func stagePairing(raw: String) -> Bool {
        do {
            pendingPairing = try DesktopPairingPayload.parse(raw)
            return true
        } catch {
            pairingStatusMessage = error.localizedDescription
            return false
        }
    }

    /// Connects from a link the user scanned or pasted inside the app. Only replacing a different
    /// Worker or turning off encryption needs another confirmation; links opened from outside the
    /// app always ask.
    public func importPairing(raw: String) async {
        guard stagePairing(raw: raw), let payload = pendingPairing else { return }
        if replacedWorkerHost(for: payload) == nil, !disablesEncryption(payload) {
            await confirmPairing(payload)
        }
    }

    /// Whether this device syncs encrypted now but the pairing would switch it to plain transfer.
    public func disablesEncryption(_ payload: DesktopPairingPayload) -> Bool {
        syncConfigConfigured && bootstrap?.syncConfig.e2eeEnabled == true && !payload.e2ee
    }

    /// Host of the configured Worker this pairing would replace, if it is a different one.
    public func replacedWorkerHost(for payload: DesktopPairingPayload) -> String? {
        guard syncConfigConfigured, let current = bootstrap?.syncConfig.workerUrl else { return nil }
        let currentHost = URL(string: current)?.host
        return currentHost == URL(string: payload.url)?.host ? nil : currentHost ?? current
    }

    public func cancelPendingPairing() {
        pendingPairing = nil
    }

    public func confirmPairing(_ payload: DesktopPairingPayload) async {
        pendingPairing = nil
        syncSetupGeneration &+= 1
        let generation = syncSetupGeneration
        // A stale link must not overwrite a token that still works.
        if !isDemoMode, !stageDemoPairing, let syncCoordinator {
            let rejected = await syncCoordinator.workerRejectsToken(workerURL: payload.url, bearerToken: payload.token)
            // Another pairing, save or deployment started meanwhile and owns the connection now.
            guard generation == syncSetupGeneration else { return }
            if rejected {
                pairingStatusMessage = L10n.tr(
                    "pairing.status.token_rejected",
                    default: "配对链接中的访问令牌已失效，请在原设备重新复制"
                )
                return
            }
        }
        let ok = await saveSyncSettings(
            enabled: true,
            workerURL: payload.url,
            bearerToken: payload.token,
            e2eeEnabled: payload.e2ee,
            // Empty keeps the stored passphrase only for the same Worker with encryption on.
            e2eePassphrase: payload.key ?? ""
        )
        guard ok else {
            pairingStatusMessage = lastErrorMessage ?? L10n.tr("pairing.status.save_failed", default: "保存失败")
            return
        }
        let needsPassphrase = payload.e2ee && loadSecretMasked(account: .e2eePassphrase).isEmpty
        pairingStatusMessage = needsPassphrase
            ? L10n.tr("pairing.status.needs_passphrase", default: "已导入，请填写 E2EE 口令并保存")
            : L10n.tr("pairing.status.completed", default: "配对已完成")
    }

    public func loadSecretMasked(account: KeychainSecretAccount) -> String {
        (try? secrets.loadSecret(account: account)) ?? ""
    }

    func hasSavedPaygKey(for account: PaygAccountDTO) -> Bool {
        let slot = account.apiKeySlot
        if let cached = savedPaygKeyCache[slot] {
            return cached
        }
        let exists = !loadSecretMasked(account: slot).isEmpty
        savedPaygKeyCache[slot] = exists
        return exists
    }

    func invalidatePaygKeyCache(for slots: [KeychainSecretAccount]? = nil) {
        if let slots {
            for slot in slots {
                savedPaygKeyCache.removeValue(forKey: slot)
            }
        } else {
            savedPaygKeyCache.removeAll(keepingCapacity: true)
        }
    }

    public func testWorkerHealth(url: String) async -> Result<Void, Error> {
        guard let syncCoordinator else {
            return .failure(NSError(domain: "AppStore", code: 2, userInfo: [NSLocalizedDescriptionKey: "SyncCoordinator unavailable"]))
        }
        return await syncCoordinator.probeHealth(workerURL: url)
    }

    public func syncExchangeRateNow() async -> Double? {
        await syncCoordinator?.syncExchangeRateNow()
    }

    @discardableResult
    public func resetSyncCache() async -> Bool {
        guard let core else { return false }
        do {
            await resetNotifier.cancelAllScheduledNotifications()
            resetNotifier.clearBaselines()
            _ = try await core.resetSyncWatermark()
            await reloadAllData()
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    /// Live Activities follow the account, also when the list shows the row of a single device.
    private func accountRow(for sub: RemoteSubscriptionSnapshotDTO) -> RemoteSubscriptionSnapshotDTO {
        mergedSubscriptionByMemberId[sub.id] ?? sub
    }

    public func isLiveActivityPinned(_ sub: RemoteSubscriptionSnapshotDTO) -> Bool {
        pinnedWatchKeys.contains(accountRow(for: sub).id)
    }

    public func toggleLiveActivityWatch(for sub: RemoteSubscriptionSnapshotDTO) async {
        liveActivityFeedback = nil
        do {
            _ = try await LiveActivityManager.shared.toggleWatch(
                subscription: accountRow(for: sub),
                among: bootstrap?.mergedSubscriptions ?? [],
                snapshot: { [core] in try? await core?.buildWidgetSnapshot() }
            )
            pinnedWatchKeys = LiveActivityManager.shared.watchedRowIds(in: bootstrap?.mergedSubscriptions ?? [])
        } catch let err as LiveActivityError {
            liveActivityFeedback = LiveActivityFeedback(
                message: err.localizedDescription,
                canOpenSettings: err == .activitiesDisabled
            )
        } catch {
            liveActivityFeedback = LiveActivityFeedback(
                message: error.localizedDescription,
                canOpenSettings: false
            )
            lastErrorMessage = error.localizedDescription
        }
    }

    public func generateMonthlyExportFile(format: String) async -> URL? {
        guard let core else { return nil }
        let query = makeMonthlyQuery(from: currentFilter)
        do {
            let content = try await core.exportMonthlyReport(query: query, format: format)
            let ext = format.lowercased() == "json" ? "json" : "csv"
            let fileName = String(format: "tokenvane-%04d-%02d.%@", query.year, query.month, ext)
            let url = FileManager.default.temporaryDirectory.appendingPathComponent(fileName)
            try content.write(to: url, atomically: true, encoding: .utf8)
            return url
        } catch {
            lastErrorMessage = error.localizedDescription
            return nil
        }
    }

    public func setThemeAccentHex(_ rawHex: String) {
        let normalized = ThemeColorCodec.normalizeHex(rawHex)
        guard normalized != themeAccentHex else { return }
        themeAccentHex = normalized
        themeAccentColor = ThemeColorCodec.color(fromHex: normalized)
        themeAccentFill = ThemeColorCodec.fill(forHex: normalized)
        themeAccentText = ThemeColorCodec.text(forHex: normalized)
        themeAccentForeground = ThemeColorCodec.contrastingForeground(forHex: normalized)
        themeAccentControlTint = ThemeColorCodec.controlTint(forHex: normalized)
        userDefaults.set(normalized, forKey: Self.themeAccentHexKey)
    }

    public func setThemeAccentColor(_ color: Color) {
        setThemeAccentHex(ThemeColorCodec.hex(from: color))
    }

    @discardableResult
    public func syncAllCatalogsNow() async -> CatalogRefreshSummary? {
        guard let syncCoordinator else { return nil }
        isSyncingCatalogs = true
        defer { isSyncingCatalogs = false }
        let summary = await syncCoordinator.refreshPublicCatalogs(force: true)
        await reloadAllData()
        return summary
    }

    @discardableResult
    public func upsertModelPricing(_ entry: ModelPricingEntryDTO) async -> Bool {
        guard let core else { return false }
        do {
            try await core.upsertModelPricing(entry)
            await reloadAllData()
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func deleteModelPricingOverride(modelPattern: String) async -> Bool {
        guard let core else { return false }
        do {
            try await core.deleteModelPricingOverride(modelPattern: modelPattern)
            await reloadAllData()
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func upsertPaygAccount(_ account: PaygAccountDTO, apiKey: String? = nil) async -> Bool {
        guard let core else { return false }
        defer { invalidatePaygKeyCache() }
        do {
            let existingAccounts = try await core.queryPaygAccounts().map(\.account)
            let previousAccount = existingAccounts.first { $0.accountId == account.accountId }
            let providerChanged = previousAccount != nil && previousAccount?.providerId != account.providerId

            // A manual account replaces the automatic one of its provider. That row can come back later under the
            // same id, so its key has to go with it.
            let replacedAccounts = account.accountId.hasPrefix("auto_") ? [] : existingAccounts
                .filter { $0.isAuto && $0.providerId == account.providerId && $0.accountId != account.accountId }
            let currentSlots: [KeychainSecretAccount] = {
                var slots: [KeychainSecretAccount] = []
                if apiKey != nil || providerChanged {
                    slots.append(account.apiKeySlot)
                }
                if providerChanged, let prevSlot = previousAccount?.apiKeySlot, !slots.contains(prevSlot) {
                    slots.append(prevSlot)
                }
                return slots
            }()
            let outdatedSlots = currentSlots
                + replacedAccounts.flatMap { [$0.apiKeySlot, .providerApiKey($0.accountId)] }

            // Take old keys out before the accounts change and store the new one after, so that a failure half-way
            // can never pair one provider's key with another provider.
            var previousKeys: [(slot: KeychainSecretAccount, key: String)] = []
            do {
                for slot in outdatedSlots {
                    if let key = try secrets.loadSecret(account: slot) {
                        previousKeys.append((slot, key))
                        try secrets.deleteSecret(account: slot)
                    }
                }
                try await core.upsertPaygAccount(account)
            } catch {
                for previous in previousKeys {
                    try? secrets.saveSecret(previous.key, account: previous.slot)
                }
                throw error
            }
            for replaced in replacedAccounts {
                setPaygKeyRejected(false, accountId: replaced.accountId)
            }
            var postCommitError: Error? = nil
            if let apiKey {
                setPaygKeyRejected(false, accountId: account.accountId)
                // Stores nothing when blank. If Keychain save fails after the DB move committed, still run
                // provider invalidations below so the old provider's cached balance cannot resurrect auto rows.
                do {
                    try secrets.saveSecret(apiKey, account: account.apiKeySlot)
                } catch {
                    postCommitError = error
                }
            } else if providerChanged {
                setPaygKeyRejected(false, accountId: account.accountId)
            }
            if providerChanged, let prevPid = previousAccount?.providerId {
                let remainingPrev = existingAccounts.filter { $0.accountId != account.accountId && $0.providerId == prevPid }
                let remainingPrevKey = remainingPrev.count == 1
                    ? (try? secrets.loadSecret(account: remainingPrev[0].apiKeySlot))
                    : nil
                do {
                    try await core.invalidateProviderApiKeyChange(
                        providerId: prevPid,
                        newApiKey: remainingPrevKey,
                        purgeAutoPayg: remainingPrev.isEmpty
                    )
                } catch {
                    if postCommitError == nil { postCommitError = error }
                }
            }
            if apiKey != nil || providerChanged || !replacedAccounts.isEmpty {
                let activeKey = try? secrets.loadSecret(account: account.apiKeySlot)
                do {
                    try await core.invalidateProviderApiKeyChange(
                        providerId: account.providerId,
                        newApiKey: activeKey,
                        purgeAutoPayg: false
                    )
                } catch {
                    if postCommitError == nil { postCommitError = error }
                }
            }
            await reloadAllData()
            if let postCommitError {
                throw postCommitError
            }
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func deletePaygAccount(accountId: String) async -> Bool {
        guard let core else { return false }
        defer { invalidatePaygKeyCache() }
        do {
            let existingAccounts = try await core.queryPaygAccounts().map(\.account)
            let deletedAccount = existingAccounts.first(where: { $0.accountId == accountId })
            // Keep the account if its key cannot be removed: an automatic one may come back under the same id.
            try secrets.deleteSecret(account: .providerApiKey(accountId))
            if let account = deletedAccount {
                try secrets.deleteSecret(account: account.apiKeySlot)
            }
            setPaygKeyRejected(false, accountId: accountId)
            try await core.deletePaygAccount(accountId: accountId)
            if let providerId = deletedAccount?.providerId {
                let remaining = existingAccounts.filter { $0.accountId != accountId && $0.providerId == providerId }
                let remainingKey = remaining.count == 1
                    ? (try? secrets.loadSecret(account: remaining[0].apiKeySlot))
                    : nil
                try await core.invalidateProviderApiKeyChange(
                    providerId: providerId,
                    newApiKey: remainingKey,
                    purgeAutoPayg: remaining.isEmpty
                )
            }
            await reloadAllData()
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    private func setPaygKeyRejected(_ rejected: Bool, accountId: String) {
        let changed = rejected
            ? rejectedPaygKeyAccountIds.insert(accountId).inserted
            : rejectedPaygKeyAccountIds.remove(accountId) != nil
        if changed {
            userDefaults.set(rejectedPaygKeyAccountIds.sorted(), forKey: Self.rejectedPaygKeysKey)
        }
    }

    @discardableResult
    public func refreshPaygBalance(_ account: PaygAccountDTO, bypassCooldown: Bool = false) async -> OfficialBalanceApplyResultDTO? {
        guard let syncCoordinator else { return nil }
        let usedKey = try? secrets.loadSecret(account: account.apiKeySlot)
        // The key may be replaced while the request is running; an answer about the old one says nothing.
        func recordKeyRejected(_ rejected: Bool) {
            if (try? secrets.loadSecret(account: account.apiKeySlot)) == usedKey {
                setPaygKeyRejected(rejected, accountId: account.accountId)
            }
        }
        refreshingPaygAccountIds.insert(account.accountId)
        defer { refreshingPaygAccountIds.remove(account.accountId) }
        do {
            let result = try await syncCoordinator.refreshOfficialBalance(
                account: account,
                bypassCooldown: bypassCooldown
            )
            recordKeyRejected(false)
            lastErrorMessage = nil
            await reloadAllData()
            return result
        } catch is CancellationError {
            // The account was edited meanwhile; show its current state instead of an outdated answer.
            await reloadAllData()
            return nil
        } catch {
            if error is ProviderKeyRejectedError {
                recordKeyRejected(true)
            }
            lastErrorMessage = error.localizedDescription
            return nil
        }
    }

    @discardableResult
    public func upsertSubscriptionPlan(_ plan: SubscriptionPlanDTO) async -> Bool {
        guard let core else { return false }
        do {
            try await core.upsertSubscriptionPlan(plan)
            await reloadAllData()
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func setSubscriptionPlanEnabled(planId: String, enabled: Bool) async -> Bool {
        guard let core else { return false }
        do {
            try await core.setSubscriptionPlanEnabled(planId: planId, enabled: enabled)
            await reloadAllData()
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func deleteSubscriptionPlan(planId: String) async -> Bool {
        guard let core else { return false }
        do {
            try await core.deleteSubscriptionPlan(planId: planId)
            await reloadAllData()
            return true
        } catch {
            lastErrorMessage = error.localizedDescription
            return false
        }
    }

    @discardableResult
    public func provisionWorker(
        workerName: String?,
        cfApiToken: String?,
        cfAccountId: String?,
        bearerToken: String?,
        e2eeEnabled: Bool,
        e2eePassphrase: String?
    ) async -> CloudSyncProvisionOutcome? {
        guard let syncCoordinator else { return nil }
        syncSetupGeneration &+= 1
        isProvisioning = true
        provisionStep = .preparing
        lastErrorMessage = nil
        defer {
            isProvisioning = false
        }
        do {
            let outcome = try await syncCoordinator.provisionCloudflareWorker(
                workerName: workerName,
                cfApiToken: cfApiToken,
                cfAccountId: cfAccountId,
                bearerToken: bearerToken,
                e2eeEnabled: e2eeEnabled,
                e2eePassphrase: e2eePassphrase,
                onProgress: { [weak self] step in
                    self?.provisionStep = step
                }
            )
            latestPairingURI = outcome.pairingURI
            syncConfigRevision &+= 1
            await reloadAllData()
            if !isDemoMode && !stageDemoPairing {
                syncCoordinator.startForegroundPolling()
            }
            return outcome
        } catch {
            lastErrorMessage = error.localizedDescription
            return nil
        }
    }

    private func seedDemoDataIntoEngine() async {
        guard let core else { return }
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let hourMs: Int64 = 3_600_000
        let currentHour = (nowMs / hourMs) * hourMs
        let resetsFiveHours = nowMs + 3 * hourMs + 18 * 60_000
        let resetsSevenDays = nowMs + 4 * 86_400_000

        let pullPayload: [String: Any] = [
            "ok": true,
            "server_seq_ms": 999,
            "next_since_ms": 1000,
            "has_more": false,
            "items": [
                [
                    "mode": "plaintext",
                    "seq_ms": 500,
                    "device_id": "demo-win-ws",
                    "envelope": [
                        "schema_version": 1,
                        "device_id": "demo-win-ws",
                        "device_display_name": "Windows-Workstation",
                        "generated_at_ms": nowMs,
                        "since_watermark_ms": 0,
                        "hourly_deltas": [
                            [
                                "provider_id": "claude_code",
                                "model_id": "claude-sonnet-4-5",
                                "bucket_start_ms": currentHour - hourMs,
                                "request_count": 28,
                                "observable_step_count": 0,
                                "input_tokens": 820_000,
                                "output_tokens": 145_000,
                                "cache_read_tokens": 1_240_000,
                                "cache_write_tokens": 80_000,
                                "reasoning_tokens": 0,
                                "estimated_cost_micro_usd": 6_480_000,
                                "cache_saved_micro_usd": 1_850_000,
                                "total_duration_ms": 48_000,
                                "tps_sample_count": 28,
                                "tps_sum": 1960.0,
                                "max_output_tps": 84.2,
                                "updated_at_ms": nowMs - 120_000
                            ],
                            [
                                "provider_id": "codex",
                                "model_id": "gpt-5.3-codex",
                                "bucket_start_ms": currentHour,
                                "request_count": 19,
                                "observable_step_count": 0,
                                "input_tokens": 410_000,
                                "output_tokens": 92_000,
                                "cache_read_tokens": 600_000,
                                "cache_write_tokens": 0,
                                "reasoning_tokens": 35_000,
                                "estimated_cost_micro_usd": 3_120_000,
                                "cache_saved_micro_usd": 740_000,
                                "total_duration_ms": 29_000,
                                "tps_sample_count": 19,
                                "tps_sum": 1273.0,
                                "max_output_tps": 76.5,
                                "updated_at_ms": nowMs - 20_000
                            ]
                        ],
                        "subscription_snapshots": [
                            [
                                "plan_id": "claude_max_5x",
                                "provider_id": "claude_code",
                                "plan_name": "Claude Max 5x",
                                "window_id": "5h",
                                "window_label": "5h",
                                "used_percent": 78.4,
                                "resets_at_ms": resetsFiveHours,
                                "source": "local_estimation",
                                "monthly_fee_micro_usd": 200_000_000
                            ],
                            [
                                "plan_id": "claude_max_5x",
                                "provider_id": "claude_code",
                                "plan_name": "Claude Max 5x",
                                "window_id": "7d",
                                "window_label": "7d",
                                "used_percent": 41.0,
                                "resets_at_ms": resetsSevenDays,
                                "source": "local_estimation",
                                "monthly_fee_micro_usd": 200_000_000
                            ],
                            [
                                "plan_id": "chatgpt_pro",
                                "provider_id": "codex",
                                "plan_name": "ChatGPT Pro",
                                "window_id": "7d",
                                "window_label": "7d",
                                "used_percent": 34.2,
                                "resets_at_ms": resetsSevenDays,
                                "source": "official_header",
                                "monthly_fee_micro_usd": 200_000_000
                            ],
                            [
                                "plan_id": "chatgpt_pro",
                                "provider_id": "codex",
                                "plan_name": "ChatGPT Pro",
                                "window_id": "5h",
                                "window_label": "5h",
                                "used_percent": 12.5,
                                "resets_at_ms": resetsFiveHours,
                                "source": "official_header",
                                "monthly_fee_micro_usd": 200_000_000
                            ]
                        ],
                        "payg_snapshots": [
                            [
                                "account_id": "demo-ds-payg",
                                "provider_id": "deepseek_harness",
                                "account_name": "DeepSeek 官方账户",
                                "enabled": true,
                                "currency": "CNY",
                                "total_balance_micro": 125_400_000,
                                "granted_balance_micro": 20_000_000,
                                "topped_up_balance_micro": 105_400_000,
                                "remaining_manual_balance_micro_usd": NSNull(),
                                "monthly_budget_micro_usd": 50_000_000,
                                "today_cost_micro_usd": 1_850_000,
                                "month_cost_micro_usd": 18_420_000,
                                "fetched_at_ms": nowMs - 60_000,
                                "updated_at_ms": nowMs - 60_000
                            ]
                        ]
                    ]
                ],
                [
                    "mode": "plaintext",
                    "seq_ms": 999,
                    "device_id": "demo-mbp-m4",
                    "envelope": [
                        "schema_version": 1,
                        "device_id": "demo-mbp-m4",
                        "device_display_name": "MacBook-Pro",
                        "generated_at_ms": nowMs,
                        "since_watermark_ms": 0,
                        "hourly_deltas": [
                            [
                                "provider_id": "antigravity",
                                "model_id": "gemini-2.5-pro",
                                "bucket_start_ms": currentHour,
                                "request_count": 14,
                                "observable_step_count": 0,
                                "input_tokens": 510_000,
                                "output_tokens": 110_000,
                                "cache_read_tokens": 320_000,
                                "cache_write_tokens": 0,
                                "reasoning_tokens": 45_000,
                                "estimated_cost_micro_usd": 2_250_000,
                                "cache_saved_micro_usd": 310_000,
                                "total_duration_ms": 21_000,
                                "tps_sample_count": 14,
                                "tps_sum": 1148.0,
                                "max_output_tps": 96.4,
                                "updated_at_ms": nowMs - 10_000
                            ]
                        ],
                        "subscription_snapshots": []
                    ]
                ]
            ]
        ]

        if let data = try? JSONSerialization.data(withJSONObject: pullPayload),
           let body = String(data: data, encoding: .utf8) {
            _ = try? await core.ingestPullResponse(bodyJSON: body, e2eePassphrase: nil)
            _ = try? await core.updateSyncConfig(
                enabled: true,
                workerURL: "https://sync-demo.tokenvane.local",
                e2eeEnabled: false
            )
            connectionState = .live
        }
    }
}
