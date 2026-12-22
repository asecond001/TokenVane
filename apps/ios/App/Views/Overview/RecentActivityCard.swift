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

struct RecentActivitySection: View {
    let store: AppStore

    var body: some View {
        let sessions = store.overview?.activeSessions ?? []
        if !sessions.isEmpty {
            TimelineView(.periodic(from: .now, by: 15)) { timeline in
                let rows = sessions.filter { $0.status(at: timeline.date) != nil }
                if !rows.isEmpty {
                    PageSection(L10n.tr("activity.title", default: "最近活动")) {
                        if rows.count > 2 {
                            NavigationLink {
                                RecentActivityList(store: store)
                            } label: {
                                TextLinkLabel(title: L10n.trFormat("activity.all", default: "全部 %lld 项", Int64(rows.count)))
                            }
                            .buttonStyle(.plain)
                        }
                    } content: {
                        CardList {
                            ForEach(rows.prefix(2)) { ActivityRow(store: store, session: $0, now: timeline.date) }
                        }
                    }
                }
            }
        }
    }
}

private struct RecentActivityList: View {
    let store: AppStore

    var body: some View {
        let sessions = store.overview?.activeSessions ?? []
        PageScroll(store: store) {
            Group {
                if sessions.isEmpty {
                    CardList {
                        ValueRow(title: L10n.tr("activity.empty", default: "近 15 分钟没有活动"))
                    }
                } else {
                    TimelineView(.periodic(from: .now, by: 15)) { timeline in
                        let rows = sessions.filter { $0.status(at: timeline.date) != nil }
                        CardList {
                            if rows.isEmpty {
                                ValueRow(title: L10n.tr("activity.empty", default: "近 15 分钟没有活动"))
                            }
                            ForEach(rows) { ActivityRow(store: store, session: $0, now: timeline.date) }
                        }
                    }
                }
            }
            .faded(unless: store.overviewIsCurrent, store)
        }
        .navigationTitle(L10n.tr("activity.title", default: "最近活动"))
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct ActivityRow: View {
    let store: AppStore
    let session: ActiveSessionSummaryDTO
    let now: Date

    var body: some View {
        let live = session.status(at: now) == "active"
        PageLink(ValueRow(
            title: session.displayName,
            detail: session.modelId,
            value: store.activityFigure(session, TokenVaneFormatters.formatCompactTokens(session.totalTokens)),
            valueDetail: live
                ? L10n.tr("activity.active", default: "活跃中")
                : TokenVaneFormatters.formatRelativeSync(atMs: session.lastActiveAtMs, now: now),
            dot: live ? SemanticColors.statusLive : Color.secondary.opacity(0.5)
        )) { ActivityDetail(store: store, session: session) }
    }
}

private struct ActivityDetail: View {
    let store: AppStore
    let session: ActiveSessionSummaryDTO

    var body: some View {
        // Follow the live numbers while the page is open; keep the last ones once the session drops out.
        let row = store.overview?.activeSessions.first { $0.id == session.id } ?? session
        let isDevice = row.deviceName != nil
        PageScroll(store: store) {
            VStack(alignment: .leading, spacing: 0) {
                Text(isDevice
                     ? L10n.tr("overview.hero.today_tokens", default: "今日 Token")
                     : L10n.tr("activity.session_tokens", default: "本次会话 Token"))
                    .font(.subheadline)
                    .foregroundStyle(SemanticColors.textSecondary)
                Headline(value: store.activityFigure(row, TokenVaneFormatters.formatCompactTokens(row.totalTokens)))
            }
            CardList {
                ValueRow(title: L10n.tr("dim.provider", default: "服务商"),
                         value: TokenVaneFormatters.providerDisplayName(row.providerId))
                ValueRow(title: L10n.tr("dim.model", default: "模型"), value: row.modelId)
            }
            CardList {
                ValueRow(title: L10n.tr("models.sort.cost", default: "等效费用"),
                         value: store.activityFigure(row, store.money(row.estimatedCostMicroUsd)))
                ValueRow(title: L10n.tr("overview.metric.requests", default: "请求数"),
                         value: store.activityFigure(row, TokenVaneFormatters.formatExactInt(row.requestCount)))
                if let speed = row.latestOutputTps, speed > 0 {
                    ValueRow(title: isDevice
                             ? L10n.tr("activity.mean_title", default: "该小时平均速率")
                             : L10n.tr("activity.speed_title", default: "最近速率"),
                             value: TokenVaneFormatters.formatTps(speed))
                }
            }
        }
        .navigationTitle(row.displayName)
        .navigationBarTitleDisplayMode(.inline)
    }
}

private extension AppStore {
    /// Another device reports its whole day as one activity; that total ends with the day it was last active on.
    func activityFigure(_ session: ActiveSessionSummaryDTO, _ text: String) -> String {
        let activeAt = Date(timeIntervalSince1970: Double(session.lastActiveAtMs) / 1000)
        return session.deviceName == nil || isCurrent(.day, countedAt: activeAt) ? text : "—"
    }
}
