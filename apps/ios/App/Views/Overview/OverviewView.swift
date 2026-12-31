import Charts
import SwiftUI

/// Today at a glance: one number, its shape over the day, active quotas and who is working right now.
struct OverviewView: View {
    @Environment(\.dynamicTypeSize) private var textSize
    @Bindable var store: AppStore
    var openSettings: (SettingsDestination) -> Void = { _ in }
    @State private var quotaDetail: RemoteSubscriptionSnapshotDTO?
    @State private var showAllOverviewQuotas = false

    private var isUnpaired: Bool {
        !store.syncConfigConfigured && (store.bootstrap?.syncedDevices.isEmpty ?? true)
    }

    var body: some View {
        PageScroll(store: store) {
            if let error = store.coreInitError {
                coreError(error)
            } else if isUnpaired {
                EmptyPage(
                    icon: "qrcode.viewfinder",
                    title: L10n.tr("overview.empty.title", default: "配对电脑，查看用量"),
                    message: L10n.tr("overview.empty.message", default: "在电脑端「偏好设置」点「配对其他设备」，再用这台设备扫码。")
                ) {
                    Button { openSettings(.pair) } label: {
                        FilledButtonLabel(title: SettingsDestination.pair.title)
                    }
                    .buttonStyle(LiquidPressButtonStyle())
                    .accessibilityIdentifier("overview.pairActionButton")
                }
            } else {
                PageNotices(store: store, showsHealthySync: true)
                today.faded(unless: store.overview == nil || store.overviewIsCurrent, store)
                quotas
                RecentActivitySection(store: store)
                    .faded(unless: store.overview == nil || store.overviewIsCurrent, store)
                distribution.faded(unless: store.overview == nil || store.overviewIsCurrent, store)
            }
        }
        .scopeFilter(store)
        .task { await store.ensureOverviewLoaded() }
        .sheet(item: $quotaDetail) { QuotaWindowDetailSheet(store: store, subscription: $0) }
    }

    private func coreError(_ message: String) -> some View {
        CardList {
            VStack(alignment: .leading, spacing: 10) {
                Text(L10n.tr("overview.core_error.title", default: "无法打开本机数据"))
                    .font(.title3.weight(.semibold))
                Text(L10n.tr("overview.core_error.message", default: "电脑上的数据不受影响。请完全退出后重新打开 App。"))
                    .font(.subheadline)
                    .foregroundStyle(SemanticColors.textSecondary)
                Text(message)
                    .font(.footnote.monospaced())
                    .foregroundStyle(SemanticColors.textDanger)
                    .textSelection(.enabled)
            }
            .padding(.vertical, 16)
            .accessibilityIdentifier("overview.coreErrorBanner")
            Button { openSettings(.diagnostics) } label: {
                ValueRow(title: SettingsDestination.diagnostics.title, chevron: true)
            }
            .buttonStyle(RowButtonStyle())
        }
    }

    // MARK: - Today

    private var today: some View {
        let report = store.overview
        let unknown = store.todayIsUnknown
        return VStack(alignment: .leading, spacing: 0) {
            Text(L10n.tr("overview.hero.today_tokens", default: "今日 Token"))
                .font(.subheadline)
                .foregroundStyle(SemanticColors.textSecondary)
            Headline(value: unknown ? "—" : TokenVaneFormatters.formatCompactTokens(report?.todayTokens ?? 0), large: true)
                .accessibilityIdentifier("overview.totalTokens")
            Group {
                if unknown {
                    Text(store.todayUnknownReason)
                } else {
                    let layout = textSize >= .xxLarge
                        ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4))
                        : AnyLayout(HStackLayout(spacing: 16))
                    layout {
                        ChangeText(percent: report?.todayTokensDeltaPct, reference: L10n.tr("delta.vs_yesterday", default: "较昨日同期"))
                        Text(L10n.trFormat("overview.about_cost", default: "约 %@", store.money(report?.todayCostMicroUsd ?? 0)))
                            .monospacedDigit()
                    }
                }
            }
            .font(.subheadline)
            .foregroundStyle(SemanticColors.textSecondary)

            if !unknown {
                hourlyChart
                    .padding(.top, 22)
                NavigationLink {
                    TodayDetailView(store: store)
                } label: {
                    TextLinkLabel(title: L10n.tr("today.title", default: "今日用量与速率"), chevron: true)
                }
                .buttonStyle(.plain)
                .padding(.top, 14)
                .accessibilityIdentifier("overview.todayDetail")
            }
        }
    }

    private var hourlyChart: some View {
        let points = store.overview?.todayHourlyPulse ?? []
        let start = points.first.map { Date(timeIntervalSince1970: Double($0.bucketStartMs) / 1000) }
            ?? Calendar.current.startOfDay(for: Date())
        let segments = IntradayPulseSegment.grouped(store.overview, by: .model)
        let legend = IntradayPulseSegment.legend(segments, dimension: .model)
        return VStack(alignment: .leading, spacing: 12) {
            hourlyBars(segments, legend: legend, start: start)
            if !legend.isEmpty {
                WrappingRow(spacing: 14, lineSpacing: 6) {
                    ForEach(legend, id: \.label) { item in
                        HStack(spacing: 5) {
                            Circle().fill(item.color).frame(width: 7, height: 7)
                            Text(item.label).lineLimit(1).truncationMode(.middle)
                        }
                    }
                }
                .font(.caption)
                .foregroundStyle(SemanticColors.textSecondary)
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("overview.hourlyLegend")
            }
        }
    }

    private func hourlyBars(
        _ segments: [IntradayPulseSegment], legend: [(label: String, color: Color)], start: Date
    ) -> some View {
        Chart(segments) { segment in
            BarMark(
                x: .value(L10n.tr("chart.axis.time", default: "时间"), segment.date, unit: .hour),
                y: .value(L10n.tr("chart.axis.tokens", default: "Tokens"), segment.tokens),
                width: .ratio(0.64)
            )
            .cornerRadius(2)
            .foregroundStyle(by: .value(L10n.tr("chart.axis.series", default: "系列"), segment.typeLabel))
        }
        .chartForegroundStyleScale(domain: legend.map(\.label), range: legend.map(\.color))
        .chartLegend(.hidden)
        .chartXScale(domain: start...start.addingTimeInterval(86_400))
        .chartXAxis {
            AxisMarks(values: .stride(by: .hour, count: 6)) { value in
                AxisValueLabel {
                    if let date = value.as(Date.self) {
                        Text(TokenVaneFormatters.formatChartAxisDate(date, subDay: true))
                            .font(.caption)
                            .foregroundStyle(SemanticColors.textSecondary)
                    }
                }
            }
        }
        .chartYAxis(.hidden)
        .frame(height: 124)
    }

    // MARK: - Quotas

    private static let defaultVisibleQuotaCount = 4

    private var quotas: some View {
        let subscriptions = store.selectedDeviceId.map { device in
            (store.bootstrap?.remoteSubscriptions ?? []).filter { $0.deviceId == device }
        } ?? store.bootstrap?.mergedSubscriptions ?? []
        let filtered = subscriptions.filter {
            store.selectedProviderId == nil || $0.providerId == store.selectedProviderId
        }
        return TimelineView(.everyMinute) { timeline in
            let nowMs = Int64(timeline.date.timeIntervalSince1970 * 1000)
            let ranked = OverviewQuotaRanking.groups(filtered, nowMs: nowMs)
            let visible = showAllOverviewQuotas
                ? ranked
                : Array(ranked.prefix(Self.defaultVisibleQuotaCount))
            let hiddenCount = max(0, ranked.count - Self.defaultVisibleQuotaCount)

            PageSection(L10n.tr("overview.quotas.title", default: "订阅余量")) {
                Button { store.selectedTab = .quotas } label: {
                    let allTitle = ranked.count > Self.defaultVisibleQuotaCount
                        ? L10n.trFormat("overview.quotas.all_count", default: "全部 %lld 项", Int64(ranked.count))
                        : L10n.tr("overview.quotas.all", default: "全部")
                    TextLinkLabel(title: allTitle)
                }
                .buttonStyle(.plain)
            } content: {
                if visible.isEmpty {
                    CardList {
                        ValueRow(title: L10n.tr("overview.quotas.waiting", default: "还没有订阅余量"))
                    }
                } else {
                    CardList {
                        ForEach(visible) { group in
                            OverviewQuotaGroupRow(group: group, now: timeline.date) { quotaDetail = $0 }
                        }
                        if hiddenCount > 0 {
                            overviewQuotaExpandButton(hiddenCount: hiddenCount)
                        }
                    }
                    .accessibilityIdentifier("overview.quotasCard")
                }
            }
        }
    }

    private func overviewQuotaExpandButton(hiddenCount: Int) -> some View {
        Button {
            withAnimation(.snappy(duration: 0.24)) {
                showAllOverviewQuotas.toggle()
            }
        } label: {
            HStack(spacing: 6) {
                Text(showAllOverviewQuotas
                     ? L10n.tr("overview.quotas.collapse", default: "收起")
                     : L10n.trFormat("overview.quotas.expand_more", default: "展开其余 %lld 项", Int64(hiddenCount)))
                Image(systemName: showAllOverviewQuotas ? "chevron.up" : "chevron.down")
                    .font(.caption.weight(.semibold))
            }
            .font(.subheadline.weight(.medium))
            .foregroundStyle(.tint)
            .frame(maxWidth: .infinity, minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(RowButtonStyle())
        .accessibilityIdentifier("overview.quotas.expandToggle")
    }

    // MARK: - Where it went

    private var distribution: some View {
        let top = store.todayIsUnknown ? nil : store.overview?.providerShares.first
        let devices = store.bootstrap?.syncedDevices ?? []
        return PageSection(L10n.tr("overview.distribution", default: "用量分布")) {
            CardList {
                PageLink(ValueRow(
                    title: L10n.tr("usage.title", default: "服务商与模型"),
                    value: top.map { "\($0.label) \(TokenVaneFormatters.formatPercent($0.tokenSharePercent, decimals: 0))" } ?? "",
                    quiet: true
                )) { TodayUsageView(store: store) }
                PageLink(ValueRow(
                    title: L10n.tr("overview.devices.title", default: "同步设备"),
                    value: devices.isEmpty
                        ? L10n.tr("overview.devices.waiting", default: "等待中")
                        : L10n.trFormat("overview.devices.count", default: "%lld 台", Int64(devices.count)),
                    quiet: true
                )) { DevicesView(store: store) }
            }
        }
    }
}

extension AppStore {
    /// A cost in the display currency.
    func money(_ microUsd: Int64) -> String {
        TokenVaneFormatters.formatCurrency(microUsd, currency: currency, rateString: usdToCnyRate)
    }

    /// A price worked out from a cost and a token count. A large cost over very few tokens may not be a usable amount.
    func price(_ microUsd: Double, basis: PriceBasis = .actual) -> String {
        guard Int64(exactly: microUsd.rounded()) != nil else { return "—" }
        return TokenVaneFormatters.formatCurrency(
            microUsd: microUsd, currency: currency, rateString: usdToCnyRate, decimals: basis.priceDecimals)
    }
}

extension TimeBucketPointDTO {
    var totalTokens: Int64 { inputTokens + outputTokens + reasoningTokens + cacheReadTokens + cacheWriteTokens }
}

/// Lays items out left to right, starting a new line when one does not fit.
private struct WrappingRow: Layout {
    let spacing: CGFloat
    let lineSpacing: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        arrange(subviews, width: proposal.width ?? .infinity).size
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        for (subview, frame) in zip(subviews, arrange(subviews, width: bounds.width).frames) {
            subview.place(at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                          proposal: ProposedViewSize(frame.size))
        }
    }

    private func arrange(_ subviews: Subviews, width: CGFloat) -> (frames: [CGRect], size: CGSize) {
        var frames = [CGRect]()
        var x: CGFloat = 0, y: CGFloat = 0, lineHeight: CGFloat = 0, widest: CGFloat = 0
        for subview in subviews {
            let ideal = subview.sizeThatFits(.unspecified)
            let size = CGSize(width: min(ideal.width, width), height: ideal.height)
            if x > 0, x + size.width > width {
                x = 0
                y += lineHeight + lineSpacing
                lineHeight = 0
            }
            frames.append(CGRect(origin: CGPoint(x: x, y: y), size: size))
            widest = max(widest, x + size.width)
            x += size.width + spacing
            lineHeight = max(lineHeight, size.height)
        }
        return (frames, CGSize(width: widest, height: y + lineHeight))
    }
}

/// All quota windows of one subscription, shown together on the overview.
struct OverviewQuotaGroup: Identifiable {
    let id: String
    let providerId: String
    let planName: String
    let pools: [Pool]

    /// Windows that draw on the same allowance, shortest first.
    struct Pool: Identifiable {
        /// Empty unless the plan has separate allowances per model family.
        let name: String
        let windows: [RemoteSubscriptionSnapshotDTO]

        var id: String { name }
    }

    var lastChangedAtMs: Int64? {
        pools.flatMap(\.windows).compactMap(\.changedAtMs).filter { $0 > 0 }.max()
    }
}

/// Orders overview subscription windows by recent actual movement instead of raw depletion,
/// preventing an exhausted idle subscription from remaining pinned at the top indefinitely.
enum OverviewQuotaRanking {
    static let recentExhaustionWindowMs: Int64 = 2 * 3_600_000

    static func rank(_ items: [RemoteSubscriptionSnapshotDTO], nowMs: Int64) -> [RemoteSubscriptionSnapshotDTO] {
        // Precompute sort keys once (O(N)) rather than re-parsing window IDs during O(N log N) comparisons.
        let keyed = items.map { item in
            (
                item: item,
                tier: tier(item, nowMs: nowMs),
                changed: item.changedAtMs ?? 0,
                freshness: item.observedAtMs ?? item.updatedAtMs,
                exhausted: item.usedPercent >= 99.95
            )
        }
        return keyed.sorted { lhs, rhs in
            if lhs.tier != rhs.tier { return lhs.tier < rhs.tier }
            if lhs.changed != rhs.changed { return lhs.changed > rhs.changed }
            if lhs.tier == 1 {
                if lhs.item.usedPercent != rhs.item.usedPercent { return lhs.item.usedPercent > rhs.item.usedPercent }
                if lhs.freshness != rhs.freshness { return lhs.freshness > rhs.freshness }
            } else {
                if lhs.freshness != rhs.freshness { return lhs.freshness > rhs.freshness }
                if lhs.exhausted != rhs.exhausted { return !lhs.exhausted }
                if lhs.item.usedPercent != rhs.item.usedPercent { return lhs.item.usedPercent > rhs.item.usedPercent }
            }
            if lhs.item.planName != rhs.item.planName { return lhs.item.planName < rhs.item.planName }
            return lhs.item.windowId < rhs.item.windowId
        }
        .map(\.item)
    }

    /// Puts the windows of each subscription together. A subscription ranks where its best-ranked window does.
    static func groups(_ items: [RemoteSubscriptionSnapshotDTO], nowMs: Int64) -> [OverviewQuotaGroup] {
        var order: [String] = []
        var members: [String: [RemoteSubscriptionSnapshotDTO]] = [:]
        for item in rank(items, nowMs: nowMs) {
            let key = "\(item.deviceId)::\(item.planId)"
            if members[key] == nil { order.append(key) }
            members[key, default: []].append(item)
        }
        return order.compactMap { key in
            guard let windows = members[key], let first = windows.first else { return nil }
            return OverviewQuotaGroup(
                id: key,
                providerId: first.providerId,
                planName: first.planName,
                pools: pools(windows)
            )
        }
    }

    /// The order must not depend on usage, so that windows keep their place while the numbers move.
    private static func pools(_ windows: [RemoteSubscriptionSnapshotDTO]) -> [OverviewQuotaGroup.Pool] {
        Dictionary(grouping: windows) { splitLabel($0.windowLabel).pool }
            .map { name, members in
                OverviewQuotaGroup.Pool(name: name, windows: members.sorted { lhs, rhs in
                    let (left, right) = (windowHours(lhs.windowId), windowHours(rhs.windowId))
                    return left != right ? left < right : lhs.windowId < rhs.windowId
                })
            }
            .sorted { $0.name < $1.name }
    }

    /// Splits "Gemini 模型池 · 5h 限额" into the pool and the window; other labels have no pool.
    static func splitLabel(_ label: String) -> (pool: String, window: String) {
        guard let separator = label.range(of: " · ") else { return ("", label) }
        return (String(label[..<separator.lowerBound]), String(label[separator.upperBound...]))
    }

    private static func windowHours(_ windowId: String) -> Int64 {
        let id = windowId.lowercased()
        let tokens = id.split { !$0.isLetter && !$0.isNumber }
        for token in tokens {
            if token.hasSuffix("h"), let n = Int64(token.dropLast()), (1...10_000).contains(n) {
                return n
            }
            if token.hasSuffix("d"), let n = Int64(token.dropLast()), (1...10_000).contains(n) {
                return n * 24
            }
        }
        if id.contains("month") { return 720 }
        if id.contains("week") || id.contains("secondary") { return 168 }
        if id.contains("daily") { return 24 }
        return 5
    }

    static func isExpired(_ item: RemoteSubscriptionSnapshotDTO, nowMs: Int64) -> Bool {
        if let resetsAt = item.resetsAtMs, resetsAt > 0 {
            return resetsAt <= nowMs
        }
        guard let observed = item.observedAtMs, observed > 0 else { return false }
        let expiresAt = observed + windowHours(item.windowId) * 3_600_000
        return expiresAt <= nowMs
    }

    private static func tier(_ item: RemoteSubscriptionSnapshotDTO, nowMs: Int64) -> Int {
        if isExpired(item, nowMs: nowMs) {
            return 5
        }
        let exhausted = item.usedPercent >= 99.95
        if let changed = item.changedAtMs, changed > 0 {
            let staleExhausted = exhausted && (nowMs - changed) > recentExhaustionWindowMs
            return staleExhausted ? 2 : 0
        }
        if item.usedPercent > 0 && !exhausted {
            return 1
        }
        return exhausted ? 4 : 3
    }
}

private struct OverviewQuotaGroupRow: View {
    @Environment(\.dynamicTypeSize) private var textSize
    let group: OverviewQuotaGroup
    let now: Date
    let onSelect: (RemoteSubscriptionSnapshotDTO) -> Void

    var body: some View {
        let stacked = textSize >= .xLarge
        let headerLayout = stacked
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 8))
        let lineLayout = stacked
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 0))
            : AnyLayout(HStackLayout(alignment: .top, spacing: 20))
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 8) {
                Circle()
                    .fill(TokenVaneFormatters.providerColor(group.providerId))
                    .frame(width: 8, height: 8)
                    .accessibilityHidden(true)
                headerLayout {
                    Text(group.planName)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if let changedAt = group.lastChangedAtMs {
                        Text(L10n.trFormat(
                            "overview.quotas.changed_relative",
                            default: "%@变动",
                            TokenVaneFormatters.formatRelativeSync(atMs: changedAt, now: now)
                        ))
                        .font(.caption)
                        .monospacedDigit()
                        .foregroundStyle(SemanticColors.textSecondary)
                        .lineLimit(1)
                        .layoutPriority(1)
                    }
                }
            }
            .accessibilityElement(children: .combine)
            ForEach(group.pools) { pool in
                if !pool.name.isEmpty {
                    Text(pool.name)
                        .font(.caption)
                        .foregroundStyle(SemanticColors.textSecondary)
                        .lineLimit(1)
                        .padding(.top, 6)
                }
                ForEach(Array(stride(from: 0, to: pool.windows.count, by: 2)), id: \.self) { start in
                    lineLayout {
                        ForEach(pool.windows[start..<min(start + 2, pool.windows.count)]) { item in
                            Button { onSelect(item) } label: {
                                OverviewQuotaWindow(item: item, now: now)
                            }
                            .buttonStyle(RowButtonStyle())
                        }
                    }
                }
            }
        }
        .padding(.top, 12)
        .padding(.bottom, 4)
    }
}

private struct OverviewQuotaWindow: View {
    @Environment(\.vaneAccentText) private var accentText
    let item: RemoteSubscriptionSnapshotDTO
    let now: Date

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(TokenVaneFormatters.windowTitle(OverviewQuotaRanking.splitLabel(item.windowLabel).window))
                    .font(.caption)
                    .foregroundStyle(SemanticColors.textSecondary)
                    .lineLimit(1)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Text(TokenVaneFormatters.formatRemainingPercent(fromUsed: item.usedPercent, decimals: 1))
                    .font(.subheadline.weight(.semibold))
                    .rollingMetrics(item.usedPercent)
                    .foregroundStyle(TokenVaneFormatters.quotaTextColor(usedPercent: item.usedPercent, normal: accentText))
                    .lineLimit(1)
                    .layoutPriority(1)
            }
            LinearProgressStrip(
                progressPercent: TokenVaneFormatters.remainingPercent(fromUsed: item.usedPercent),
                tint: TokenVaneFormatters.quotaSeverityColor(usedPercent: item.usedPercent)
            )
            .accessibilityHidden(true)
            HStack(spacing: 5) {
                ResetText(resetsAtMs: item.resetsAtMs, now: now)
                if item.isEstimated {
                    Text(verbatim: "·")
                    Text(L10n.tr("quota.estimated", default: "估算"))
                }
            }
            .font(.caption)
            .monospacedDigit()
            .foregroundStyle(SemanticColors.textSecondary)
            .lineLimit(1)
        }
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .contentShape(Rectangle())
    }
}
