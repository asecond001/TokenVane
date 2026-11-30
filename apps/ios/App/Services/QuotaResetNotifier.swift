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

public enum QuotaResetDetector {
    public static let scheduledIdentifierPrefix = "quota-reset-scheduled::"

    public static func scheduledNotificationIdentifier(subscriptionId: String, resetsAtMs: Int64) -> String {
        "\(scheduledIdentifierPrefix)\(subscriptionId)::\(resetsAtMs)"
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
            guard pct >= 5.0,
                  let resetsAtMs = sub.resetsAtMs,
                  resetsAtMs > minFireMs,
                  resetsAtMs <= maxFireMs,
                  seenSubIds.insert(sub.id).inserted else {
                continue
            }
            planned.append(PlannedResetNotification(
                id: scheduledNotificationIdentifier(subscriptionId: sub.id, resetsAtMs: resetsAtMs),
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
            let significantDrop = (prev.usedPercent >= 15.0 && drop >= 15.0)
            let zeroedAfterUse = (prev.usedPercent >= 5.0 && currentPct < 1.0)
            let isChronological = sub.updatedAtMs >= prev.updatedAtMs
            let resetToken = "\(sub.resetsAtMs ?? 0):\(Int(currentPct.rounded()))"
            let coveredByScheduled = prev.scheduledResetAtMs.map { nowMs >= $0 && currentPct < 1.0 } ?? false

            if isChronological && (significantDrop || zeroedAfterUse) && prev.lastNotifiedResetToken != resetToken {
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
                let retainedToken = currentPct >= 10.0 ? nil : prev.lastNotifiedResetToken
                let retainedScheduled: Int64? = {
                    guard let scheduled = prev.scheduledResetAtMs,
                          nowMs < scheduled,
                          sub.resetsAtMs == scheduled else {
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

    private func reconcileSchedule(
        for subscriptions: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64
    ) async {
        let planned = QuotaResetDetector.planScheduledNotifications(for: subscriptions, nowMs: nowMs)
        let scheduledOK: Bool
        if let customSchedule {
            scheduledOK = await customSchedule(planned)
        } else if !Self.isRunningUnderTests {
            scheduledOK = await reconcileScheduledNotifications(planned)
        } else {
            scheduledOK = false
        }

        guard scheduledOK else { return }
        let plannedBySub = Dictionary(
            planned.map { ($0.subscriptionId, $0.resetsAtMs) },
            uniquingKeysWith: { first, _ in first }
        )
        var changed = false
        for (subId, baseline) in baselines {
            let nextScheduled = plannedBySub[subId]
            if nextScheduled != nil && baseline.scheduledResetAtMs != nextScheduled {
                baselines[subId] = QuotaBaseline(
                    usedPercent: baseline.usedPercent,
                    resetsAtMs: baseline.resetsAtMs,
                    updatedAtMs: baseline.updatedAtMs,
                    lastNotifiedResetToken: baseline.lastNotifiedResetToken,
                    scheduledResetAtMs: nextScheduled
                )
                changed = true
            } else if nextScheduled == nil, let existing = baseline.scheduledResetAtMs, nowMs < existing {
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
                event.windowLabel,
                Int64(event.previousPercent.rounded()),
                Int64(event.currentPercent.rounded())
            )
            content.sound = .default
            let identifier = "quota-reset-\(event.id)-\(Int(Date().timeIntervalSince1970))"
            let request = UNNotificationRequest(identifier: identifier, content: content, trigger: nil)
            try? await center.add(request)
        }
    }

    private func reconcileScheduledNotifications(_ planned: [PlannedResetNotification]) async -> Bool {
        guard await requestAuthorizationIfNeeded() else { return false }
        let center = UNUserNotificationCenter.current()
        let pending = await center.pendingNotificationRequests()
        let desiredIds = Set(planned.map(\.id))

        let obsoleteIds = pending
            .map(\.identifier)
            .filter { $0.hasPrefix(QuotaResetDetector.scheduledIdentifierPrefix) && !desiredIds.contains($0) }
        if !obsoleteIds.isEmpty {
            center.removePendingNotificationRequests(withIdentifiers: obsoleteIds)
        }

        let existingIds = Set(pending.map(\.identifier))
        var utcCalendar = Calendar(identifier: .gregorian)
        utcCalendar.timeZone = TimeZone(secondsFromGMT: 0) ?? .gmt

        for item in planned where !existingIds.contains(item.id) {
            let fireDate = Date(timeIntervalSince1970: Double(item.resetsAtMs) / 1000.0)
            var components = utcCalendar.dateComponents([.year, .month, .day, .hour, .minute, .second], from: fireDate)
            components.calendar = utcCalendar
            components.timeZone = utcCalendar.timeZone

            let content = UNMutableNotificationContent()
            content.title = L10n.trFormat("notification.quota_reset.title", default: "%@ 配额已重置", item.planName)
            content.body = L10n.trFormat(
                "notification.quota_reset.scheduled_body",
                default: "%@ · %@ 已到重置时间（此前已用 %lld%%）",
                item.deviceDisplayName,
                item.windowLabel,
                Int64(item.usedPercent.rounded())
            )
            content.sound = .default

            let trigger = UNCalendarNotificationTrigger(dateMatching: components, repeats: false)
            let request = UNNotificationRequest(identifier: item.id, content: content, trigger: trigger)
            try? await center.add(request)
        }
        return true
    }

    nonisolated public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }
}
