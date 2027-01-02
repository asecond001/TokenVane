import Foundation
@preconcurrency import UserNotifications

/// What is remembered about a quota row between syncs, to find its account again after devices joined or
/// left it. Row ids alone do not do: a row goes by one of its devices, and that device can sign out.
public struct QuotaLineage: Codable, Equatable, Sendable {
    public let rowId: String
    public let memberIds: [String]
    public let accountKey: String?
    public let resetsAtMs: Int64?

    public init(rowId: String, memberIds: [String] = [], accountKey: String? = nil, resetsAtMs: Int64? = nil) {
        self.rowId = rowId
        self.memberIds = memberIds
        self.accountKey = accountKey
        self.resetsAtMs = resetsAtMs
    }

    public init(_ row: RemoteSubscriptionSnapshotDTO) {
        self.init(rowId: row.id, memberIds: row.memberIds, accountKey: row.accountKey, resetsAtMs: row.resetsAtMs)
    }

    /// The row that carries on this account. When its devices went separate ways, only one row does.
    public func successor(in rows: [RemoteSubscriptionSnapshotDTO]) -> RemoteSubscriptionSnapshotDTO? {
        let ids = Set(memberIds + [rowId])
        var best: (row: RemoteSubscriptionSnapshotDTO, score: [Int])?
        for row in rows {
            let shared = ids.intersection(row.memberIds + [row.id]).count
            guard shared > 0 else { continue }
            if let accountKey, let other = row.accountKey, accountKey != other { continue }
            let isSameCycle = resetsAtMs.flatMap { end in row.resetsAtMs.map { abs($0 - end) } }
                .map { $0 <= QuotaResetDetector.coveredResetToleranceMs } ?? false
            let score = [
                accountKey != nil && accountKey == row.accountKey ? 1 : 0,
                isSameCycle ? 1 : 0,
                shared,
                row.covers(rowId) ? 1 : 0
            ]
            if let current = best, !current.score.lexicographicallyPrecedes(score) { continue }
            best = (row, score)
        }
        return best?.row
    }
}

public struct QuotaBaseline: Codable, Equatable, Sendable {
    public let usedPercent: Double
    public let resetsAtMs: Int64?
    public let updatedAtMs: Int64
    public let lastNotifiedResetToken: String?
    /// Fire time of the alert armed for the current cycle; once in the past, that alert has been shown.
    public internal(set) var scheduledResetAtMs: Int64?
    /// End of a cycle whose reset was announced the moment it was observed.
    public let announcedResetAtMs: Int64?
    /// Row the pending alert was armed under, if that is not this one (see `mergedBaseline`).
    public internal(set) var pendingAlertSubscriptionId: String?
    /// Rows merged into this one, and its account, when it was last seen.
    public let memberIds: [String]?
    public let accountKey: String?

    public init(
        usedPercent: Double,
        resetsAtMs: Int64?,
        updatedAtMs: Int64,
        lastNotifiedResetToken: String? = nil,
        scheduledResetAtMs: Int64? = nil,
        announcedResetAtMs: Int64? = nil,
        pendingAlertSubscriptionId: String? = nil,
        memberIds: [String]? = nil,
        accountKey: String? = nil
    ) {
        self.usedPercent = usedPercent
        self.resetsAtMs = resetsAtMs
        self.updatedAtMs = updatedAtMs
        self.lastNotifiedResetToken = lastNotifiedResetToken
        self.scheduledResetAtMs = scheduledResetAtMs
        self.announcedResetAtMs = announcedResetAtMs
        self.pendingAlertSubscriptionId = pendingAlertSubscriptionId
        self.memberIds = memberIds
        self.accountKey = accountKey
    }

    func lineage(rowId: String) -> QuotaLineage {
        QuotaLineage(rowId: rowId, memberIds: memberIds ?? [], accountKey: accountKey, resetsAtMs: resetsAtMs)
    }

    /// End of the cycle whose reset the user already knows about, until the next cycle is observed.
    func coveredCycleEnd(nowMs: Int64) -> Int64? {
        guard let scheduledResetAtMs, scheduledResetAtMs <= nowMs else { return announcedResetAtMs }
        return max(scheduledResetAtMs, announcedResetAtMs ?? scheduledResetAtMs)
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

public enum QuotaResetKind: String, Codable, Equatable, Sendable {
    /// Reset observed at/near the expected cycle end, or on a window with no reset timestamp.
    case scheduled
    /// Quota dropped or restored well ahead of the known scheduled reset time (e.g. provider manual reset or bonus).
    case early
}

public struct QuotaResetNotificationContent: Equatable, Sendable {
    public let title: String
    public let subtitle: String
    public let body: String
    public let categoryIdentifier: String
    public let threadIdentifier: String
    public let relevanceScore: Double
    public let kind: QuotaResetKind

    public init(
        title: String,
        subtitle: String,
        body: String,
        categoryIdentifier: String,
        threadIdentifier: String,
        relevanceScore: Double,
        kind: QuotaResetKind
    ) {
        self.title = title
        self.subtitle = subtitle
        self.body = body
        self.categoryIdentifier = categoryIdentifier
        self.threadIdentifier = threadIdentifier
        self.relevanceScore = relevanceScore
        self.kind = kind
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
    public let kind: QuotaResetKind
    public let expectedResetsAtMs: Int64?

    public init(
        id: String,
        deviceDisplayName: String,
        providerId: String,
        planName: String,
        windowLabel: String,
        previousPercent: Double,
        currentPercent: Double,
        kind: QuotaResetKind = .scheduled,
        expectedResetsAtMs: Int64? = nil
    ) {
        self.id = id
        self.deviceDisplayName = deviceDisplayName
        self.providerId = providerId
        self.planName = planName
        self.windowLabel = windowLabel
        self.previousPercent = previousPercent
        self.currentPercent = currentPercent
        self.kind = kind
        self.expectedResetsAtMs = expectedResetsAtMs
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
    public static let scheduledCategoryIdentifier = "quota-reset-scheduled"
    public static let earlyCategoryIdentifier = "quota-reset-early"
    public static let testNotificationIdentifier = "tokenvane-quota-reset-test"
    public static let scheduleRescheduleToleranceMs: Int64 = 60_000
    public static let coveredResetToleranceMs: Int64 = 120_000
    public static let minimumScheduleLeadMs: Int64 = 5_000

    private enum ParsedWindowKind {
        case fiveHour
        case weekly
        case daily
        case monthly
        case hours(String)
        case empty
        case suffixLimit(String)
        case generic(String)
    }

    /// A reset time that moves by less than this is still the same cycle: either jitter or a rolling window whose
    /// end slides along with the clock. Windows are usually hours long; the few named in minutes ("15m") use half
    /// their length.
    static func minimumCycleAdvanceMs(windowId: String) -> Int64 {
        let id = windowId.lowercased()
        guard id.hasSuffix("m"), let minutes = Int64(id.dropLast()), minutes > 0, minutes < 60 else {
            return 30 * 60_000
        }
        return max(coveredResetToleranceMs, minutes * 30_000)
    }

    public static func formatNotificationTitle(planName: String, providerId: String) -> String {
        let trimmed = planName.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty {
            return trimmed
        }
        return TokenVaneFormatters.providerDisplayName(providerId)
    }

    private static func parseWindowLabel(_ windowLabel: String) -> (poolPrefix: String?, kind: ParsedWindowKind) {
        let normalized = TokenVaneFormatters.formatWindowLabel(windowLabel)
        let poolPrefix: String?
        let windowPart: String
        if let separatorRange = normalized.range(of: " · ", options: .backwards) {
            let prefix = String(normalized[..<separatorRange.lowerBound]).trimmingCharacters(in: .whitespacesAndNewlines)
            let suffix = String(normalized[separatorRange.upperBound...]).trimmingCharacters(in: .whitespacesAndNewlines)
            poolPrefix = prefix.isEmpty ? nil : prefix
            windowPart = suffix
        } else {
            poolPrefix = nil
            windowPart = normalized.trimmingCharacters(in: .whitespacesAndNewlines)
        }

        let compactLower = windowPart
            .replacingOccurrences(of: " ", with: "")
            .lowercased()

        let kind: ParsedWindowKind
        switch compactLower {
        case "5h", "5h限额", "5h滚动窗口", "5h窗口":
            kind = .fiveHour
        case "7d", "周限额", "周额度", "7d周限额", "7d周额度", "weekly", "weeklylimit":
            kind = .weekly
        case "24h", "1d", "日限额", "24h日限额", "daily", "dailylimit":
            kind = .daily
        case "30d", "月限额", "30d月限额", "monthly", "monthlylimit":
            kind = .monthly
        default:
            if let hourCount = extractHourWindowCount(from: windowPart) {
                kind = .hours(hourCount)
            } else {
                var cleaned = windowPart
                    .replacingOccurrences(of: "滚动窗口", with: "")
                    .replacingOccurrences(of: "窗口", with: "")
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                while cleaned.contains(" 限额") {
                    cleaned = cleaned.replacingOccurrences(of: " 限额", with: "限额")
                }
                if cleaned.isEmpty {
                    kind = .empty
                } else if cleaned.hasSuffix("限额") {
                    kind = .suffixLimit(cleaned)
                } else {
                    kind = .generic(cleaned)
                }
            }
        }
        return (poolPrefix, kind)
    }

    private static func formatWindowNamePart(_ kind: ParsedWindowKind) -> String {
        switch kind {
        case .fiveHour:
            return L10n.tr("notification.quota_reset.window_name.5h", default: "5h限额")
        case .weekly:
            return L10n.tr("notification.quota_reset.window_name.weekly", default: "周限额")
        case .daily:
            return L10n.tr("notification.quota_reset.window_name.daily", default: "日限额")
        case .monthly:
            return L10n.tr("notification.quota_reset.window_name.monthly", default: "月限额")
        case .hours(let hourCount):
            return L10n.trFormat("notification.quota_reset.window_name.hours", default: "%@h限额", hourCount)
        case .empty:
            return L10n.tr("notification.quota_reset.window_name.default", default: "限额")
        case .suffixLimit(let cleaned):
            return cleaned
        case .generic(let cleaned):
            return L10n.trFormat("notification.quota_reset.window_name.generic_limit", default: "%@限额", cleaned)
        }
    }

    private static func formatScheduledResetPart(_ kind: ParsedWindowKind) -> String {
        switch kind {
        case .fiveHour:
            return L10n.tr("notification.quota_reset.window.5h", default: "5h限额重置")
        case .weekly:
            return L10n.tr("notification.quota_reset.window.weekly", default: "周限额重置")
        case .daily:
            return L10n.tr("notification.quota_reset.window.daily", default: "日限额重置")
        case .monthly:
            return L10n.tr("notification.quota_reset.window.monthly", default: "月限额重置")
        case .hours(let hourCount):
            return L10n.trFormat("notification.quota_reset.window.hours", default: "%@h限额重置", hourCount)
        case .empty:
            return L10n.tr("notification.quota_reset.window.default", default: "限额重置")
        case .suffixLimit(let cleaned):
            return L10n.trFormat("notification.quota_reset.window.generic", default: "%@重置", cleaned)
        case .generic(let cleaned):
            return L10n.trFormat("notification.quota_reset.window.generic_limit", default: "%@限额重置", cleaned)
        }
    }

    private static func formatEarlyRemainingDelta(previousUsedPercent: Double, currentUsedPercent: Double) -> String {
        let previousRemaining = Int64(TokenVaneFormatters.remainingPercent(fromUsed: previousUsedPercent).rounded())
        let currentRemaining = Int64(TokenVaneFormatters.remainingPercent(fromUsed: currentUsedPercent).rounded())
        if currentRemaining > previousRemaining {
            return L10n.trFormat(
                "notification.quota_reset.early.remaining_delta",
                default: "剩余 %lld%% → %lld%%",
                previousRemaining,
                currentRemaining
            )
        }
        return L10n.trFormat(
            "notification.quota_reset.early.remaining_now",
            default: "剩余 %lld%%",
            currentRemaining
        )
    }

    public static func formatResetBody(windowLabel: String) -> String {
        let parsed = parseWindowLabel(windowLabel)
        let resetPhrase = formatScheduledResetPart(parsed.kind)
        if let poolPrefix = parsed.poolPrefix {
            return "\(poolPrefix) · \(resetPhrase)"
        }
        return resetPhrase
    }

    public static func formatNotificationContent(for item: PlannedResetNotification) -> QuotaResetNotificationContent {
        QuotaResetNotificationContent(
            title: formatNotificationTitle(planName: item.planName, providerId: item.providerId),
            subtitle: "",
            body: formatResetBody(windowLabel: item.windowLabel),
            categoryIdentifier: scheduledCategoryIdentifier,
            threadIdentifier: scheduledCategoryIdentifier,
            relevanceScore: 0.9,
            kind: .scheduled
        )
    }

    public static func formatNotificationContent(for event: QuotaResetEvent) -> QuotaResetNotificationContent {
        let title = formatNotificationTitle(planName: event.planName, providerId: event.providerId)
        switch event.kind {
        case .scheduled:
            return QuotaResetNotificationContent(
                title: title,
                subtitle: "",
                body: formatResetBody(windowLabel: event.windowLabel),
                categoryIdentifier: scheduledCategoryIdentifier,
                threadIdentifier: scheduledCategoryIdentifier,
                relevanceScore: 0.9,
                kind: .scheduled
            )
        case .early:
            let parsed = parseWindowLabel(event.windowLabel)
            let windowName = formatWindowNamePart(parsed.kind)
            let windowSegment = parsed.poolPrefix.map { "\($0) · \(windowName)" } ?? windowName
            let deltaSegment = formatEarlyRemainingDelta(
                previousUsedPercent: event.previousPercent,
                currentUsedPercent: event.currentPercent
            )
            return QuotaResetNotificationContent(
                title: title,
                subtitle: L10n.tr("notification.quota_reset.early.subtitle", default: "提前重置"),
                body: "\(windowSegment) · \(deltaSegment)",
                categoryIdentifier: earlyCategoryIdentifier,
                threadIdentifier: earlyCategoryIdentifier,
                relevanceScore: 1.0,
                kind: .early
            )
        }
    }

    public static func formatBannerText(for event: QuotaResetEvent) -> String {
        let title = formatNotificationTitle(planName: event.planName, providerId: event.providerId)
        switch event.kind {
        case .scheduled:
            return "\(title) · \(formatResetBody(windowLabel: event.windowLabel))"
        case .early:
            let parsed = parseWindowLabel(event.windowLabel)
            let windowName = formatWindowNamePart(parsed.kind)
            let earlyPhrase = L10n.trFormat("notification.quota_reset.early.window", default: "%@提前重置", windowName)
            let windowSegment = parsed.poolPrefix.map { "\($0) · \(earlyPhrase)" } ?? earlyPhrase
            let deltaSegment = formatEarlyRemainingDelta(
                previousUsedPercent: event.previousPercent,
                currentUsedPercent: event.currentPercent
            )
            return "\(title) · \(windowSegment) · \(deltaSegment)"
        }
    }

    private static func extractHourWindowCount(from text: String) -> String? {
        var cleaned = text.trimmingCharacters(in: .whitespacesAndNewlines)
        for suffix in ["滚动窗口", "窗口", "限额"] {
            if cleaned.hasSuffix(suffix) {
                cleaned = String(cleaned.dropLast(suffix.count)).trimmingCharacters(in: .whitespacesAndNewlines)
            }
        }
        guard cleaned.lowercased().hasSuffix("h") else { return nil }
        let digits = cleaned.dropLast().trimmingCharacters(in: .whitespacesAndNewlines)
        guard !digits.isEmpty, digits.allSatisfy(\.isASCII), digits.allSatisfy(\.isNumber) else {
            return nil
        }
        return digits
    }

    public static func scheduledNotificationIdentifier(subscriptionId: String) -> String {
        "\(scheduledIdentifierPrefix)\(subscriptionId)"
    }

    public static func planScheduledNotifications(
        for subscriptions: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64,
        maxCount: Int = 48
    ) -> [PlannedResetNotification] {
        guard maxCount > 0 else { return [] }
        let minFireMs = nowMs + minimumScheduleLeadMs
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

    /// Decides which alerts to arm and which pending ones must be left alone, so a sync that lands right
    /// around the reset neither drops nor repeats the alert. `baselines` must already reflect `subscriptions`.
    public static func reconcilePlan(
        for subscriptions: [RemoteSubscriptionSnapshotDTO],
        baselines: [String: QuotaBaseline],
        nowMs: Int64,
        maxCount: Int = 48
    ) -> (toArm: [PlannedResetNotification], keepPending: Set<String>) {
        // A snapshot older than what was already processed must not move or cancel anything.
        let current = subscriptions.filter { $0.updatedAtMs >= (baselines[$0.id]?.updatedAtMs ?? Int64.min) }
        let candidates = planScheduledNotifications(for: current, nowMs: nowMs, maxCount: Int.max).filter { item in
            // This cycle's reset was already announced, but the source still reports (roughly) the old time.
            baselines[item.subscriptionId]?.coveredCycleEnd(nowMs: nowMs) == nil
        }
        let candidateIds = Set(candidates.map(\.subscriptionId))

        // `detectResets` drops the marker once the armed alert no longer applies. If it is still there without a
        // replacement to arm, the alert is due within seconds, the source stopped reporting the reset time for a
        // moment, or the snapshot is out of date.
        let keepPending = Set(subscriptions.map(\.id).filter { id in
            !candidateIds.contains(id) && (baselines[id]?.scheduledResetAtMs ?? 0) > nowMs
        })
        // A pending alert may still go by the id of a row that now stands for another account.
        let reserved = Set(keepPending.compactMap { baselines[$0]?.pendingAlertSubscriptionId })
        let toArm = candidates.prefix(max(0, maxCount - keepPending.count)).map { item in
            guard reserved.contains(item.subscriptionId) else { return item }
            return PlannedResetNotification(
                id: scheduledNotificationIdentifier(subscriptionId: item.subscriptionId + "#next"),
                subscriptionId: item.subscriptionId,
                deviceDisplayName: item.deviceDisplayName,
                providerId: item.providerId,
                planName: item.planName,
                windowLabel: item.windowLabel,
                usedPercent: item.usedPercent,
                resetsAtMs: item.resetsAtMs
            )
        }
        return (toArm, keepPending)
    }

    /// What is known about a row whose account was tracked under other rows until now, because a device joined
    /// or left it. Starting over would lose the reset in between.
    static func mergedBaseline(
        for sub: RemoteSubscriptionSnapshotDTO,
        from known: [(id: String, baseline: QuotaBaseline)]
    ) -> QuotaBaseline? {
        let own = known.first { $0.id == sub.id }?.baseline
        guard known.contains(where: { $0.id != sub.id }) else { return own }

        // The device furthest along: in the latest cycle, and there the one that has seen the most usage.
        let lastEnd = known.compactMap(\.baseline.resetsAtMs).max()
        let latest = known.filter { item in
            guard let lastEnd else { return true }
            return (item.baseline.resetsAtMs ?? Int64.min) >= lastEnd - coveredResetToleranceMs
        }
        guard let lead = latest.max(by: { $0.baseline.usedPercent < $1.baseline.usedPercent })?.baseline else {
            return nil
        }
        // An alert that fired or is about to fire for any of the rows speaks for the account.
        let scheduled = known
            .compactMap { item in item.baseline.scheduledResetAtMs.map { (id: item.baseline.pendingAlertSubscriptionId ?? item.id, at: $0) } }
            .min { lhs, rhs in
                guard let end = lead.resetsAtMs else { return lhs.at > rhs.at }
                return (abs(lhs.at - end), lhs.at) < (abs(rhs.at - end), rhs.at)
            }
        return QuotaBaseline(
            usedPercent: lead.usedPercent,
            resetsAtMs: lead.resetsAtMs,
            updatedAtMs: own?.updatedAtMs ?? min(lead.updatedAtMs, sub.updatedAtMs),
            lastNotifiedResetToken: lead.lastNotifiedResetToken,
            scheduledResetAtMs: scheduled?.at,
            announcedResetAtMs: known.compactMap(\.baseline.announcedResetAtMs).max(),
            pendingAlertSubscriptionId: scheduled.flatMap { $0.id == sub.id ? nil : $0.id },
            memberIds: Array(Set(known.flatMap { $0.baseline.memberIds ?? [$0.id] })).sorted(),
            accountKey: lead.accountKey
        )
    }

    public static func detectResets(
        previous: [String: QuotaBaseline],
        current: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64
    ) -> (events: [QuotaResetEvent], baselines: [String: QuotaBaseline]) {
        var nextBaselines = previous
        var events: [QuotaResetEvent] = []
        // A row that does not carry on its old account starts afresh: its lower usage is not a reset.
        var inherited: [String: [(id: String, baseline: QuotaBaseline)]] = [:]
        for (id, baseline) in previous.sorted(by: { $0.key < $1.key }) {
            guard let successor = baseline.lineage(rowId: id).successor(in: current) else { continue }
            inherited[successor.id, default: []].append((id, baseline))
            nextBaselines[id] = nil
        }

        for sub in current {
            let currentPct = sub.usedPercent.isFinite ? max(0.0, sub.usedPercent) : 0.0
            let known = mergedBaseline(for: sub, from: inherited[sub.id] ?? [])
            nextBaselines[sub.id] = known
            guard let prev = known else {
                nextBaselines[sub.id] = QuotaBaseline(
                    usedPercent: currentPct,
                    resetsAtMs: sub.resetsAtMs,
                    updatedAtMs: sub.updatedAtMs,
                    lastNotifiedResetToken: nil,
                    scheduledResetAtMs: nil,
                    memberIds: sub.memberIds,
                    accountKey: sub.accountKey
                )
                continue
            }

            let drop = prev.usedPercent - currentPct
            let significantDrop = (prev.usedPercent >= 10.0 && drop >= 10.0)
            let zeroedAfterUse = (prev.usedPercent >= 1.0 && currentPct < 0.5)
            // The reported reset time jitters by a few seconds. Within that jitter the armed alert and the last
            // reported time describe the same cycle, and whichever is earlier is when it may end.
            let cycleEnd: Int64? = {
                guard let prevReset = prev.resetsAtMs, prevReset > 0 else { return nil }
                guard let scheduled = prev.scheduledResetAtMs,
                      abs(prevReset - scheduled) <= coveredResetToleranceMs else {
                    return prevReset
                }
                return min(prevReset, scheduled)
            }()
            let cycleAdvanceMs = minimumCycleAdvanceMs(windowId: sub.windowId)
            // The next cycle can show up slightly before the predicted end.
            let nearCycleEnd = cycleEnd.map { nowMs >= $0 - coveredResetToleranceMs } ?? false
            let cycleRolledOver: Bool = {
                guard nearCycleEnd, prev.usedPercent > 0.0,
                      let prevReset = prev.resetsAtMs, let currReset = sub.resetsAtMs else {
                    return false
                }
                return currReset >= prevReset + cycleAdvanceMs
            }()
            let isChronological = sub.updatedAtMs >= prev.updatedAtMs
            guard isChronological else { continue }

            let resetToken = "\(sub.resetsAtMs ?? 0):\(Int(currentPct.rounded()))"
            // The device with the latest reading left the account. What remains may be an older reading, so only a
            // later cycle proves a reset.
            let hasLostDevice = !Set(prev.memberIds ?? []).isSubset(of: sub.memberIds + [sub.id])
            let isLaterCycle = prev.resetsAtMs.map { end in
                sub.resetsAtMs.map { $0 > end + coveredResetToleranceMs } ?? (end <= nowMs)
            } ?? false
            let isReset = (!hasLostDevice || isLaterCycle) && (significantDrop || zeroedAfterUse || cycleRolledOver)
                && prev.lastNotifiedResetToken != resetToken
            // Once the armed alert's fire time has passed, the system has already told the user about this
            // reset, no matter how much later the phone syncs it. Before that moment the alert has not been
            // shown, so an observed reset must be announced now.
            let covered: Int64? = {
                guard let end = prev.coveredCycleEnd(nowMs: nowMs) else { return nil }
                // Without a reset time nothing marks the start of the next cycle, so what was announced on
                // sight only speaks for the minutes around it.
                let isOutdated = sub.resetsAtMs == nil && prev.announcedResetAtMs != nil && nowMs >= end + cycleAdvanceMs
                return isOutdated ? nil : end
            }()
            if isReset && covered == nil {
                let resetKind: QuotaResetKind = (cycleEnd != nil && !nearCycleEnd) ? .early : .scheduled
                events.append(QuotaResetEvent(
                    id: sub.id,
                    deviceDisplayName: sub.deviceDisplayName,
                    providerId: sub.providerId,
                    planName: sub.planName,
                    windowLabel: sub.windowLabel,
                    previousPercent: prev.usedPercent,
                    currentPercent: currentPct,
                    kind: resetKind,
                    expectedResetsAtMs: cycleEnd
                ))
            }

            // One reset can surface in several steps (usage drops first, the new reset time follows). Remember
            // the announced cycle until the next one shows up. A drop well before the end is extra quota, and
            // the real reset still deserves its own alert.
            // Usage that dropped together with a moved reset time is a new cycle, however short the window is.
            let sameCycleMs = isReset ? coveredResetToleranceMs : cycleAdvanceMs
            let announced: Int64? = {
                guard let end = isReset ? (covered ?? (nearCycleEnd ? cycleEnd : nil)) : prev.announcedResetAtMs else {
                    return nil
                }
                guard let currReset = sub.resetsAtMs else { return nowMs < end + cycleAdvanceMs ? end : nil }
                return currReset < end + sameCycleMs ? end : nil
            }()
            let scheduled: Int64? = {
                guard let scheduled = prev.scheduledResetAtMs, announced == nil else { return nil }
                if scheduled <= nowMs {
                    guard let currReset = sub.resetsAtMs else { return isReset ? nil : scheduled }
                    return currReset < scheduled + sameCycleMs ? scheduled : nil
                }
                // Fully restored quota has nothing left to reset.
                if isReset && currentPct < 0.5 { return nil }
                guard let currReset = sub.resetsAtMs else { return scheduled }
                return abs(currReset - scheduled) <= coveredResetToleranceMs ? scheduled : nil
            }()
            // A missing reset time is "unknown", not a new cycle. The old one goes once its reset is dealt with,
            // including when an early reset fully restores quota back to idle (0% used).
            let announcementExpired = prev.announcedResetAtMs != nil && announced == nil
            let isClearedReset = isReset && ((prev.resetsAtMs ?? 0) <= nowMs || currentPct < 0.5)
            let lastKnownReset = isClearedReset || announcementExpired ? nil : prev.resetsAtMs
            // The token names the cycle by its reset time. Without one, any real use starts afresh.
            let isUntimedToken = prev.lastNotifiedResetToken?.hasPrefix("0:") ?? false
            let reusedFromPct = sub.resetsAtMs == nil || isUntimedToken ? 1.0 : 5.0
            let retainedToken = currentPct >= reusedFromPct ? nil : prev.lastNotifiedResetToken
            nextBaselines[sub.id] = QuotaBaseline(
                usedPercent: currentPct,
                resetsAtMs: sub.resetsAtMs ?? lastKnownReset,
                updatedAtMs: sub.updatedAtMs,
                lastNotifiedResetToken: isReset ? resetToken : retainedToken,
                scheduledResetAtMs: scheduled,
                announcedResetAtMs: announced,
                pendingAlertSubscriptionId: scheduled == nil ? nil : prev.pendingAlertSubscriptionId,
                memberIds: sub.memberIds,
                accountKey: sub.accountKey ?? prev.accountKey
            )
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
    /// Foreground reloads, background refreshes and pulls can overlap; runs are chained one after another.
    private var processingTail: Task<Void, Never>?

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

    /// - Parameter deliverSystemAlerts: pass `false` while the app is on screen. A reset discovered there is
    ///   shown by the in-app banner only; posting a system alert at that point just looks like a late push.
    @discardableResult
    public func processSubscriptions(
        _ subscriptions: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000),
        deliverSystemAlerts: Bool = true
    ) async -> [QuotaResetEvent] {
        await runExclusively { notifier in
            await notifier.processSubscriptionsNow(
                subscriptions,
                nowMs: nowMs,
                deliverSystemAlerts: deliverSystemAlerts
            )
        }
    }

    /// Reads the snapshot inside the exclusive section. Overlapping reloads would otherwise queue up batches
    /// that are already outdated when their turn comes. `isOnScreen` is likewise evaluated at that moment.
    @discardableResult
    public func processLatestSubscriptions(
        isOnScreen: @escaping @MainActor () -> Bool,
        fetch: @escaping @MainActor () async -> [RemoteSubscriptionSnapshotDTO]?
    ) async -> [QuotaResetEvent] {
        await runExclusively { notifier in
            guard let subscriptions = await fetch() else { return [] }
            return await notifier.processSubscriptionsNow(
                subscriptions,
                nowMs: Int64(Date().timeIntervalSince1970 * 1000),
                deliverSystemAlerts: !isOnScreen()
            )
        }
    }

    private func processSubscriptionsNow(
        _ subscriptions: [RemoteSubscriptionSnapshotDTO],
        nowMs: Int64,
        deliverSystemAlerts: Bool
    ) async -> [QuotaResetEvent] {
        let outcome = QuotaResetDetector.detectResets(
            previous: baselines,
            current: subscriptions,
            nowMs: nowMs
        )
        if outcome.baselines != baselines {
            baselines = outcome.baselines
            persistBaselines()
        }

        guard notificationsEnabled else {
            await cancelAllScheduledNotificationsNow(nowMs: nowMs)
            return []
        }

        if deliverSystemAlerts && !outcome.events.isEmpty {
            if let customDeliver {
                await customDeliver(outcome.events)
            } else if !Self.isRunningUnderTests {
                await deliverLocalNotifications(outcome.events)
            }
        }

        await reconcileSchedule(for: subscriptions, nowMs: nowMs)
        return outcome.events
    }

    private func runExclusively<T: Sendable>(
        _ operation: @escaping @MainActor (QuotaResetNotifier) async -> T
    ) async -> T {
        let previous = processingTail
        let task = Task { @MainActor in
            await previous?.value
            return await operation(self)
        }
        processingTail = Task { _ = await task.value }
        return await task.value
    }

    public func cancelAllScheduledNotifications(
        nowMs: Int64 = Int64(Date().timeIntervalSince1970 * 1000)
    ) async {
        await runExclusively { notifier in
            await notifier.cancelAllScheduledNotificationsNow(nowMs: nowMs)
        }
    }

    private func cancelAllScheduledNotificationsNow(nowMs: Int64) async {
        var changed = false
        // Alerts that already fired stay on record, so switching alerts off and on does not repeat them.
        for (key, baseline) in baselines where (baseline.scheduledResetAtMs ?? 0) > nowMs {
            baselines[key]?.scheduledResetAtMs = nil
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

    public func sendTestNotification(delaySeconds: TimeInterval = 0) async -> Bool {
        guard !Self.isRunningUnderTests else { return false }
        guard await requestAuthorizationExplicitly() else { return false }

        let center = UNUserNotificationCenter.current()
        let pending = await center.pendingNotificationRequests()
        let oldPending = pending.map(\.identifier).filter { $0.hasPrefix(QuotaResetDetector.testNotificationIdentifier) }
        if !oldPending.isEmpty {
            center.removePendingNotificationRequests(withIdentifiers: oldPending)
        }
        let delivered = await center.deliveredNotifications()
        let oldDelivered = delivered.map(\.request.identifier).filter { $0.hasPrefix(QuotaResetDetector.testNotificationIdentifier) }
        if !oldDelivered.isEmpty {
            center.removeDeliveredNotifications(withIdentifiers: oldDelivered)
        }

        let content = UNMutableNotificationContent()
        content.title = L10n.tr("notification.test.title", default: "TokenVane 通知已就绪")
        content.body = L10n.tr("notification.test.body", default: "配额重置时将在此收到提醒。")
        content.sound = .default
        content.interruptionLevel = .active
        content.relevanceScore = 0.9

        let trigger: UNNotificationTrigger? = delaySeconds > 0
            ? UNTimeIntervalNotificationTrigger(timeInterval: max(1.0, delaySeconds), repeats: false)
            : nil
        let identifier = "\(QuotaResetDetector.testNotificationIdentifier)-\(Int64(Date().timeIntervalSince1970 * 1000))"
        let request = UNNotificationRequest(
            identifier: identifier,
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
        let plan = QuotaResetDetector.reconcilePlan(for: subscriptions, baselines: baselines, nowMs: nowMs)
        /// Subscription id -> the moment its pending alert will really fire.
        var armed: [String: Int64] = [:]
        /// Alerts left alone that the system really still holds. Anything else must not count as announced later.
        var kept = Set<String>()
        if let customSchedule {
            if await customSchedule(plan.toArm) {
                armed = armedTimesKeepingExisting(plan.toArm, nowMs: nowMs)
                kept = plan.keepPending
            }
        } else if !Self.isRunningUnderTests {
            (armed, kept) = await reconcileScheduledNotifications(plan.toArm, keepPending: plan.keepPending, nowMs: nowMs)
        }

        let armedIdentifiers = Dictionary(plan.toArm.map { ($0.subscriptionId, $0.id) }, uniquingKeysWith: { first, _ in first })
        var changed = false
        for (subId, baseline) in baselines {
            let nextScheduled: Int64?
            if let armedAtMs = armed[subId] {
                nextScheduled = armedAtMs
            } else if let scheduled = baseline.scheduledResetAtMs,
                      scheduled <= nowMs || kept.contains(subId) {
                // Fired (kept until the new cycle is observed) or about to fire.
                nextScheduled = scheduled
            } else {
                nextScheduled = nil
            }
            let alertSubscriptionId: String? = {
                guard nextScheduled != nil else { return nil }
                guard armed[subId] != nil else { return baseline.pendingAlertSubscriptionId }
                let isOwn = armedIdentifiers[subId] == QuotaResetDetector.scheduledNotificationIdentifier(subscriptionId: subId)
                return isOwn ? nil : subId + "#next"
            }()
            guard baseline.scheduledResetAtMs != nextScheduled
                || baseline.pendingAlertSubscriptionId != alertSubscriptionId else { continue }
            baselines[subId]?.scheduledResetAtMs = nextScheduled
            baselines[subId]?.pendingAlertSubscriptionId = alertSubscriptionId
            changed = true
        }
        if changed {
            persistBaselines()
        }
    }

    /// Small reset-time jitter leaves the pending alert untouched, so it still fires at its original time.
    private func armedTimesKeepingExisting(
        _ planned: [PlannedResetNotification],
        nowMs: Int64
    ) -> [String: Int64] {
        var armed: [String: Int64] = [:]
        for item in planned {
            if let existing = baselines[item.subscriptionId]?.scheduledResetAtMs,
               existing > nowMs,
               abs(existing - item.resetsAtMs) <= QuotaResetDetector.scheduleRescheduleToleranceMs {
                armed[item.subscriptionId] = existing
            } else {
                armed[item.subscriptionId] = item.resetsAtMs
            }
        }
        return armed
    }

    /// Identifier of the system request that holds the pending alert of a row.
    private func pendingAlertIdentifier(for subId: String) -> String {
        QuotaResetDetector.scheduledNotificationIdentifier(
            subscriptionId: baselines[subId]?.pendingAlertSubscriptionId ?? subId
        )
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
            let formatted = QuotaResetDetector.formatNotificationContent(for: event)
            let content = UNMutableNotificationContent()
            content.title = formatted.title
            content.subtitle = formatted.subtitle
            content.body = formatted.body
            content.categoryIdentifier = formatted.categoryIdentifier
            content.threadIdentifier = formatted.threadIdentifier
            content.sound = .default
            content.interruptionLevel = .active
            content.relevanceScore = formatted.relevanceScore
            var info: [String: Any] = ["resetKind": event.kind.rawValue]
            if let expectedResetsAtMs = event.expectedResetsAtMs {
                info["expectedResetsAtMs"] = NSNumber(value: expectedResetsAtMs)
            }
            content.userInfo = info
            let idPrefix = event.kind == .early ? "quota-reset-early" : "quota-reset"
            let identifier = "\(idPrefix)-\(event.id)-\(Int(Date().timeIntervalSince1970))"
            let request = UNNotificationRequest(identifier: identifier, content: content, trigger: nil)
            try? await center.add(request)
        }
    }

    private func reconcileScheduledNotifications(
        _ planned: [PlannedResetNotification],
        keepPending: Set<String>,
        nowMs: Int64
    ) async -> (armed: [String: Int64], kept: Set<String>) {
        let center = UNUserNotificationCenter.current()
        let pending = await center.pendingNotificationRequests()
        let desiredIds = Set(planned.map(\.id))
            .union(keepPending.map { pendingAlertIdentifier(for: $0) })

        let obsoleteIds = pending
            .map(\.identifier)
            .filter { $0.hasPrefix(QuotaResetDetector.scheduledIdentifierPrefix) && !desiredIds.contains($0) }
        if !obsoleteIds.isEmpty {
            center.removePendingNotificationRequests(withIdentifiers: obsoleteIds)
        }

        // Only prompt for notification permission once there is at least one active window to arm.
        guard !desiredIds.isEmpty else { return ([:], []) }
        guard await requestAuthorizationIfNeeded() else {
            center.removePendingNotificationRequests(withIdentifiers: Array(desiredIds))
            return ([:], [])
        }

        let existingById = Dictionary(
            pending.map { ($0.identifier, $0) },
            uniquingKeysWith: { first, _ in first }
        )

        let clockMs = Int64(Date().timeIntervalSince1970 * 1000)
        let kept = keepPending.filter { subId in
            existingById[pendingAlertIdentifier(for: subId)] != nil
                // Fired while this run was waiting for its turn.
                || (baselines[subId]?.scheduledResetAtMs ?? Int64.max) <= clockMs
        }

        var armed: [String: Int64] = [:]
        for item in planned {
            if let existing = existingById[item.id],
               let existingTargetMs = Self.pendingFireTimestampMs(for: existing),
               existingTargetMs > nowMs,
               abs(existingTargetMs - item.resetsAtMs) <= QuotaResetDetector.scheduleRescheduleToleranceMs {
                armed[item.subscriptionId] = existingTargetMs
                continue
            }

            // Read the clock again: the permission prompt or a queued run may have taken a while.
            let delaySeconds = max(1.0, Double(item.resetsAtMs) / 1000.0 - Date().timeIntervalSince1970)
            let formatted = QuotaResetDetector.formatNotificationContent(for: item)
            let content = UNMutableNotificationContent()
            content.title = formatted.title
            content.subtitle = formatted.subtitle
            content.body = formatted.body
            content.categoryIdentifier = formatted.categoryIdentifier
            content.threadIdentifier = formatted.threadIdentifier
            content.sound = .default
            content.interruptionLevel = .active
            content.relevanceScore = formatted.relevanceScore
            content.userInfo = [
                "resetsAtMs": NSNumber(value: item.resetsAtMs),
                "resetKind": QuotaResetKind.scheduled.rawValue
            ]

            let trigger = UNTimeIntervalNotificationTrigger(timeInterval: delaySeconds, repeats: false)
            let request = UNNotificationRequest(identifier: item.id, content: content, trigger: trigger)
            do {
                try await center.add(request)
                armed[item.subscriptionId] = item.resetsAtMs
            } catch {
                // Leave unconfirmed so immediate reset detection remains armed as a fallback.
            }
        }
        return (armed, kept)
    }

    nonisolated public func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }
}
