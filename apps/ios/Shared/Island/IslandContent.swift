import Foundation

/// The providers with a Dynamic Island of their own. Everything else shares the generic one.
public enum IslandStyle: String, CaseIterable, Sendable {
    case claude, codex, antigravity, kimi, minimax, generic

    public init(providerId: String) {
        switch providerId {
        case "claude_code": self = .claude
        case "codex": self = .codex
        case "antigravity": self = .antigravity
        case "kimi_code": self = .kimi
        case "minimax_code": self = .minimax
        default: self = .generic
        }
    }
}

/// What a window id says: `5h`, `gemini-weekly`, `Opus · 7d 周限额`, `5h · MiniMax-M2`.
public struct IslandWindow: Equatable, Sendable {
    public enum Pool: Equatable, Sendable { case gemini, thirdParty }

    /// `5h`, `7d`, `30d`; nil if the id names no duration.
    public let duration: String?
    /// Antigravity meters its own models apart from Claude and GPT.
    public let pool: Pool?
    /// The one model the window is about.
    public let model: String?

    public init(windowId: String) {
        let lower = windowId.lowercased()
        pool = lower.hasPrefix("gemini") ? .gemini : lower.hasPrefix("3p") ? .thirdParty : nil

        let parts = windowId.components(separatedBy: " · ")
        let durations = parts.map(Self.duration(in:))
        duration = durations.compactMap { $0 }.first
        model = parts.count > 1 && pool == nil
            ? zip(parts, durations).first { $0.1 == nil }.map { Self.modelName($0.0) }
            : nil
    }

    public var hours: Double? {
        guard let duration, let unit = duration.last, let count = Double(duration.dropLast()) else { return nil }
        switch unit {
        case "m": return count / 60
        case "h": return count
        default: return count * 24
        }
    }

    private static func duration(in text: String) -> String? {
        let lower = text.lowercased()
        for token in lower.split(whereSeparator: { !$0.isASCII || !($0.isLetter || $0.isNumber) }) {
            if let unit = token.last, "mhd".contains(unit), let count = Int(token.dropLast()), count > 0 {
                return token == "1d" ? "24h" : String(token)
            }
        }
        if lower.contains("week") { return "7d" }
        if lower.contains("month") { return "30d" }
        if lower.contains("daily") { return "24h" }
        return nil
    }

    /// The island already names the brand.
    private static func modelName(_ raw: String) -> String {
        let name = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard name.lowercased().hasPrefix("minimax-"), name.count > 8 else { return name }
        return String(name.dropFirst(8))
    }

    /// "5 小时", "每周", "每月".
    public var durationName: String {
        switch duration {
        case "24h": return L10n.tr("live.window.daily", default: "每日")
        case "7d": return L10n.tr("live.window.weekly", default: "每周")
        case "30d": return L10n.tr("live.window.monthly", default: "每月")
        case let other?:
            guard let count = Int64(other.dropLast()) else { return other }
            switch other.last {
            case "h": return L10n.trFormat("quota.window.hours", default: "%lld 小时", count)
            case "d": return L10n.trFormat("quota.window.days", default: "%lld 天", count)
            default: return other
            }
        case nil: return L10n.tr("live.window.quota", default: "额度")
        }
    }

    public var poolName: String? {
        switch pool {
        case .gemini: "Gemini"
        case .thirdParty: "Claude / GPT"
        case nil: nil
        }
    }

    public var fullName: String {
        [poolName ?? model, durationName].compactMap { $0 }.joined(separator: " · ")
    }
}

/// One quota window as the island shows it.
public struct IslandReading: Equatable, Identifiable, Sendable {
    public let id: String
    public let window: IslandWindow
    public let usedPercent: Double
    public let resetsAt: Date?
    /// The figure belongs to a cycle that has ended, or was not refreshed for too long.
    public let isStale: Bool

    public init(windowId: String, usedPercent: Double, resetsAt: Date?, isStale: Bool) {
        id = windowId
        window = IslandWindow(windowId: windowId)
        self.usedPercent = usedPercent
        self.resetsAt = resetsAt
        self.isStale = isStale
    }

    public var remaining: Double { TokenVaneFormatters.remainingPercent(fromUsed: usedPercent) }
    /// 0...1 for gauges; nothing is drawn for a stale figure.
    public var fraction: Double { isStale ? 0 : remaining / 100 }

    /// Whole percent for the narrow regions. A last bit of quota does not round down to nothing.
    public var shortPercent: String {
        if isStale { return "—" }
        return remaining > 0 && remaining < 1 ? "<1%" : "\(Int(remaining.rounded()))%"
    }

    public var exactPercent: String {
        if isStale { return "—" }
        if remaining > 0 && remaining < 0.1 { return "<0.1%" }
        let text = TokenVaneFormatters.formatPercent(remaining, decimals: 1)
        return text.hasSuffix(".0%") ? "\(text.dropLast(3))%" : text
    }

    /// Start and end of the running cycle.
    public func cycle(now: Date) -> ClosedRange<Date>? {
        guard let resetsAt, resetsAt > now, let hours = window.hours else { return nil }
        let start = resetsAt.addingTimeInterval(-hours * 3600)
        return min(start, now)...resetsAt
    }
}

public struct IslandContent: Sendable {
    public let style: IslandStyle
    public let providerId: String
    public let providerName: String
    public let deviceName: String
    public let tracked: IslandReading
    /// The other windows of the same plan, shortest first.
    public let companions: [IslandReading]
    public let todayTokens: Int64?
    public let todayCost: String
    public let tps: Double?
    public let now: Date

    public init(
        attributes: CodingSessionAttributes,
        state: CodingSessionAttributes.ContentState,
        isStale: Bool,
        now: Date
    ) {
        style = IslandStyle(providerId: attributes.providerId)
        providerId = attributes.providerId
        providerName = attributes.providerName
        deviceName = attributes.deviceName.trimmingCharacters(in: .whitespacesAndNewlines)
        tracked = IslandReading(
            windowId: attributes.windowId,
            usedPercent: state.usedPercent,
            resetsAt: state.resetsAtDate.flatMap { $0.timeIntervalSince1970 > 0 ? $0 : nil },
            isStale: isStale
        )
        companions = (state.companions ?? []).map { other in
            let end = other.resetsAtEpochSeconds.map(Date.init(timeIntervalSince1970:))
            return IslandReading(
                windowId: other.windowId, usedPercent: other.usedPercent, resetsAt: end,
                isStale: end.map { $0 <= now } ?? false
            )
        }
        .sorted { ($0.window.hours ?? .infinity, $0.id) < ($1.window.hours ?? .infinity, $1.id) }
        todayTokens = state.todayTokens
        todayCost = state.todayCostFormatted
        tps = state.latestTps
        self.now = now
    }

    /// Every window of the plan, shortest first. If only some fit, the tracked one is always among them.
    public func readings(limit: Int) -> [IslandReading] {
        let kept = [tracked] + companions.prefix(max(0, limit - 1))
        return kept.sorted { ($0.window.hours ?? .infinity, $0.id) < ($1.window.hours ?? .infinity, $1.id) }
    }

    /// The bottom line, richest first; the first one that fits is shown whole.
    public var footers: [String] {
        let cost = todayCost == "—" ? nil : todayCost
        let tokens = todayTokens.map { "\(TokenVaneFormatters.formatCompactTokens($0)) tok" }
        guard let lead = tokens ?? cost else {
            // Neither figure is known.
            let none = Self.today("—")
            return deviceName.isEmpty ? [none] : ["\(deviceName) · \(none)", none]
        }
        let usage = Self.today([tokens, cost].compactMap { $0 }.joined(separator: " · "))
        let speed = tps.flatMap { $0 > 0 && $0.isFinite ? TokenVaneFormatters.formatTps($0) : nil }
        let device = deviceName.isEmpty ? nil : deviceName
        let candidates: [[String?]] = [
            [device, usage, speed], [device, usage], [device, Self.today(lead)], [usage], [Self.today(lead)]
        ]
        return candidates.map { $0.compactMap { $0 }.joined(separator: " · ") }
    }

    /// Today's figures cover every tool, not just the provider of this activity.
    private static func today(_ value: String) -> String {
        L10n.trFormat("live.today_all", default: "今日合计 %@", value)
    }

    public var accessibilityText: String {
        let quota = tracked.isStale
            ? L10n.tr("live.stale", default: "待刷新")
            : TokenVaneFormatters.formatRemainingPercent(fromUsed: tracked.usedPercent, decimals: 1)
        return "\(providerName), \(tracked.window.fullName), \(quota)"
    }
}

private final class IslandResetFormatterCache: @unchecked Sendable {
    static let shared = IslandResetFormatterCache()
    private let lock = NSLock()
    private var formatters: [String: DateFormatter] = [:]

    func format(_ date: Date, locale: Locale, timeZone: TimeZone, template: String) -> String {
        let key = "\(locale.identifier)|\(timeZone.identifier)|\(template)"
        lock.lock()
        defer { lock.unlock() }
        let formatter: DateFormatter
        if let existing = formatters[key] {
            formatter = existing
        } else {
            let created = DateFormatter()
            created.locale = locale
            created.timeZone = timeZone
            created.setLocalizedDateFormatFromTemplate(template)
            if formatters.count >= 16 {
                formatters.removeAll(keepingCapacity: true)
            }
            formatters[key] = created
            formatter = created
        }
        return formatter.string(from: date)
    }
}

public enum IslandReset: Equatable, Sendable {
    /// Under a day: the system keeps the clock running.
    case countdown(ClosedRange<Date>)
    /// Further off: the moment itself, which stays right between updates.
    case moment(String)
    case resetting
    case newCycle

    public init(resetsAt: Date?, now: Date, locale: Locale = .current, timeZone: TimeZone = .current) {
        guard let resetsAt else { self = .newCycle; return }
        let left = resetsAt.timeIntervalSince(now)
        if left <= 0 {
            self = .resetting
        } else if left < 86_400 {
            self = .countdown(now...resetsAt)
        } else {
            // A weekday is only unambiguous within the week. Beyond it the hour matters less than the room it takes.
            let template = left < 6 * 86_400 ? "EEEjmm" : "MMMd"
            self = .moment(IslandResetFormatterCache.shared.format(resetsAt, locale: locale, timeZone: timeZone, template: template))
        }
    }
}
