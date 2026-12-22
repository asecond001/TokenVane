@preconcurrency import ActivityKit
import Foundation

public enum LiveActivityError: LocalizedError, Equatable, Sendable {
    case activitiesDisabled

    public var errorDescription: String? {
        switch self {
        case .activitiesDisabled:
            return L10n.tr("live_activity.disabled", default: "请在系统设置开启实时活动权限")
        }
    }
}

@MainActor
public final class LiveActivityManager {
    public static let shared = LiveActivityManager()

    private static let lineagesKey = "tokenvane.live_activity_lineages_v1"

    /// The account each activity follows, by activity id. An activity's attributes are fixed, and the device they
    /// name may sign out or switch accounts.
    private var lineages: [String: QuotaLineage] {
        didSet {
            guard lineages != oldValue, let encoded = try? JSONEncoder().encode(lineages) else { return }
            UserDefaults.standard.set(encoded, forKey: Self.lineagesKey)
        }
    }

    private init() {
        lineages = UserDefaults.standard.data(forKey: Self.lineagesKey)
            .flatMap { try? JSONDecoder().decode([String: QuotaLineage].self, from: $0) } ?? [:]
    }

    private func row(
        followedBy activity: Activity<CodingSessionAttributes>,
        in rows: [RemoteSubscriptionSnapshotDTO]
    ) -> RemoteSubscriptionSnapshotDTO? {
        (lineages[activity.id] ?? QuotaLineage(rowId: Self.watchKey(activity.attributes))).successor(in: rows)
    }

    public static func computeStaleDate(resetsAtMs: Int64?, now: Date = Date()) -> Date {
        guard let resetsAtMs, resetsAtMs > 0 else {
            return now.addingTimeInterval(1800)
        }
        let resetDate = Date(timeIntervalSince1970: Double(resetsAtMs) / 1000.0)
        return resetDate > now ? resetDate : now.addingTimeInterval(60)
    }

    /// The other windows of the plan `row` belongs to. Merged rows of one account can go by different devices.
    static func companions(
        of row: RemoteSubscriptionSnapshotDTO,
        in rows: [RemoteSubscriptionSnapshotDTO]
    ) -> [CodingSessionAttributes.ContentState.CompanionWindow] {
        func plans(_ item: RemoteSubscriptionSnapshotDTO) -> Set<String> {
            Set((item.memberIds + [item.id]).map { id in
                id.hasSuffix("::\(item.windowId)") ? String(id.dropLast(item.windowId.count + 2)) : id
            })
        }
        let own = plans(row)
        var seen: Set<String> = [row.windowId]
        return rows.filter { other in
            guard other.providerId == row.providerId, !own.isDisjoint(with: plans(other)) else { return false }
            if let key = row.accountKey, let otherKey = other.accountKey, key != otherKey { return false }
            return seen.insert(other.windowId).inserted
        }
        .prefix(maxCompanions)
        .map { other in
            .init(
                windowId: other.windowId,
                usedPercent: other.usedPercent,
                resetsAtEpochSeconds: other.resetsAtMs.flatMap { $0 > 0 ? TimeInterval($0) / 1000.0 : nil }
            )
        }
    }

    /// The island shows three at most, and an activity's state is limited to 4 KB.
    private static let maxCompanions = 6

    /// Without a snapshot the quota still updates; today's usage keeps what was shown earlier the same day, or is
    /// left blank. It never becomes a zero.
    static func makeState(
        for row: RemoteSubscriptionSnapshotDTO,
        among rows: [RemoteSubscriptionSnapshotDTO] = [],
        snapshot: WidgetDashboardSnapshot?,
        previous: CodingSessionAttributes.ContentState?,
        now: Date,
        calendar: Calendar = .current
    ) -> CodingSessionAttributes.ContentState {
        // The asynchronous snapshot read can finish after midnight.
        let today = snapshot.flatMap { data -> WidgetDashboardSnapshot? in
            if let key = data.dayKey, !key.isEmpty {
                return key == TokenVaneFormatters.formatDayKey(now, timeZone: calendar.timeZone) ? data : nil
            }
            let generated = Date(timeIntervalSince1970: Double(data.generatedAtMs) / 1000)
            return calendar.isDate(generated, inSameDayAs: now) ? data : nil
        }
        let earlierToday = previous.flatMap {
            calendar.isDate(Date(timeIntervalSince1970: $0.updatedAtEpochSeconds), inSameDayAs: now) ? $0 : nil
        }
        let cost = today.map {
            TokenVaneFormatters.formatCurrency($0.todayCostMicroUsd, currency: $0.currency, rateString: $0.usdToCnyRate)
        }
        return CodingSessionAttributes.ContentState(
            usedPercent: row.usedPercent,
            resetsAtEpochSeconds: row.resetsAtMs.flatMap { $0 > 0 ? TimeInterval($0) / 1000.0 : nil },
            todayTokens: today?.todayTokens ?? earlierToday?.todayTokens,
            todayCostFormatted: cost ?? earlierToday?.todayCostFormatted ?? "—",
            latestTps: today?.latestOutputTps,
            updatedAtEpochSeconds: now.timeIntervalSince1970,
            companions: companions(of: row, in: rows)
        )
    }

    public func toggleWatch(
        subscription: RemoteSubscriptionSnapshotDTO,
        among rows: [RemoteSubscriptionSnapshotDTO],
        snapshot: () async -> WidgetDashboardSnapshot?
    ) async throws -> Bool {
        // Two devices on one account may each have been pinned before their rows were merged.
        let existing = Activity<CodingSessionAttributes>.activities.filter {
            row(followedBy: $0, in: rows)?.id == subscription.id
        }
        if !existing.isEmpty {
            for activity in existing {
                await activity.end(nil, dismissalPolicy: .immediate)
            }
            return false
        }

        guard ActivityAuthorizationInfo().areActivitiesEnabled else {
            throw LiveActivityError.activitiesDisabled
        }

        let attributes = CodingSessionAttributes(
            deviceId: subscription.deviceId,
            deviceName: subscription.deviceDisplayName,
            providerId: subscription.providerId,
            providerName: TokenVaneFormatters.providerDisplayName(subscription.providerId),
            planId: subscription.planId,
            planName: subscription.planName,
            windowId: subscription.windowId,
            windowLabel: TokenVaneFormatters.formatWindowLabel(subscription.windowLabel)
        )
        let today = await snapshot()
        // A second tap may have started it while the figures were read.
        guard !Activity<CodingSessionAttributes>.activities.contains(where: {
            row(followedBy: $0, in: rows)?.id == subscription.id
        }) else { return true }
        let now = Date()
        let state = Self.makeState(for: subscription, among: rows, snapshot: today, previous: nil, now: now)
        let staleDate = Self.computeStaleDate(resetsAtMs: subscription.resetsAtMs, now: now)
        let content = ActivityContent(state: state, staleDate: staleDate)
        let activity = try Activity.request(attributes: attributes, content: content, pushType: nil)
        lineages[activity.id] = QuotaLineage(subscription)
        return true
    }

    public func refreshActiveActivities(
        subscriptions: [RemoteSubscriptionSnapshotDTO],
        snapshot: WidgetDashboardSnapshot?
    ) async {
        let activities = Activity<CodingSessionAttributes>.activities
        let activeIds = Set(activities.map(\.id))
        var nextLineages = lineages.filter { activeIds.contains($0.key) }
        defer { lineages = nextLineages }

        for activity in activities {
            guard let match = row(followedBy: activity, in: subscriptions) else { continue }
            nextLineages[activity.id] = QuotaLineage(match)
            let now = Date()
            let previousState = activity.content.state
            let updatedState = Self.makeState(
                for: match, among: subscriptions, snapshot: snapshot, previous: previousState, now: now
            )
            let staleDate = Self.computeStaleDate(resetsAtMs: match.resetsAtMs, now: now)
            if Self.isSemanticallyEqual(previousState, updatedState)
                && Self.datesWithinTolerance(activity.content.staleDate, staleDate) {
                continue
            }
            let content = ActivityContent(state: updatedState, staleDate: staleDate)
            await activity.update(content)
        }
    }

    private static func isSemanticallyEqual(
        _ lhs: CodingSessionAttributes.ContentState,
        _ rhs: CodingSessionAttributes.ContentState
    ) -> Bool {
        lhs.usedPercent == rhs.usedPercent
            && lhs.resetsAtEpochSeconds == rhs.resetsAtEpochSeconds
            && lhs.todayTokens == rhs.todayTokens
            && lhs.todayCostFormatted == rhs.todayCostFormatted
            && lhs.latestTps == rhs.latestTps
            && lhs.companions == rhs.companions
    }

    private static func datesWithinTolerance(_ lhs: Date?, _ rhs: Date?) -> Bool {
        switch (lhs, rhs) {
        case (nil, nil): return true
        case (let a?, let b?): return abs(a.timeIntervalSince(b)) <= 30
        default: return false
        }
    }

    /// Ids of the rows that have a running activity.
    public func watchedRowIds(in rows: [RemoteSubscriptionSnapshotDTO]) -> Set<String> {
        Set(Activity<CodingSessionAttributes>.activities.compactMap { row(followedBy: $0, in: rows)?.id })
    }

    private static func watchKey(_ attributes: CodingSessionAttributes) -> String {
        "\(attributes.deviceId)::\(attributes.planId)::\(attributes.windowId)"
    }
}
