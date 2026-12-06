import Foundation
@preconcurrency import UserNotifications

public struct QuotaBaseline: Codable, Equatable, Sendable {
    public let usedPercent: Double
    public let resetsAtMs: Int64?
    public let updatedAtMs: Int64
    public let lastNotifiedResetToken: String?
    public let scheduledResetAtMs: Int64?

    public init(
        usedPercent: Double,
        resetsAtMs: Int64?,
        updatedAtMs: Int64,
        lastNotifiedResetToken: String? = nil,
        scheduledResetAtMs: Int64? = nil
    ) {
        self.usedPercent = usedPercent
        self.resetsAtMs = resetsAtMs
        self.updatedAtMs = updatedAtMs
        self.lastNotifiedResetToken = lastNotifiedResetToken
        self.scheduledResetAtMs = scheduledResetAtMs
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        self.usedPercent = try container.decode(Double.self, forKey: .usedPercent)
        self.resetsAtMs = try container.decodeIfPresent(Int64.self, forKey: .resetsAtMs)
        self.updatedAtMs = try container.decode(Int64.self, forKey: .updatedAtMs)
        self.lastNotifiedResetToken = try container.decodeIfPresent(String.self, forKey: .lastNotifiedResetToken)
        self.scheduledResetAtMs = try container.decodeIfPresent(Int64.self, forKey: .scheduledResetAtMs)
    }
}

public struct PlannedResetNotification: Equatable, Identifiable, Sendable {
    public let id: String
    public let subscriptionId: String
    public let deviceDisplayName: String
    public let providerId: String
    public let planName: String
    public let windowLabel: String
    public let usedPercent: Double
    public let resetsAtMs: Int64

    public init(
        id: String,
        subscriptionId: String,
        deviceDisplayName: String,
        providerId: String,
        planName: String,
        windowLabel: String,
        usedPercent: Double,
        resetsAtMs: Int64
    ) {
        self.id = id
        self.subscriptionId = subscriptionId
        self.deviceDisplayName = deviceDisplayName
        self.providerId = providerId
        self.planName = planName
        self.windowLabel = windowLabel
        self.usedPercent = usedPercent
        self.resetsAtMs = resetsAtMs
    }
}

public struct QuotaResetEvent: Equatable, Identifiable, Sendable {
    public let id: String
    public let deviceDisplayName: String
    public let providerId: String
    public let planName: String
    public let windowLabel: String
    public let previousPercent: Double
    public let currentPercent: Double

    public init(
        id: String,
        deviceDisplayName: String,
        providerId: String,
        planName: String,
        windowLabel: String,
        previousPercent: Double,
        currentPercent: Double
    ) {
        self.id = id
        self.deviceDisplayName = deviceDisplayName
        self.providerId = providerId
        self.planName = planName
        self.windowLabel = windowLabel
        self.previousPercent = previousPercent
        self.currentPercent = currentPercent
    }
}

public enum NotificationPermissionState: String, Equatable, Sendable {
    case authorized
    case denied
    case notDetermined
}

public struct NotificationStatusSnapshot: Equatable, Sendable {
    public let permission: NotificationPermissionState
    public let pendingCount: Int
    public let nextFireAtMs: Int64?

    public init(permission: NotificationPermissionState, pendingCount: Int, nextFireAtMs: Int64?) {
        self.permission = permission
        self.pendingCount = pendingCount
        self.nextFireAtMs = nextFireAtMs
    }
}

public enum QuotaResetDetector {
    public static let scheduledIdentifierPrefix = "quota-reset-scheduled::"
    public static let testNotificationIdentifier = "tokenvane-quota-reset-test"
    public static let scheduleRescheduleToleranceMs: Int64 = 60_000
    public static let coveredResetToleranceMs: Int64 = 120_000

    public static func scheduledNotificationIdentifier(subscriptionId: String) -> String {
        "\(scheduledIdentifierPrefix)\(subscriptionId)"
    }

    public static func planScheduledNotifications(
        for subscriptions: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64,
        maxCount: Int = 48
    ) -> [PlannedResetNotification] {
        guard maxCount > 0 else { return [] }
        let minFireMs = nowMs + 5_000
        let maxFireMs = nowMs + 30 * 86_400_000

        var seenSubIds = Set<String>()
        var planned: [PlannedResetNotification] = []
        for sub in subscriptions {
            let pct = sub.usedPercent.isFinite ? max(0.0, sub.usedPercent) : 0.0
            guard pct > 0.0,
                  let resetsAtMs = sub.resetsAtMs,
                  resetsAtMs > minFireMs,
                  resetsAtMs <= maxFireMs,
                  seenSubIds.insert(sub.id).inserted else {
                continue
            }
            planned.append(PlannedResetNotification(
                id: scheduledNotificationIdentifier(subscriptionId: sub.id),
                subscriptionId: sub.id,
                deviceDisplayName: sub.deviceDisplayName,
                providerId: sub.providerId,
                planName: sub.planName,
                windowLabel: sub.windowLabel,
                usedPercent: pct,
                resetsAtMs: resetsAtMs
            ))
        }
        planned.sort { lhs, rhs in
            if lhs.resetsAtMs != rhs.resetsAtMs {
                return lhs.resetsAtMs < rhs.resetsAtMs
            }
            return lhs.subscriptionId < rhs.subscriptionId
        }
        return Array(planned.prefix(maxCount))
    }

    public static func detectResets(
        previous: [String: QuotaBaseline],
        current: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64
    ) -> (events: [QuotaResetEvent], baselines: [String: QuotaBaseline]) {
        var nextBaselines = previous
        var events: [QuotaResetEvent] = []

        for sub in current {
            let currentPct = sub.usedPercent.isFinite ? max(0.0, sub.usedPercent) : 0.0
            guard let prev = previous[sub.id] else {
                nextBaselines[sub.id] = QuotaBaseline(
                    usedPercent: currentPct,
                    resetsAtMs: sub.resetsAtMs,
                    updatedAtMs: sub.updatedAtMs,
                    lastNotifiedResetToken: nil,
                    scheduledResetAtMs: nil
                )
                continue
            }

            let drop = prev.usedPercent - currentPct
            let significantDrop = (prev.usedPercent >= 10.0 && drop >= 10.0)
            let zeroedAfterUse = (prev.usedPercent >= 1.0 && currentPct < 0.5)
            let cycleRolledOver: Bool = {
                guard let prevReset = prev.resetsAtMs,
                      prevReset > 0,
                      prev.usedPercent >= 1.0,
                      nowMs >= prevReset else {
                    return false
                }
                if let currReset = sub.resetsAtMs, currReset > 0 {
                    return currReset > prevReset + coveredResetToleranceMs
                }
                return true
            }()
            let isChronological = sub.updatedAtMs >= prev.updatedAtMs
            let resetToken = "\(sub.resetsAtMs ?? 0):\(Int(currentPct.rounded()))"
            let coveredByScheduled: Bool = {
                guard let scheduled = prev.scheduledResetAtMs else { return false }
                let nearOrAfterScheduled = nowMs >= scheduled - coveredResetToleranceMs
                    && nowMs <= scheduled + 30 * 60_000
                return nearOrAfterScheduled && (currentPct < 0.5 || cycleRolledOver)
            }()

            if isChronological && (significantDrop || zeroedAfterUse || cycleRolledOver) && prev.lastNotifiedResetToken != resetToken {
                if !coveredByScheduled {
                    events.append(QuotaResetEvent(
                        id: sub.id,
                        deviceDisplayName: sub.deviceDisplayName,
                        providerId: sub.providerId,
                        planName: sub.planName,
                        windowLabel: sub.windowLabel,
                        previousPercent: prev.usedPercent,
                        currentPercent: currentPct
                    ))
                }
                nextBaselines[sub.id] = QuotaBaseline(
                    usedPercent: currentPct,
                    resetsAtMs: sub.resetsAtMs,
                    updatedAtMs: max(prev.updatedAtMs, sub.updatedAtMs),
                    lastNotifiedResetToken: resetToken,
                    scheduledResetAtMs: nil
                )
            } else {
                let retainedToken = currentPct >= 5.0 ? nil : prev.lastNotifiedResetToken
                let retainedScheduled: Int64? = {
                    guard let scheduled = prev.scheduledResetAtMs,
                          nowMs < scheduled + coveredResetToleranceMs,
                          let currReset = sub.resetsAtMs,
                          abs(currReset - scheduled) <= coveredResetToleranceMs else {
                        return nil
                    }
                    return scheduled
                }()
                nextBaselines[sub.id] = QuotaBaseline(
                    usedPercent: isChronological ? currentPct : prev.usedPercent,
                    resetsAtMs: isChronological ? sub.resetsAtMs : prev.resetsAtMs,
                    updatedAtMs: max(prev.updatedAtMs, sub.updatedAtMs),
                    lastNotifiedResetToken: retainedToken,
                    scheduledResetAtMs: retainedScheduled
                )
            }
        }

        return (events, nextBaselines)
    }
}

@MainActor
public final class QuotaResetNotifier: NSObject, UNUserNotificationCenterDelegate {
    public static let shared = QuotaResetNotifier()

    private static let baselinesKey = "tokenvane.quota_reset_baselines_v1"
    private static let enabledKey = "tokenvane.quota_reset_notifications_enabled"

    private let defaults: UserDefaults
    private let customDeliver: (@Sendable ([QuotaResetEvent]) async -> Void)?
    private let customSchedule: (@Sendable ([PlannedResetNotification]) async -> Bool)?
    private var baselines: [String: QuotaBaseline]
    private var didRequestPermission = false

    public var notificationsEnabled: Bool {
        get {
            if defaults.object(forKey: Self.enabledKey) == nil {
                return true
            }
            return defaults.bool(forKey: Self.enabledKey)
        }
        set {
            defaults.set(newValue, forKey: Self.enabledKey)
        }
    }

    public init(
        userDefaults: UserDefaults = .standard,
        installCenterDelegate: Bool = true,
        customDeliver: (@Sendable ([QuotaResetEvent]) async -> Void)? = nil,
        customSchedule: (@Sendable ([PlannedResetNotification]) async -> Bool)? = nil
    ) {
        self.defaults = userDefaults
        self.customDeliver = customDeliver
        self.customSchedule = customSchedule
        if let data = userDefaults.data(forKey: Self.baselinesKey),
           let decoded = try? JSONDecoder().decode([String: QuotaBaseline].self, from: data) {
            self.baselines = decoded
        } else {
            self.baselines = [:]
        }
        super.init()
        if installCenterDelegate && !Self.isRunningUnderTests {
            UNUserNotificationCenter.current().delegate = self
        }
    }

    private static var isRunningUnderTests: Bool {
        ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil
            || ProcessInfo.processInfo.arguments.contains("--uitest-seed-demo")
            || ProcessInfo.processInfo.arguments.contains("--uitest-stage-pairing")
    }

    @discardableResult
    public func processSubscriptions(
        _ subscriptions: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000)
    ) async -> [QuotaResetEvent] {
        let outcome = QuotaResetDetector.detectResets(
            previous: baselines,
            current: subscriptions,
            nowMs: nowMs
        )
        baselines = outcome.baselines
        persistBaselines()

        guard notificationsEnabled else {
            await cancelAllScheduledNotifications()
            return outcome.events
        }

        if !outcome.events.isEmpty {
            if let customDeliver {
                await customDeliver(outcome.events)
            } else if !Self.isRunningUnderTests {
                await deliverLocalNotifications(outcome.events)
            }
        }

        await reconcileSchedule(for: subscriptions, nowMs: nowMs)
        return outcome.events
    }

    public func reconcileScheduleNow(
        for subscriptions: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000)
    ) async {
        guard notificationsEnabled else {
            await cancelAllScheduledNotifications()
            return
        }
        await reconcileSchedule(for: subscriptions, nowMs: nowMs)
    }

    public func cancelAllScheduledNotifications() async {
        var changed = false
        for (key, baseline) in baselines where baseline.scheduledResetAtMs != nil {
            baselines[key] = QuotaBaseline(
                usedPercent: baseline.usedPercent,
                resetsAtMs: baseline.resetsAtMs,
                updatedAtMs: baseline.updatedAtMs,
                lastNotifiedResetToken: baseline.lastNotifiedResetToken,
                scheduledResetAtMs: nil
            )
            changed = true
        }
        if changed {
            persistBaselines()
        }
        if let customSchedule {
            _ = await customSchedule([])
            return
        }
        guard !Self.isRunningUnderTests else { return }
        let center = UNUserNotificationCenter.current()
        let pending = await center.pendingNotificationRequests()
        let ids = pending
            .map(\.identifier)
            .filter { $0.hasPrefix(QuotaResetDetector.scheduledIdentifierPrefix) }
        if !ids.isEmpty {
            center.removePendingNotificationRequests(withIdentifiers: ids)
        }
    }

    public func clearBaselines() {
        baselines = [:]
        defaults.removeObject(forKey: Self.baselinesKey)
    }

    public func requestAuthorizationIfNeeded() async -> Bool {
        guard !Self.isRunningUnderTests else { return false }
        let center = UNUserNotificationCenter.current()
        let settings = await center.notificationSettings()
        switch settings.authorizationStatus {
        case .notDetermined:
            guard !didRequestPermission else { return false }
            didRequestPermission = true
            return (try? await center.requestAuthorization(options: [.alert, .sound])) ?? false
        case .authorized, .provisional, .ephemeral:
            return true
        case .denied:
            return false
        @unknown default:
            return false
        }
    }

    public func requestAuthorizationExplicitly() async -> Bool {
        guard !Self.isRunningUnderTests else { return false }
        let center = UNUserNotificationCenter.current()
        let settings = await center.notificationSettings()
        switch settings.authorizationStatus {
        case .notDetermined:
            didRequestPermission = true
            return (try? await center.requestAuthorization(options: [.alert, .sound])) ?? false
        case .authorized, .provisional, .ephemeral:
            return true
        case .denied:
            return false
        @unknown default:
            return false
        }
    }

    public func currentStatusSnapshot() async -> NotificationStatusSnapshot {
        guard !Self.isRunningUnderTests else {
            return NotificationStatusSnapshot(permission: .notDetermined, pendingCount: 0, nextFireAtMs: nil)
        }
        let center = UNUserNotificationCenter.current()
        let settings = await center.notificationSettings()
        let permission: NotificationPermissionState
        switch settings.authorizationStatus {
        case .authorized, .provisional, .ephemeral:
            permission = .authorized
        case .denied:
            permission = .denied
        case .notDetermined:
            permission = .notDetermined
        @unknown default:
            permission = .notDetermined
        }

        let pending = await center.pendingNotificationRequests()
        let scheduled = pending.filter { $0.identifier.hasPrefix(QuotaResetDetector.scheduledIdentifierPrefix) }
        let nextFireMs = scheduled.compactMap { Self.pendingFireTimestampMs(for: $0) }.min()
        return NotificationStatusSnapshot(
            permission: permission,
            pendingCount: scheduled.count,
            nextFireAtMs: nextFireMs
        )
    }

    public func sendTestNotification(delaySeconds: TimeInterval = 3) async -> Bool {
        guard !Self.isRunningUnderTests else { return false }
        guard await requestAuthorizationExplicitly() else { return false }

        let center = UNUserNotificationCenter.current()
        center.removePendingNotificationRequests(withIdentifiers: [QuotaResetDetector.testNotificationIdentifier])

        let content = UNMutableNotificationContent()
        content.title = L10n.tr("notification.test.title", default: "TokenVane 通知通道正常")
        content.body = L10n.tr("notification.test.body", default: "配额窗口重置时将在此收到提醒。")
        content.sound = .default
        content.interruptionLevel = .active
        content.relevanceScore = 0.9

        let trigger = UNTimeIntervalNotificationTrigger(timeInterval: max(1.0, delaySeconds), repeats: false)
        let request = UNNotificationRequest(
            identifier: QuotaResetDetector.testNotificationIdentifier,
            content: content,
            trigger: trigger
        )
        do {
            try await center.add(request)
            return true
        } catch {
            return false
        }
    }

    private static func pendingFireTimestampMs(for request: UNNotificationRequest) -> Int64? {
        if let stored = (request.content.userInfo["resetsAtMs"] as? NSNumber)?.int64Value, stored > 0 {
            return stored
        }
        if let intervalTrigger = request.trigger as? UNTimeIntervalNotificationTrigger,
           let nextDate = intervalTrigger.nextTriggerDate() {
            return Int64(nextDate.timeIntervalSince1970 * 1000)
        }
        if let calendarTrigger = request.trigger as? UNCalendarNotificationTrigger,
           let nextDate = calendarTrigger.nextTriggerDate() {
            return Int64(nextDate.timeIntervalSince1970 * 1000)
        }
        return nil
    }

    private func reconcileSchedule(
        for subscriptions: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64
    ) async {
        let planned = QuotaResetDetector.planScheduledNotifications(for: subscriptions, nowMs: nowMs)
        let confirmedIds: Set<String>
        if let customSchedule {
            let ok = await customSchedule(planned)
            confirmedIds = ok ? Set(planned.map(\.subscriptionId)) : []
        } else if !Self.isRunningUnderTests {
            confirmedIds = await reconcileScheduledNotifications(planned, nowMs: nowMs)
        } else {
            confirmedIds = []
        }

        let plannedBySub = Dictionary(
            planned.map { ($0.subscriptionId, $0.resetsAtMs) },
            uniquingKeysWith: { first, _ in first }
        )
        var changed = false
        for (subId, baseline) in baselines {
            if confirmedIds.contains(subId), let nextScheduled = plannedBySub[subId] {
                if baseline.scheduledResetAtMs != nextScheduled {
                    baselines[subId] = QuotaBaseline(
                        usedPercent: baseline.usedPercent,
                        resetsAtMs: baseline.resetsAtMs,
                        updatedAtMs: baseline.updatedAtMs,
                        lastNotifiedResetToken: baseline.lastNotifiedResetToken,
                        scheduledResetAtMs: nextScheduled
                    )
                    changed = true
                }
            } else if baseline.scheduledResetAtMs != nil {
                baselines[subId] = QuotaBaseline(
                    usedPercent: baseline.usedPercent,
                    resetsAtMs: baseline.resetsAtMs,
                    updatedAtMs: baseline.updatedAtMs,
                    lastNotifiedResetToken: baseline.lastNotifiedResetToken,
                    scheduledResetAtMs: nil
                )
                changed = true
            }
        }
        if changed {
            persistBaselines()
        }
    }

    private func persistBaselines() {
        if let encoded = try? JSONEncoder().encode(baselines) {
            defaults.set(encoded, forKey: Self.baselinesKey)
        }
    }

    private func deliverLocalNotifications(_ events: [QuotaResetEvent]) async {
        guard await requestAuthorizationIfNeeded() else { return }
        let center = UNUserNotificationCenter.current()

        for event in events {
            let content = UNMutableNotificationContent()
            content.title = L10n.trFormat("notification.quota_reset.title", default: "%@ 配额已重置", event.planName)
            content.body = L10n.trFormat(
                "notification.quota_reset.body",
                default: "%@ · %@ %lld%% → %lld%%",
                event.deviceDisplayName,
                TokenVaneFormatters.formatWindowLabel(event.windowLabel),
                Int64(event.previousPercent.rounded()),
                Int64(event.currentPercent.rounded())
            )
            content.sound = .default
            content.interruptionLevel = .active
            content.relevanceScore = 0.9
            let identifier = "quota-reset-\(event.id)-\(Int(Date().timeIntervalSince1970))"
            let request = UNNotificationRequest(identifier: identifier, content: content, trigger: nil)
            try? await center.add(request)
        }
    }

    private func reconcileScheduledNotifications(
        _ planned: [PlannedResetNotification],
        nowMs: Int64
    ) async -> Set<String> {
        let center = UNUserNotificationCenter.current()
        let pending = await center.pendingNotificationRequests()
        let desiredIds = Set(planned.map(\.id))

        let obsoleteIds = pending
            .map(\.identifier)
            .filter { $0.hasPrefix(QuotaResetDetector.scheduledIdentifierPrefix) && !desiredIds.contains($0) }
        if !obsoleteIds.isEmpty {
            center.removePendingNotificationRequests(withIdentifiers: obsoleteIds)
        }

        // Only prompt for notification permission once there is at least one active window to arm.
        guard !planned.isEmpty else { return [] }
        guard await requestAuthorizationIfNeeded() else { return [] }

        let existingById = Dictionary(
            pending.map { ($0.identifier, $0) },
            uniquingKeysWith: { first, _ in first }
        )

        var confirmedSubIds = Set<String>()
        for item in planned {
            if let existing = existingById[item.id],
               let existingTargetMs = Self.pendingFireTimestampMs(for: existing),
               existingTargetMs > nowMs,
               abs(existingTargetMs - item.resetsAtMs) <= QuotaResetDetector.scheduleRescheduleToleranceMs {
                confirmedSubIds.insert(item.subscriptionId)
                continue
            }

            let delaySeconds = max(1.0, Double(item.resetsAtMs - nowMs) / 1000.0)
            let content = UNMutableNotificationContent()
            content.title = L10n.trFormat("notification.quota_reset.title", default: "%@ 配额已重置", item.planName)
            content.body = L10n.trFormat(
                "notification.quota_reset.scheduled_body",
                default: "%@ · %@ 已到重置时间（此前已用 %lld%%）",
                item.deviceDisplayName,
                TokenVaneFormatters.formatWindowLabel(item.windowLabel),
                Int64(item.usedPercent.rounded())
            )
            content.sound = .default
            content.interruptionLevel = .active
            content.relevanceScore = 0.9
            content.userInfo = ["resetsAtMs": NSNumber(value: item.resetsAtMs)]

            let trigger = UNTimeIntervalNotificationTrigger(timeInterval: delaySeconds, repeats: false)
            let request = UNNotificationRequest(identifier: item.id, content: content, trigger: trigger)
            do {
                try await center.add(request)
                confirmedSubIds.insert(item.subscriptionId)
            } catch {
                // Leave unconfirmed so immediate reset detection remains armed as a fallback.
            }
        }
        return confirmedSubIds
    }

    nonisolated public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }
}
