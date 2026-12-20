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

    private init() {}

    public static func computeStaleDate(resetsAtMs: Int64?, now: Date = Date()) -> Date {
        guard let resetsAtMs, resetsAtMs > 0 else {
            return now.addingTimeInterval(1800)
        }
        let resetDate = Date(timeIntervalSince1970: Double(resetsAtMs) / 1000.0)
        return resetDate > now ? resetDate : now.addingTimeInterval(60)
    }

    public func toggleWatch(
        subscription: RemoteSubscriptionSnapshotDTO,
        todayCostFormatted: String,
        latestTps: Double?
    ) async throws -> Bool {
        // Two devices on one account may each have been pinned before their rows were merged.
        let existing = Activity<CodingSessionAttributes>.activities.filter {
            subscription.covers(Self.watchKey($0.attributes))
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
        let normalizedResetMs = subscription.resetsAtMs.flatMap { $0 > 0 ? $0 : nil }
        let now = Date()
        let state = CodingSessionAttributes.ContentState(
            usedPercent: subscription.usedPercent,
            resetsAtEpochSeconds: normalizedResetMs.map { TimeInterval($0) / 1000.0 },
            todayCostFormatted: todayCostFormatted,
            latestTps: latestTps,
            updatedAtEpochSeconds: now.timeIntervalSince1970
        )
        let staleDate = Self.computeStaleDate(resetsAtMs: normalizedResetMs, now: now)
        let content = ActivityContent(state: state, staleDate: staleDate)
        _ = try Activity.request(attributes: attributes, content: content, pushType: nil)
        return true
    }

    public func refreshActiveActivities(
        subscriptions: [RemoteSubscriptionSnapshotDTO],
        snapshot: WidgetDashboardSnapshot?
    ) async {
        let costFormatted: String
        if let snapshot {
            costFormatted = TokenVaneFormatters.formatCurrency(
                snapshot.todayCostMicroUsd,
                currency: snapshot.currency,
                rateString: snapshot.usdToCnyRate
            )
        } else {
            costFormatted = "$0.00"
        }

        let now = Date()
        for activity in Activity<CodingSessionAttributes>.activities {
            let key = Self.watchKey(activity.attributes)
            let match = subscriptions.first { $0.covers(key) }
            guard let match else { continue }
            let normalizedResetMs = match.resetsAtMs.flatMap { $0 > 0 ? $0 : nil }
            let updatedState = CodingSessionAttributes.ContentState(
                usedPercent: match.usedPercent,
                resetsAtEpochSeconds: normalizedResetMs.map { TimeInterval($0) / 1000.0 },
                todayCostFormatted: costFormatted,
                latestTps: snapshot?.latestOutputTps,
                updatedAtEpochSeconds: now.timeIntervalSince1970
            )
            let staleDate = Self.computeStaleDate(resetsAtMs: normalizedResetMs, now: now)
            let content = ActivityContent(state: updatedState, staleDate: staleDate)
            await activity.update(content)
        }
    }

    public func activeWatchKeys() -> Set<String> {
        Set(Activity<CodingSessionAttributes>.activities.map { Self.watchKey($0.attributes) })
    }

    private static func watchKey(_ attributes: CodingSessionAttributes) -> String {
        "\(attributes.deviceId)::\(attributes.planId)::\(attributes.windowId)"
    }
}
