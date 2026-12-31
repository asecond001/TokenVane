import Foundation
import SwiftUI

private final class FormatterCache: @unchecked Sendable {
    private let lock = NSLock()
    private let posixLocale = Locale(identifier: "en_US_POSIX")

    private lazy var intFormatter: NumberFormatter = {
        let f = NumberFormatter()
        f.locale = posixLocale
        f.numberStyle = .decimal
        f.usesGroupingSeparator = true
        f.groupingSeparator = ","
        f.groupingSize = 3
        f.maximumFractionDigits = 0
        return f
    }()

    private lazy var currency1Formatter: NumberFormatter = makeCurrencyFormatter(decimals: 1)
    private lazy var currency2Formatter: NumberFormatter = makeCurrencyFormatter(decimals: 2)
    private lazy var currency3Formatter: NumberFormatter = makeCurrencyFormatter(decimals: 3)
    private lazy var currency4Formatter: NumberFormatter = makeCurrencyFormatter(decimals: 4)

    private lazy var bucketDateFormatter: DateFormatter = makeDateFormatter("MM-dd")
    private lazy var bucketDateTimeFormatter: DateFormatter = makeDateFormatter("MM-dd HH:mm")
    private lazy var bucketTimeOnlyFormatter: DateFormatter = makeDateFormatter("HH:mm")
    private lazy var watermarkFormatter: DateFormatter = makeDateFormatter("yyyy-MM-dd HH:mm:ss")
    private lazy var dayKeyFormatter: DateFormatter = makeDateFormatter("yyyy-MM-dd")

    private func makeCurrencyFormatter(decimals: Int) -> NumberFormatter {
        let f = NumberFormatter()
        f.locale = posixLocale
        f.numberStyle = .decimal
        f.usesGroupingSeparator = true
        f.groupingSeparator = ","
        f.groupingSize = 3
        f.minimumFractionDigits = decimals
        f.maximumFractionDigits = decimals
        f.roundingMode = .halfUp
        return f
    }

    private func makeDateFormatter(_ format: String) -> DateFormatter {
        let f = DateFormatter()
        f.locale = posixLocale
        f.dateFormat = format
        return f
    }

    func formatInt(_ value: Int64) -> String {
        lock.lock()
        defer { lock.unlock() }
        return intFormatter.string(from: NSNumber(value: value)) ?? "\(value)"
    }

    func formatDecimal(_ value: Double, decimals: Int) -> String {
        lock.lock()
        defer { lock.unlock() }
        let formatter: NumberFormatter
        switch decimals {
        case 1: formatter = currency1Formatter
        case 3: formatter = currency3Formatter
        case 4: formatter = currency4Formatter
        default: formatter = currency2Formatter
        }
        return formatter.string(from: NSNumber(value: value)) ?? String(format: "%.\(decimals)f", value)
    }

    func formatDate(_ date: Date, kind: DateKind, timeZone: TimeZone) -> String {
        lock.lock()
        defer { lock.unlock() }
        let formatter: DateFormatter
        switch kind {
        case .bucketDate: formatter = bucketDateFormatter
        case .bucketDateTime: formatter = bucketDateTimeFormatter
        case .bucketTimeOnly: formatter = bucketTimeOnlyFormatter
        case .watermark: formatter = watermarkFormatter
        case .dayKey: formatter = dayKeyFormatter
        }
        formatter.timeZone = timeZone
        return formatter.string(from: date)
    }

    enum DateKind {
        case bucketDate
        case bucketDateTime
        case bucketTimeOnly
        case watermark
        case dayKey
    }
}

public enum TokenVaneFormatters {
    private static let cache = FormatterCache()
    private static let posixLocale = Locale(identifier: "en_US_POSIX")
    private static let modelPaletteHex: [String] = [
        "#4F6BF0", // Crisp Cobalt
        "#249B74", // Emerald
        "#D96B43", // Coral Terracotta
        "#1B9BB5", // Ocean Cyan
        "#8B5CF6", // Soft Violet
        "#D99126", // Warm Amber
        "#CF4F86"  // Rose Pink
    ]
    private static let providerAccentHexMap: [String: String] = [
        "claude_code": "#D96B43",
        "codex": "#249B74",
        "antigravity": "#4F6BF0",
        "kimi_code": "#1B9BB5",
        "workbuddy": "#8B5CF6",
        "deepseek_harness": "#3B7BE8",
        "qcode": "#D99126",
        "minimax_code": "#CF4F86",
        "cursor": "#0EA5E9",
        "github_copilot": "#6366F1",
        "windsurf": "#14B8A6"
    ]
    public static let otherSeriesHex = "#64748B"
    public static let otherSeriesColor = color(fromHex: otherSeriesHex)

    private static func parseHexRgb(_ hex: String) -> (Int, Int, Int) {
        let clean = hex.hasPrefix("#") ? String(hex.dropFirst()) : hex
        let value = UInt32(clean, radix: 16) ?? 0x64748B
        return (Int((value >> 16) & 0xFF), Int((value >> 8) & 0xFF), Int(value & 0xFF))
    }

    private static func color(fromHex hex: String) -> Color {
        let (r, g, b) = parseHexRgb(hex)
        return Color(red: Double(r) / 255.0, green: Double(g) / 255.0, blue: Double(b) / 255.0)
    }

    private static func mixHexRgb(_ baseHex: String, with targetHex: String, weight: Double) -> String {
        let (br, bg, bb) = parseHexRgb(baseHex)
        let (tr, tg, tb) = parseHexRgb(targetHex)
        let w = min(1.0, max(0.0, weight))
        let r = Int((Double(br) * (1.0 - w) + Double(tr) * w).rounded(.toNearestOrAwayFromZero))
        let g = Int((Double(bg) * (1.0 - w) + Double(tg) * w).rounded(.toNearestOrAwayFromZero))
        let b = Int((Double(bb) * (1.0 - w) + Double(tb) * w).rounded(.toNearestOrAwayFromZero))
        return String(format: "#%02X%02X%02X", locale: posixLocale, r, g, b)
    }

    public static func validateExchangeRate(_ raw: String) -> Double? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let parsed = Double(trimmed), parsed.isFinite, parsed >= 0.1, parsed <= 100.0 else {
            return nil
        }
        return parsed
    }

    public static func exchangeRate(from rateString: String) -> Double {
        let parsed = Double(rateString.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 7.25
        return parsed.isFinite && parsed > 0 ? parsed : 7.25
    }

    public static func convertMicroUsd(
        _ microUsd: Int64,
        currency: String,
        rateString: String
    ) -> Double {
        convertMicroUsd(Double(microUsd), currency: currency, rateString: rateString)
    }

    private static func convertMicroUsd(_ microUsd: Double, currency: String, rateString: String) -> Double {
        let usd = microUsd / 1_000_000.0
        if currency.uppercased() == "CNY" {
            return usd * exchangeRate(from: rateString)
        }
        return usd
    }

    public static func formatCurrency(
        _ microUsd: Int64,
        currency: String,
        rateString: String
    ) -> String {
        formatCurrency(microUsd: Double(microUsd), currency: currency, rateString: rateString)
    }

    /// Takes fractions of a micro-dollar, so a computed price is rounded only once.
    public static func formatCurrency(
        microUsd: Double,
        currency: String,
        rateString: String,
        decimals fixedDecimals: Int? = nil
    ) -> String {
        let amount = convertMicroUsd(microUsd, currency: currency, rateString: rateString)
        let symbol = currency.uppercased() == "CNY" ? "¥" : "$"
        let absAmount = abs(amount)
        let sign = (amount < 0 && absAmount >= 0.00005) ? "-" : ""
        let decimals: Int
        if let fixedDecimals {
            decimals = fixedDecimals
        } else if absAmount >= 100.0 {
            decimals = 1
        } else if absAmount >= 1.0 || absAmount < 0.0001 {
            decimals = 2
        } else {
            decimals = 3
        }
        let numberPart = cache.formatDecimal(absAmount, decimals: decimals)
        return "\(sign)\(symbol)\(numberPart)"
    }

    public static func formatBalanceAmount(
        micro: Int64?,
        balCurrency: String,
        displayCurrency: String,
        rateString: String
    ) -> String {
        let upper = balCurrency.uppercased()
        if upper == "CREDITS_UNLIMITED" {
            return "Unlimited Credits"
        }
        guard let micro else { return "—" }
        let value = Double(micro) / 1_000_000.0
        if upper == "CREDITS" {
            return String(format: "%.2f Credits", locale: posixLocale, value)
        }
        if upper == "CNY" {
            return String(format: "¥%.2f", locale: posixLocale, value)
        }
        if upper == "USD" {
            return formatCurrency(micro, currency: displayCurrency, rateString: rateString)
        }
        return String(format: "%.2f %@", locale: posixLocale, value, balCurrency)
    }

    public static func formatCompactTokens(_ tokens: Int64) -> String {
        let absVal = Double(abs(tokens))
        let sign = tokens < 0 ? "-" : ""
        if absVal >= 1_000_000_000 {
            return String(format: "%@%.2fB", locale: posixLocale, sign, absVal / 1_000_000_000.0)
        }
        if absVal >= 1_000_000 {
            return String(format: "%@%.2fM", locale: posixLocale, sign, absVal / 1_000_000.0)
        }
        if absVal >= 1_000 {
            return String(format: "%@%.1fK", locale: posixLocale, sign, absVal / 1_000.0)
        }
        return "\(tokens)"
    }

    public static func formatExactInt(_ value: Int64) -> String {
        cache.formatInt(value)
    }

    public static func formatPercent(_ value: Double, decimals: Int = 1) -> String {
        let clamped = value.isFinite ? max(0.0, min(999.9, value)) : 0.0
        return String(format: "%.\(decimals)f%%", locale: posixLocale, clamped)
    }

    public static func remainingPercent(fromUsed usedPercent: Double) -> Double {
        let clampedUsed = usedPercent.isFinite ? min(100.0, max(0.0, usedPercent)) : 0.0
        return min(100.0, max(0.0, 100.0 - clampedUsed))
    }

    public static func formatRemainingPercent(fromUsed usedPercent: Double, decimals: Int = 1) -> String {
        let remaining = remainingPercent(fromUsed: usedPercent)
        return L10n.trFormat("quota.remaining_pct", default: "剩余 %@", formatPercent(remaining, decimals: decimals))
    }

    public static func formatTps(_ tps: Double?) -> String {
        guard let tps, tps.isFinite, tps > 0 else { return "—" }
        return String(format: "%.1f tok/s", locale: posixLocale, tps)
    }

    public static func formatDurationMs(_ ms: Double) -> String {
        guard ms.isFinite, ms > 0 else { return "—" }
        if ms >= 1000.0 {
            return String(format: "%.2fs", locale: posixLocale, ms / 1000.0)
        }
        return String(format: "%.0fms", locale: posixLocale, ms)
    }

    public static func formatBucketTimestamp(
        _ ms: Int64,
        isDateOnly: Bool,
        timeZone: TimeZone = .current
    ) -> String {
        let date = Date(timeIntervalSince1970: Double(ms) / 1000.0)
        return cache.formatDate(date, kind: isDateOnly ? .bucketDate : .bucketDateTime, timeZone: timeZone)
    }

    public static func formatChartAxisDate(
        _ date: Date,
        subDay: Bool,
        timeZone: TimeZone = .current
    ) -> String {
        cache.formatDate(date, kind: subDay ? .bucketTimeOnly : .bucketDate, timeZone: timeZone)
    }

    public static func formatWatermarkTimestamp(
        _ ms: Int64?,
        timeZone: TimeZone = .current
    ) -> String {
        guard let ms, ms > 0 else {
            return L10n.tr("sync.status.offline", default: "待同步")
        }
        let date = Date(timeIntervalSince1970: Double(ms) / 1000.0)
        return cache.formatDate(date, kind: .watermark, timeZone: timeZone)
    }

    public static func formatDayKey(
        _ date: Date,
        timeZone: TimeZone = .current
    ) -> String {
        cache.formatDate(date, kind: .dayKey, timeZone: timeZone)
    }

    public static func formatCountdown(untilMs: Int64?, now: Date = Date()) -> String {
        guard let untilMs, untilMs > 0 else {
            return L10n.tr("quota.new_cycle", default: "新周期")
        }
        let remainingSec = Int(max(0, Double(untilMs) / 1000.0 - now.timeIntervalSince1970))
        if remainingSec <= 0 {
            return L10n.tr("quota.resetting_soon", default: "即将重置")
        }
        let days = remainingSec / 86_400
        let hours = (remainingSec % 86_400) / 3_600
        let minutes = (remainingSec % 3_600) / 60
        let seconds = remainingSec % 60
        if days > 0 {
            return "\(days)d \(hours)h"
        }
        if hours > 0 {
            return String(format: "%dh %02dm", locale: posixLocale, hours, minutes)
        }
        return String(format: "%02d:%02d", locale: posixLocale, minutes, seconds)
    }

    public static func formatRelativeSync(atMs: Int64?, now: Date = Date()) -> String {
        guard let atMs, atMs > 0 else {
            return L10n.tr("sync.status.offline", default: "待同步")
        }
        let deltaSec = max(0, Int(now.timeIntervalSince1970 - Double(atMs) / 1000.0))
        if deltaSec < 15 { return L10n.tr("sync.relative.just_now", default: "刚刚") }
        if deltaSec < 60 { return L10n.trFormat("sync.relative.seconds_ago", default: "%lld秒前", Int64(deltaSec)) }
        if deltaSec < 3600 { return L10n.trFormat("sync.relative.minutes_ago", default: "%lld分前", Int64(deltaSec / 60)) }
        if deltaSec < 86400 { return L10n.trFormat("sync.relative.hours_ago", default: "%lld时前", Int64(deltaSec / 3600)) }
        return L10n.trFormat("sync.relative.days_ago", default: "%lld天前", Int64(deltaSec / 86400))
    }

    public static func providerShortCode(_ providerId: String) -> String {
        switch providerId {
        case "claude_code": return "CC"
        case "codex": return "Codex"
        case "antigravity": return "AG"
        case "kimi_code": return "KM"
        case "deepseek_harness": return "DS"
        case "qcode": return "QC"
        case "minimax_code": return "MM"
        case "workbuddy": return "WB"
        default: return String(providerId.prefix(2)).uppercased()
        }
    }

    public static func providerDisplayName(_ providerId: String) -> String {
        switch providerId {
        case "claude_code": return "Claude Code"
        case "codex": return "Codex"
        case "antigravity": return "Antigravity"
        case "kimi_code": return "Kimi Code"
        case "deepseek_harness": return "DeepSeek Harness"
        case "qcode": return "Qcode"
        case "minimax_code": return "MiniMax Code"
        case "workbuddy": return "Workbuddy"
        default: return providerId
        }
    }

    public static func providerAccentHex(_ providerId: String) -> String {
        let normalized = providerId.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return providerAccentHexMap[normalized] ?? otherSeriesHex
    }

    public static func providerColor(_ providerId: String) -> Color {
        color(fromHex: providerAccentHex(providerId))
    }

    public static func inferModelProviderId(_ modelKey: String) -> String? {
        let lower = modelKey.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !lower.isEmpty else { return nil }
        if lower.contains("claude") || lower.hasPrefix("anthropic/") {
            return "claude_code"
        }
        if lower.contains("gemini") || lower.hasPrefix("google/") {
            return "antigravity"
        }
        if lower.contains("codex") || lower.contains("chatgpt") || lower.hasPrefix("openai/") {
            return "codex"
        }
        let tokens = lower.split { ch in
            ch == "/" || ch == ":" || ch == "_" || ch == "." || ch == "-" || ch.isWhitespace
        }
        if tokens.contains(where: { token in
            if token == "gpt" || token == "o1" || token == "o3" || token == "o4" {
                return true
            }
            if token.hasPrefix("gpt"), let next = token.dropFirst(3).first, next.isNumber {
                return true
            }
            return false
        }) {
            return "codex"
        }
        if lower.contains("kimi") || lower.contains("moonshot") {
            return "kimi_code"
        }
        if lower.contains("deepseek") {
            return "deepseek_harness"
        }
        if lower.contains("qwen") || lower.contains("qcode") || lower.contains("dashscope") {
            return "qcode"
        }
        if lower.contains("minimax") {
            return "minimax_code"
        }
        return nil
    }

    public static func resolveModelProviderId(_ modelKey: String, providerId: String? = nil) -> String? {
        if let raw = providerId?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
           providerAccentHexMap[raw] != nil {
            return raw
        }
        return inferModelProviderId(modelKey)
    }

    public static func providerModelVariantHex(_ providerId: String, variantIndex: Int) -> String {
        let base = providerAccentHex(providerId)
        if variantIndex <= 0 { return base }
        switch variantIndex % 6 {
        case 1: return mixHexRgb(base, with: "#FFFFFF", weight: 0.32)
        case 2: return mixHexRgb(base, with: "#0F172A", weight: 0.26)
        case 3: return mixHexRgb(base, with: "#FFFFFF", weight: 0.52)
        case 4: return mixHexRgb(base, with: "#0F172A", weight: 0.42)
        case 5: return mixHexRgb(base, with: "#FFFFFF", weight: 0.18)
        default: return mixHexRgb(base, with: "#0F172A", weight: 0.14)
        }
    }

    public static func providerModelVariantColor(_ providerId: String, variantIndex: Int) -> Color {
        color(fromHex: providerModelVariantHex(providerId, variantIndex: variantIndex))
    }

    public static func modelSeriesHexColors(_ items: [(key: String, providerId: String?)]) -> [String: String] {
        var colors: [String: String] = [:]
        var providerSlots: [String: Int] = [:]
        var unknownIdx = 0
        for item in items {
            if colors[item.key] != nil { continue }
            if let providerId = resolveModelProviderId(item.key, providerId: item.providerId) {
                let slot = providerSlots[providerId, default: 0]
                providerSlots[providerId] = slot + 1
                colors[item.key] = providerModelVariantHex(providerId, variantIndex: slot)
            } else {
                colors[item.key] = modelPaletteHex[unknownIdx % modelPaletteHex.count]
                unknownIdx += 1
            }
        }
        return colors
    }

    public static func modelSeriesColors(_ items: [(key: String, providerId: String?)]) -> [String: Color] {
        modelSeriesHexColors(items).mapValues { color(fromHex: $0) }
    }

    public static func tokenTypeColor(_ key: String) -> Color {
        switch key {
        case "input": return Color(red: 0.310, green: 0.420, blue: 0.941)            // #4F6BF0
        case "output": return Color(red: 0.141, green: 0.608, blue: 0.455)           // #249B74
        case "cache_read": return Color(red: 0.106, green: 0.608, blue: 0.710)       // #1B9BB5
        case "cache_write": return Color(red: 0.851, green: 0.569, blue: 0.149)      // #D99126
        case "reasoning": return Color(red: 0.851, green: 0.420, blue: 0.263)        // #D96B43
        default: return otherSeriesColor                                             // #64748B
        }
    }

    public static func seriesColor(
        dimensionKey: String,
        seriesKey: String,
        index: Int,
        providerId: String? = nil,
        variantIndex: Int = 0
    ) -> Color {
        switch dimensionKey {
        case "provider":
            return providerColor(seriesKey)
        case "token_type":
            return tokenTypeColor(seriesKey)
        default:
            if let resolvedProvider = resolveModelProviderId(seriesKey, providerId: providerId) {
                return providerModelVariantColor(resolvedProvider, variantIndex: variantIndex)
            }
            return color(fromHex: modelPaletteHex[abs(index) % modelPaletteHex.count])
        }
    }

    public static func quotaSeverityColor(usedPercent: Double) -> Color {
        if usedPercent >= 95.0 {
            return Color(red: 0.839, green: 0.271, blue: 0.271) // #D64545
        }
        if usedPercent >= 80.0 {
            return Color(red: 0.831, green: 0.533, blue: 0.165) // #D4882A
        }
        return Color(red: 0.231, green: 0.482, blue: 0.910) // #3B7BE8
    }

    /// Removes redundant period tokens like `"7d 周限额"` / `"7d 周额度"` -> `"周限额"` and unifies
    /// weekly/monthly naming (`周额度` -> `周限额`, `月额度` -> `月限额`), while preserving
    /// pool prefixes (`"Gemini 模型池 · 7d 周限额"` -> `"Gemini 模型池 · 周限额"`)
    /// and standalone durations (`"7d"` -> `"7d"`, `"5h 滚动窗口"` -> `"5h 滚动窗口"`).
    public static func formatWindowLabel(_ raw: String) -> String {
        var text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return raw }

        let replacements: [(pattern: String, replacement: String)] = [
            ("7d 周限额窗口", "周限额"),
            ("7D 周限额窗口", "周限额"),
            ("7d 周额度窗口", "周限额"),
            ("7D 周额度窗口", "周限额"),
            ("7d 周限额", "周限额"),
            ("7D 周限额", "周限额"),
            ("7d 周额度", "周限额"),
            ("7D 周额度", "周限额"),
            ("周限额窗口", "周限额"),
            ("周额度窗口", "周限额"),
            ("周额度", "周限额"),
            ("7d weekly", "Weekly"),
            ("7d Weekly", "Weekly"),
            ("7D Weekly", "Weekly"),
            ("30d 月度限额", "月限额"),
            ("30d 月度额度", "月限额"),
            ("30d 月限额", "月限额"),
            ("30d 月额度", "月限额"),
            ("月限额窗口", "月限额"),
            ("月额度窗口", "月限额"),
            ("月度额度", "月限额"),
            ("月额度", "月限额")
        ]

        for entry in replacements {
            if text.contains(entry.pattern) {
                text = text.replacingOccurrences(of: entry.pattern, with: entry.replacement)
            }
        }

        while text.contains("  ") {
            text = text.replacingOccurrences(of: "  ", with: " ")
        }
        return text.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

public struct QuotaCountdownText: View {
    public let resetsAtMs: Int64?
    public let referenceDate: Date
    public let activePrefix: String?
    public let activeSuffix: String?

    public init(
        resetsAtMs: Int64?,
        referenceDate: Date = Date(),
        activePrefix: String? = nil,
        activeSuffix: String? = nil
    ) {
        self.resetsAtMs = resetsAtMs
        self.referenceDate = referenceDate
        self.activePrefix = activePrefix
        self.activeSuffix = activeSuffix
    }

    public var body: some View {
        if let resetsAtMs, resetsAtMs > 0 {
            let resetDate = Date(timeIntervalSince1970: Double(resetsAtMs) / 1000.0)
            let remaining = resetDate.timeIntervalSince(referenceDate)
            if remaining <= 0 {
                Text(L10n.tr("quota.resetting_soon", default: "即将重置"))
            } else {
                HStack(spacing: 0) {
                    if let activePrefix, !activePrefix.isEmpty {
                        Text(activePrefix)
                    }
                    if remaining >= 86_400 {
                        Text(TokenVaneFormatters.formatCountdown(untilMs: resetsAtMs, now: referenceDate))
                    } else {
                        Text(timerInterval: referenceDate...resetDate, countsDown: true)
                    }
                    if let activeSuffix, !activeSuffix.isEmpty {
                        Text(activeSuffix)
                    }
                }
            }
        } else {
            Text(L10n.tr("quota.new_cycle", default: "新周期"))
        }
    }
}
