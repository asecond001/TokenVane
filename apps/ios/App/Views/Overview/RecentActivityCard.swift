import SwiftUI

extension ActiveSessionSummaryDTO {
    var displayName: String {
        if let name = deviceName?.trimmingCharacters(in: .whitespacesAndNewlines), !name.isEmpty { return name }
        if let title = sessionTitle?.trimmingCharacters(in: .whitespacesAndNewlines), !title.isEmpty { return title }
        let project = projectLabel.trimmingCharacters(in: .whitespacesAndNewlines)
        let fallback = project.isEmpty || project.lowercased() == "workspace"
            ? TokenVaneFormatters.providerDisplayName(providerId) : project
        return "\(fallback) · \(sessionKey)"
    }

    // Match the core's windows even when sync is paused and the report is no longer refreshed.
    func status(at date: Date) -> String? {
        let age = date.timeIntervalSince1970 - Double(lastActiveAtMs) / 1000
        guard age <= 900 else { return nil }
        return age <= 120 && activityState == "active" ? "active" : "recent"
    }
}

struct RecentActivityCard: View {
    let sessions: [ActiveSessionSummaryDTO]
    let currency: String
    let rate: String
    @State private var expanded = false
    @Environment(\.dynamicTypeSize) private var textSize

    var body: some View {
        TimelineView(.periodic(from: .now, by: 15)) { timeline in
            let rows = sessions.filter { $0.status(at: timeline.date) != nil }
            if !rows.isEmpty {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Text(L10n.tr("activity.title", default: "最近活动"))
                            .font(.subheadline.weight(.semibold))
                        Spacer()
                        Text(L10n.tr("activity.window", default: "近 15 分钟"))
                            .font(.caption2).foregroundStyle(.secondary)
                    }
                    ForEach(rows.prefix(expanded ? rows.count : 2)) { row in
                        HairlineDivider()
                        activityRow(row, at: timeline.date)
                    }
                    if rows.count > 2 {
                        Button(expanded ? L10n.tr("overview.collapse", default: "收起")
                               : L10n.trFormat("activity.more", default: "再显示 %lld 项活动", Int64(rows.count - 2))) {
                            expanded.toggle()
                        }
                        .font(.caption.weight(.medium))
                    }
                }
                .surfaceCard()
            }
        }
    }

    private func activityRow(_ row: ActiveSessionSummaryDTO, at now: Date) -> some View {
        let live = row.status(at: now) == "active"
        let layout = textSize >= .xxLarge
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 5))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 10))
        let tokens = TokenVaneFormatters.formatCompactTokens(row.totalTokens)
        let cost = TokenVaneFormatters.formatCurrency(row.estimatedCostMicroUsd, currency: currency, rateString: rate)
        return VStack(alignment: .leading, spacing: 5) {
            layout {
                Label(row.displayName, systemImage: row.deviceName == nil ? "text.bubble" : "desktopcomputer")
                    .font(.subheadline.weight(.medium))
                    .lineLimit(2)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Text(live ? L10n.tr("activity.active", default: "活跃中") : L10n.tr("activity.recent", default: "近期"))
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(live ? SemanticColors.statusLive : .secondary)
                    .fixedSize()
            }
            Text("\(TokenVaneFormatters.providerDisplayName(row.providerId)) · \(row.modelId)")
                .font(.caption).foregroundStyle(.secondary)
            layout {
                Text(row.deviceName == nil ? "\(tokens) tok" : L10n.trFormat("activity.today", default: "今日 %@ tok", tokens))
                    .font(.caption.weight(.semibold))
                    .rollingMetrics(row.totalTokens)
                    .layoutPriority(1)
                Text("\(cost) · \(row.requestCount) req")
                    .font(.caption2).foregroundStyle(.secondary).tabularMetrics()
            }
            if let speed = row.latestOutputTps, speed > 0 {
                let formatted = TokenVaneFormatters.formatTps(speed)
                Text(row.deviceName == nil ? formatted : L10n.trFormat("activity.mean", default: "该小时均速 %@", formatted))
                    .font(.caption2).foregroundStyle(.secondary).tabularMetrics()
            }
        }
        .accessibilityElement(children: .combine)
    }
}
