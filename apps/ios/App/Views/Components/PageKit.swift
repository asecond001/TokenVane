import SwiftUI

// Shared building blocks of every page: one readable column, generous spacing, and rows that carry one value.

struct PageBackdrop: ViewModifier {
    let store: AppStore

    func body(content: Content) -> some View {
        content.background {
            WorkspaceBackdrop(appearance: store.appearance, tab: store.selectedTab, accent: store.themeAccentColor)
        }
    }
}

extension View {
    func pageBackdrop(_ store: AppStore) -> some View { modifier(PageBackdrop(store: store)) }
}

struct PageScroll<Content: View>: View {
    let store: AppStore
    @ViewBuilder let content: Content

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 30) { content }
                .frame(maxWidth: 760, alignment: .leading)
                .padding(.horizontal, 20)
                .padding(.top, 8)
                .padding(.bottom, 36)
                .frame(maxWidth: .infinity)
        }
        .refreshable { await store.triggerManualSync() }
        .pageBackdrop(store)
    }
}

/// Gives lists and forms the same column as `PageScroll`.
private struct ListColumn: ViewModifier {
    @Environment(\.horizontalSizeClass) private var sizeClass
    @State private var width: CGFloat = 0

    func body(content: Content) -> some View {
        Group {
            if sizeClass == .regular {
                // The sidebar covers part of a list, so keep the system margins and only narrow the safe area.
                content.safeAreaPadding(.horizontal, max(0, (width - 800) / 2))
            } else {
                content.contentMargins(.horizontal, 20, for: .scrollContent)
            }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
    }
}

extension View {
    func listColumn() -> some View { modifier(ListColumn()) }
}

struct PageSection<Trailing: View, Content: View>: View {
    let title: String
    @ViewBuilder let trailing: Trailing
    @ViewBuilder let content: Content

    init(_ title: String, @ViewBuilder trailing: () -> Trailing, @ViewBuilder content: () -> Content) {
        self.title = title
        self.trailing = trailing()
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .firstTextBaseline) {
                Text(title)
                    .font(.title3.weight(.semibold))
                    .accessibilityAddTraits(.isHeader)
                Spacer(minLength: 12)
                trailing
            }
            content
        }
    }
}

extension PageSection where Trailing == EmptyView {
    init(_ title: String, @ViewBuilder content: () -> Content) {
        self.init(title, trailing: { EmptyView() }, content: content)
    }
}

/// A card whose direct children become rows separated by hairlines.
struct CardList<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        Group(subviews: content) { rows in
            VStack(spacing: 0) {
                ForEach(rows) { row in
                    if row.id != rows.first?.id { HairlineDivider() }
                    row
                }
            }
        }
        .modifier(SurfaceCardModifier(padding: EdgeInsets(top: 4, leading: 18, bottom: 4, trailing: 18)))
    }
}

/// Title on the left, one value on the right; stacked once the text gets large.
struct ValueRow: View {
    @Environment(\.dynamicTypeSize) private var textSize
    let title: String
    var detail: String?
    var detailColor = SemanticColors.textSecondary
    var value = ""
    var valueDetail: String?
    var valueColor = Color.primary
    var quiet = false
    var dot: Color?
    var icon: String?
    var chevron = false

    var body: some View {
        let stacked = textSize >= .xxxLarge
        let layout = stacked
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4))
            : AnyLayout(HStackLayout(spacing: 12))
        HStack(spacing: 12) {
            if let dot {
                Circle().fill(dot).frame(width: 9, height: 9).accessibilityHidden(true)
            }
            if let icon {
                Image(systemName: icon)
                    .foregroundStyle(.tint)
                    .frame(width: 26)
                    .accessibilityHidden(true)
            }
            layout {
                VStack(alignment: .leading, spacing: 3) {
                    Text(title)
                        .foregroundStyle(.primary)
                        .lineLimit(2)
                    if let detail, !detail.isEmpty {
                        Text(detail)
                            .font(.footnote)
                            .foregroundStyle(detailColor)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                if !value.isEmpty || valueDetail != nil {
                    VStack(alignment: stacked ? .leading : .trailing, spacing: 3) {
                        if !value.isEmpty {
                            Text(value)
                                .font(quiet ? .subheadline : .body.weight(.semibold))
                                .foregroundStyle(quiet ? SemanticColors.textSecondary : valueColor)
                                .rollingMetrics(value)
                                .multilineTextAlignment(stacked ? .leading : .trailing)
                        }
                        if let valueDetail {
                            Text(valueDetail)
                                .font(.footnote)
                                .foregroundStyle(SemanticColors.textSecondary)
                        }
                    }
                    .layoutPriority(1)
                }
            }
            if chevron { RowChevron() }
        }
        .padding(.vertical, 10)
        .frame(minHeight: 56)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

struct RowChevron: View {
    var body: some View {
        Image(systemName: "chevron.right")
            .font(.footnote.weight(.semibold))
            .foregroundStyle(.tertiary)
            .accessibilityHidden(true)
    }
}

struct RowButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .contentShape(Rectangle())
            .opacity(configuration.isPressed ? 0.5 : 1)
    }
}

/// A `ValueRow` that opens another page.
struct PageLink<Destination: View>: View {
    let row: ValueRow
    @ViewBuilder let destination: () -> Destination

    init(_ row: ValueRow, @ViewBuilder destination: @escaping () -> Destination) {
        var linked = row
        linked.chevron = true
        self.row = linked
        self.destination = destination
    }

    var body: some View {
        NavigationLink(destination: destination) { row }
            .buttonStyle(RowButtonStyle())
    }
}

/// Small accent-colored action with a full-size touch area.
struct TextLinkLabel: View {
    @Environment(\.vaneAccentText) private var accentText
    let title: String
    var chevron = false

    var body: some View {
        HStack(spacing: 4) {
            Text(title)
            if chevron { Image(systemName: "chevron.right").font(.footnote.weight(.semibold)) }
        }
        .font(.subheadline.weight(.medium))
        .foregroundStyle(accentText)
        .padding(.vertical, 12)
        .padding(.horizontal, 10)
        .contentShape(Rectangle())
        .padding(.vertical, -12)
        .padding(.horizontal, -10)
    }
}

struct FilledButtonLabel: View {
    @Environment(\.vaneAccentFill) private var fill
    @Environment(\.vaneAccentForeground) private var foreground
    let title: String
    var icon: String?
    var wide = false

    var body: some View {
        HStack(spacing: 8) {
            if let icon { Image(systemName: icon) }
            Text(title)
        }
        .font(.body.weight(.semibold))
        .foregroundStyle(foreground)
        .padding(.horizontal, 24)
        .frame(maxWidth: wide ? .infinity : nil, minHeight: 50)
        .background(fill, in: Capsule(style: .continuous))
    }
}

/// The one number a page leads with.
struct Headline: View {
    let value: String
    var large = false
    @ScaledMetric(relativeTo: .largeTitle) private var scale: CGFloat = 1

    var body: some View {
        Text(value)
            .font(.system(size: (large ? 56 : 44) * min(scale, 1.5), weight: .bold))
            .tracking(large ? -1.6 : -1.1)
            .rollingMetrics(value)
            .lineLimit(1)
            .minimumScaleFactor(0.5)
    }
}

/// "↑ 12.4% vs yesterday"; nothing when there is no earlier period to compare with.
struct ChangeText: View {
    private static let posixLocale = Locale(identifier: "en_US_POSIX")
    let percent: Double?
    let reference: String

    var body: some View {
        if let percent, percent.isFinite {
            let arrow = percent > 0 ? "↑ " : percent < 0 ? "↓ " : ""
            let amount = String(format: "%.1f%%", locale: Self.posixLocale, abs(percent))
            Text("\(Text(arrow + amount).fontWeight(.semibold).foregroundStyle(.primary)) \(reference)")
                .monospacedDigit()
                .accessibilityLabel(percent == 0
                    ? L10n.trFormat("change.flat_a11y", default: "%@，没有变化", reference)
                    : percent < 0
                    ? L10n.trFormat("change.down_a11y", default: "%@，下降 %@", reference, amount)
                    : L10n.trFormat("change.up_a11y", default: "%@，上升 %@", reference, amount))
        }
    }
}

extension RemoteSubscriptionSnapshotDTO {
    var isEstimated: Bool { TokenVaneFormatters.isEstimatedQuota(source: source) }
}

extension TokenVaneFormatters {
    static func isEstimatedQuota(source: String) -> Bool {
        !["official_header", "official_api", "official_cli", "official_log_snapshot"].contains(source)
    }

    /// Window names with room to spell out the unit: "5h" becomes "5 小时".
    static func windowTitle(_ raw: String) -> String {
        let label = formatWindowLabel(raw)
        guard let unit = label.last, unit == "h" || unit == "H" || unit == "d" || unit == "D" else {
            return label
        }
        let prefix = label.dropLast().trimmingCharacters(in: .whitespaces)
        guard !prefix.isEmpty,
              prefix.unicodeScalars.allSatisfy({ ("0"..."9").contains($0) }),
              let count = Int64(prefix) else {
            return label
        }
        return (unit == "h" || unit == "H")
            ? L10n.trFormat("quota.window.hours", default: "%lld 小时", count)
            : L10n.trFormat("quota.window.days", default: "%lld 天", count)
    }

    /// Severity for text; the bar next to it keeps the brighter fill.
    static func quotaTextColor(usedPercent: Double, normal: Color) -> Color {
        if usedPercent >= 95 { return SemanticColors.textDanger }
        if usedPercent >= 80 { return SemanticColors.textWarning }
        return normal
    }
}

/// "3 小时后重置", refreshed by the minute: calmer in a list than a ticking clock.
struct ResetText: View {
    let resetsAtMs: Int64?
    var now: Date? = nil

    var body: some View {
        if let now {
            content(at: now)
        } else {
            TimelineView(.everyMinute) { timeline in
                content(at: timeline.date)
            }
        }
    }

    @ViewBuilder
    private func content(at date: Date) -> some View {
        if let resetsAtMs, resetsAtMs > 0 {
            let target = Date(timeIntervalSince1970: Double(resetsAtMs) / 1000)
            if target.timeIntervalSince(date) < 60 {
                Text(L10n.tr("quota.resetting_soon", default: "即将重置"))
            } else {
                Text(L10n.trFormat("quota.resets_relative", default: "%@重置",
                                   Self.formatter.localizedString(for: target, relativeTo: date)))
            }
        } else {
            Text(L10n.tr("quota.new_cycle", default: "新周期"))
        }
    }

    private static let formatter = RelativeDateTimeFormatter()
}

struct QuotaMeter: View {
    @Environment(\.vaneAccentText) private var accentText
    @Environment(\.dynamicTypeSize) private var textSize
    let title: String
    let usedPercent: Double
    let resetsAtMs: Int64?
    let estimated: Bool
    var window: String?
    var tracked = false
    var chevron = false

    var body: some View {
        let layout = textSize >= .xxxLarge
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 12))
        VStack(alignment: .leading, spacing: 11) {
            HStack(spacing: 10) {
                layout {
                    Text(title)
                        .lineLimit(2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(TokenVaneFormatters.formatRemainingPercent(fromUsed: usedPercent, decimals: 1))
                        .fontWeight(.semibold)
                        .rollingMetrics(usedPercent)
                        .foregroundStyle(TokenVaneFormatters.quotaTextColor(usedPercent: usedPercent, normal: accentText))
                }
                if chevron { RowChevron() }
            }
            LinearProgressStrip(
                progressPercent: TokenVaneFormatters.remainingPercent(fromUsed: usedPercent),
                tint: TokenVaneFormatters.quotaSeverityColor(usedPercent: usedPercent)
            )
            .accessibilityHidden(true)
            HStack(spacing: 6) {
                if let window {
                    Text(window)
                    Text(verbatim: "·")
                }
                ResetText(resetsAtMs: resetsAtMs)
                if estimated {
                    Text(verbatim: "·")
                    Text(L10n.tr("quota.estimated", default: "估算"))
                }
                if tracked {
                    Text(verbatim: "·")
                    Text(L10n.tr("quota.pinned_badge", default: "追踪中"))
                        .foregroundStyle(SemanticColors.textLive)
                }
            }
            .font(.footnote)
            .monospacedDigit()
            .foregroundStyle(SemanticColors.textSecondary)
        }
        .padding(.vertical, 16)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

struct EmptyPage<Action: View>: View {
    let icon: String
    let title: String
    let message: String
    @ViewBuilder let action: Action

    var body: some View {
        VStack(spacing: 14) {
            Image(systemName: icon)
                .font(.system(size: 40, weight: .light))
                .foregroundStyle(.tint)
                .accessibilityHidden(true)
            Text(title)
                .font(.title2.weight(.semibold))
            Text(message)
                .font(.subheadline)
                .foregroundStyle(SemanticColors.textSecondary)
                .frame(maxWidth: 320)
            action
                .padding(.top, 8)
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: .infinity)
        .padding(.vertical, 72)
    }
}

/// Shown where a range has no usage. A forgotten filter is the usual reason, so offer to clear it.
struct NoUsageView: View {
    let store: AppStore

    var body: some View {
        if let scope = store.scopeSummary() {
            EmptyPage(
                icon: "line.3.horizontal.decrease.circle",
                title: L10n.tr("empty.range.title", default: "这个范围没有用量"),
                message: L10n.trFormat("empty.range.scope", default: "当前只看 %@ 的数据。", scope)
            ) {
                Button { Task { await store.clearScope() } } label: {
                    FilledButtonLabel(title: L10n.tr("filter.clear", default: "清除筛选"))
                }
                .buttonStyle(LiquidPressButtonStyle())
            }
        } else {
            EmptyPage(
                icon: "chart.bar",
                title: L10n.tr("empty.range.title", default: "这个范围没有用量"),
                message: L10n.tr("empty.range.message", default: "换一个时间范围，或等待电脑同步新的记录。")
            ) { EmptyView() }
        }
    }
}

extension AppStore {
    /// "Codex · MacBook-Pro", or nil when nothing is filtered. Quotas belong to devices only.
    func scopeSummary(includingProvider: Bool = true) -> String? {
        var parts: [String] = []
        if includingProvider, let selectedProviderId {
            parts.append(TokenVaneFormatters.providerDisplayName(selectedProviderId))
        }
        if let selectedDeviceId {
            parts.append(bootstrap?.syncedDevices.first { $0.deviceId == selectedDeviceId }?.deviceName ?? selectedDeviceId)
        }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    /// When the shown numbers were last known to be current, with the date so yesterday's data is not taken for today's.
    var dataAsOf: String? {
        guard let at = bootstrap?.syncConfig.lastSyncAtMs, at > 0 else { return nil }
        return TokenVaneFormatters.formatBucketTimestamp(at, isDateOnly: false)
    }

    /// No sync since midnight: a zero for today would claim something the phone does not know.
    var todayIsUnknown: Bool {
        if overviewIsFromEarlierDay { return true }
        guard (overview?.todayTokens ?? 0) == 0 else { return false }
        if bootstrap?.syncedDevices.isEmpty ?? true { return true }
        guard connectionState != .live, let at = bootstrap?.syncConfig.lastSyncAtMs, at > 0 else { return false }
        return Date(timeIntervalSince1970: Double(at) / 1000) < Calendar.current.startOfDay(for: Date())
    }
}

extension AppStore {
    /// A figure for today, or a dash while the phone cannot know it.
    func today(_ amount: Int64, _ text: String) -> String {
        todayIsUnknown && (amount == 0 || overviewIsFromEarlierDay) ? "—" : text
    }

    var todayUnknownReason: String {
        bootstrap?.syncedDevices.isEmpty ?? true
            ? L10n.tr("overview.waiting_first", default: "等待电脑上传第一批数据")
            : L10n.tr("overview.waiting_today", default: "今天还没有同步过")
    }
}

extension View {
    /// Fades numbers that belong to the previous range or filter until the new ones arrive, and hides them if
    /// those cannot be loaded, so they are never read under the wrong heading.
    func faded(unless isCurrent: Bool, _ store: AppStore) -> some View {
        opacity(isCurrent ? 1 : store.lastErrorMessage == nil ? 0.35 : 0)
            .allowsHitTesting(isCurrent)
            .accessibilityHidden(!isCurrent)
            .animation(.easeOut(duration: 0.15), value: isCurrent)
    }
}

/// Everything a page has to admit before its numbers: sync trouble, errors, and an active filter.
struct PageNotices: View {
    @Environment(\.vaneAccentText) private var accentText
    let store: AppStore
    var includesProvider = true
    var showsHealthySync = false

    var body: some View {
        let scope = store.scopeSummary(includingProvider: includesProvider)
        let status = syncStatus
        if status != nil || scope != nil || store.lastErrorMessage != nil {
            VStack(alignment: .leading, spacing: 10) {
                if let status {
                    Text(status.text)
                        .font(.subheadline)
                        .monospacedDigit()
                        .foregroundStyle(status.color)
                        .accessibilityIdentifier("page.syncStatus")
                }
                if let error = store.lastErrorMessage {
                    Text(error)
                        .font(.footnote)
                        .foregroundStyle(SemanticColors.textDanger)
                        .textSelection(.enabled)
                }
                if let scope {
                    Button {
                        Task {
                            if includesProvider { await store.clearScope() } else { await store.selectDevice(nil) }
                        }
                    } label: {
                        HStack(spacing: 8) {
                            Text(scope).lineLimit(1)
                            Image(systemName: "xmark").font(.footnote.weight(.semibold))
                        }
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(accentText)
                        .padding(.horizontal, 16)
                        .frame(minHeight: 44)
                        .liquidGlassControl()
                    }
                    .buttonStyle(LiquidPressButtonStyle())
                    .accessibilityLabel(L10n.trFormat("filter.clear_a11y", default: "正在筛选 %@，点按清除", scope))
                    .accessibilityIdentifier("global.clearFilter")
                }
            }
        }
    }

    private var syncStatus: (text: String, color: Color)? {
        let today = Date().formatted(.dateTime.month().day().weekday(.wide))
        switch store.connectionState {
        case .live:
            guard showsHealthySync else { return nil }
            guard let at = store.bootstrap?.syncConfig.lastSyncAtMs, at > 0 else { return (today, SemanticColors.textSecondary) }
            let synced = TokenVaneFormatters.formatRelativeSync(atMs: at)
            return (L10n.trFormat("status.healthy", default: "%@ · %@同步", today, synced), SemanticColors.textSecondary)
        case .syncing:
            guard showsHealthySync else { return nil }
            return (L10n.trFormat("status.syncing", default: "%@ · 正在同步…", today), SemanticColors.textSecondary)
        case .offline, .error:
            guard store.syncConfigConfigured || store.dataAsOf != nil else { return nil }
            var isError = false
            if case .error = store.connectionState { isError = true }
            let state = isError
                ? L10n.tr("status.error", default: "同步异常")
                : L10n.tr("status.offline", default: "离线")
            let text = store.dataAsOf.map { L10n.trFormat("status.as_of", default: "%@ · 数据截至 %@", state, $0) } ?? state
            return (text, SemanticColors.textWarning)
        }
    }
}

/// Adds the filter button and its sheet to a root page.
struct ScopeFilterButton: ViewModifier {
    let store: AppStore
    let showsProviders: Bool
    @State private var presented = false

    func body(content: Content) -> some View {
        let active = store.scopeSummary(includingProvider: showsProviders) != nil
        content
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button { presented = true } label: {
                        Image(systemName: active ? "line.3.horizontal.decrease.circle.fill" : "line.3.horizontal.decrease")
                    }
                    .accessibilityLabel(L10n.tr("filter.button", default: "筛选"))
                    .accessibilityIdentifier("global.filterPill")
                }
            }
            .sheet(isPresented: $presented) {
                GlobalFilterSheet(store: store, showProviderFilter: showsProviders)
            }
    }
}

extension View {
    func scopeFilter(_ store: AppStore, showsProviders: Bool = true) -> some View {
        modifier(ScopeFilterButton(store: store, showsProviders: showsProviders))
    }
}
