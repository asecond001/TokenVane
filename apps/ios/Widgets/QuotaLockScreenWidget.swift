import SwiftUI
import WidgetKit

public struct QuotaLockScreenWidget: Widget {
    public let kind: String = "com.asecond.tokenvane.quota-lockscreen"

    public init() {}

    public var body: some WidgetConfiguration {
        StaticConfiguration(kind: kind, provider: DashboardTimelineProvider()) { entry in
            QuotaLockScreenEntryView(entry: entry)
                .containerBackground(.clear, for: .widget)
        }
        .configurationDisplayName(LocalizedStringKey("widget.lockscreen.title"))
        .description(LocalizedStringKey("widget.lockscreen.desc"))
        .supportedFamilies([.accessoryCircular, .accessoryRectangular, .accessoryInline])
    }
}

private struct QuotaLockScreenEntryView: View {
    @Environment(\.widgetFamily) private var family
    let entry: DashboardWidgetEntry

    var body: some View {
        let snap = entry.snapshot
        let primary = snap.primaryQuotas.first
        let cost = TokenVaneFormatters.formatCurrency(snap.todayCostMicroUsd, currency: snap.currency, rateString: snap.usdToCnyRate)
        let tokens = TokenVaneFormatters.formatCompactTokens(snap.todayTokens)

        switch family {
        case .accessoryCircular:
            let pct = primary.map { TokenVaneFormatters.remainingPercent(fromUsed: $0.usedPercent) } ?? 0.0
            Gauge(value: pct, in: 0...100) {
                Text(primary.map { TokenVaneFormatters.providerShortCode($0.providerId) } ?? "TV")
                    .minimumScaleFactor(0.6)
            } currentValueLabel: {
                Text("\(Int(pct.rounded()))%")
                    .font(.caption2.weight(.bold))
                    .monospacedDigit()
            }
            .gaugeStyle(.accessoryCircularCapacity)

        case .accessoryRectangular:
            VStack(alignment: .leading, spacing: 3) {
                ViewThatFits(in: .horizontal) {
                    Text(L10n.trFormat("widget.lock.today_prefix", default: "今日 %@ · %@", tokens, cost))
                    Text(L10n.trFormat("live.today_prefix", default: "今日 %@", tokens))
                }
                .font(.caption.weight(.semibold))
                .monospacedDigit()
                .lineLimit(1)
                if let primary {
                    let remainingPct = TokenVaneFormatters.remainingPercent(fromUsed: primary.usedPercent)
                    ProgressView(value: min(1.0, max(0.0, remainingPct / 100.0)))
                        .progressViewStyle(.linear)
                    let quota = "\(TokenVaneFormatters.formatWindowLabel(primary.windowLabel)) \(TokenVaneFormatters.formatRemainingPercent(fromUsed: primary.usedPercent, decimals: 0)) ·"
                    HStack(spacing: 4) {
                        ViewThatFits(in: .horizontal) {
                            Text("\(TokenVaneFormatters.providerDisplayName(primary.providerId)) \(quota)")
                            Text("\(TokenVaneFormatters.providerShortCode(primary.providerId)) \(quota)")
                        }
                        QuotaCountdownText(resetsAtMs: primary.resetsAtMs, referenceDate: entry.date)
                    }
                    .font(.caption2)
                    .monospacedDigit()
                    .lineLimit(1)
                } else {
                    Text(L10n.trFormat("widget.lock.devices", default: "%lld 台设备 · 待同步", snap.activeDeviceCount))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }

        default: // .accessoryInline
            if let primary {
                let remaining = TokenVaneFormatters.formatRemainingPercent(fromUsed: primary.usedPercent, decimals: 0)
                ViewThatFits(in: .horizontal) {
                    Text("TV \(tokens) tok · \(TokenVaneFormatters.providerDisplayName(primary.providerId)) \(remaining)")
                    Text("\(tokens) · \(TokenVaneFormatters.providerShortCode(primary.providerId)) \(remaining)")
                }
                .monospacedDigit()
            } else {
                ViewThatFits(in: .horizontal) {
                    Text("TV \(tokens) tok · \(cost)")
                    Text("TV \(tokens) tok")
                }
                .monospacedDigit()
            }
        }
    }
}
