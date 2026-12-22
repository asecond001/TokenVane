import SwiftUI
import UIKit

private enum LedgerSortMode: String, CaseIterable, Identifiable {
    case date
    case cost
    case tokens

    var id: String { rawValue }

    var label: String {
        switch self {
        case .date: return L10n.tr("analytics.ledger.sort.date", default: "日期")
        case .cost: return L10n.tr("analytics.ledger.sort.cost", default: "花费")
        case .tokens: return L10n.tr("analytics.ledger.sort.tokens", default: "Tokens")
        }
    }
}

/// Totals for the chosen range, the year at a glance, and the way into the bill.
struct UsageStatsView: View {
    let store: AppStore
    @State private var exportItem: ExportFileItem?
    @State private var showingReceipt = false

    var body: some View {
        let report = store.monthly
        PageScroll(store: store) {
            PageNotices(store: store)
            TimeRangeControlBar(store: store)

            if let report {
                let hasUsage = report.monthTotalTokens > 0 || report.monthTotalRequests > 0
                Group {
                    if hasUsage {
                        VStack(alignment: .leading, spacing: 0) {
                            Text(L10n.tr("analytics.monthly.tokens", default: "Token 合计"))
                                .font(.subheadline)
                                .foregroundStyle(SemanticColors.textSecondary)
                            Headline(value: TokenVaneFormatters.formatCompactTokens(report.monthTotalTokens))
                            Text(L10n.trFormat("stats.cost_requests", default: "约 %@ · %@ 次请求",
                                               store.money(report.apiEquivalentCostMicroUsd),
                                               TokenVaneFormatters.formatExactInt(report.monthTotalRequests)))
                                .font(.subheadline)
                                .monospacedDigit()
                                .foregroundStyle(SemanticColors.textSecondary)
                        }
                    } else {
                        NoUsageView(store: store)
                    }

                    PageSection(L10n.tr("analytics.heatmap.title", default: "年度活跃")) {
                        HeatmapCard(store: store)
                    }

                    // A paid plan nobody used still costs money.
                    if hasUsage || report.roiText != nil || report.feePeriodIsUnknown { bill(report, hasUsage: hasUsage) }
                }
                .faded(unless: store.monthlyIsCurrent, store)
            } else if store.lastErrorMessage == nil {
                ProgressView().frame(maxWidth: .infinity, minHeight: 240)
            }
        }
        .navigationTitle(L10n.tr("stats.title", default: "用量统计"))
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Menu {
                    Button(L10n.tr("analytics.monthly.receipt", default: "用量小票"), systemImage: "doc.text.image") {
                        showingReceipt = true
                    }
                    Button(L10n.tr("analytics.monthly.export_csv", default: "导出 CSV"), systemImage: "tablecells") { export("csv") }
                    Button(L10n.tr("analytics.monthly.export_json", default: "导出 JSON"), systemImage: "curlybraces") { export("json") }
                } label: {
                    Image(systemName: "square.and.arrow.up")
                }
                .disabled(report == nil || !store.monthlyIsCurrent)
                .accessibilityLabel(L10n.tr("stats.share", default: "分享与导出"))
                .accessibilityIdentifier("stats.shareMenu")
            }
        }
        .onAppear { store.selectedAnalyticsSubMode = .monthly }
        .task { await store.ensureAnalyticsSubModeLoaded(.monthly) }
        .sheet(item: $exportItem) { ShareSheetView(url: $0.url) }
        .sheet(isPresented: $showingReceipt) {
            if let report {
                ShareReceiptSheet(
                    report: report,
                    currency: store.currency,
                    usdToCnyRate: store.usdToCnyRate,
                    periodLabel: store.resolvedDateSpanLabel
                )
            }
        }
    }

    private func bill(_ report: MonthlyReportDTO, hasUsage: Bool) -> some View {
        let top = report.providerShares.max { $0.costSharePercent < $1.costSharePercent }
        return CardList {
            if hasUsage {
                PageLink(ValueRow(
                    title: L10n.tr("analytics.shares.title", default: "费用构成"),
                    value: top.map { "\($0.label) \(TokenVaneFormatters.formatPercent($0.costSharePercent, decimals: 0))" } ?? "",
                    quiet: true
                )) { BillSharesView(store: store) }
            }
            PageLink(ValueRow(
                title: L10n.tr("analytics.roi.title", default: "订阅回本"),
                value: report.roiText ?? (report.feePeriodIsUnknown ? "—" : L10n.tr("analytics.roi.unset", default: "未设置")),
                quiet: true
            )) { SubscriptionReturnView(store: store) }
            if hasUsage {
                PageLink(ValueRow(
                    title: L10n.tr("analytics.ledger.title", default: "按日明细"),
                    value: L10n.trFormat("analytics.ledger.days", default: "%lld 天", Int64(report.dailyLedger.count)),
                    quiet: true
                )) { LedgerView(store: store) }
            }
        }
    }

    private func export(_ format: String) {
        Task {
            if let url = await store.generateMonthlyExportFile(format: format) { exportItem = ExportFileItem(url: url) }
        }
    }
}

extension MonthlyReportDTO {
    private static let roiPosixLocale = Locale(identifier: "en_US_POSIX")

    var periodFeeMicroUsd: Int64 { subscriptionPeriodFeeMicroUsd ?? subscriptionMonthlyFeeMicroUsd }

    /// Paid plans, but all history has no usage yet and so no day to count the fee from.
    var feePeriodIsUnknown: Bool {
        (rangeStartMs ?? 1) <= 0 && monthTotalRequests == 0 && monthTotalTokens == 0 && subscriptionMonthlyFeeMicroUsd > 0
    }

    var roiText: String? {
        guard let roi = roiMultiplier, roi.isFinite, periodFeeMicroUsd > 0 else { return nil }
        return String(format: "%.2f×", locale: Self.roiPosixLocale, roi)
    }
}

/// A page below the statistics. The range can change on another tab while it is open.
private struct StatsSubpage<Content: View>: View {
    let store: AppStore
    let title: String
    @ViewBuilder let content: Content

    var body: some View {
        PageScroll(store: store) {
            if let error = store.lastErrorMessage {
                Text(error).font(.footnote).foregroundStyle(SemanticColors.textDanger)
            }
            Group { content }
                .faded(unless: store.monthlyIsCurrent, store)
        }
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
        .task { await store.ensureAnalyticsSubModeLoaded(.monthly) }
    }
}

private struct BillSharesView: View {
    let store: AppStore

    var body: some View {
        let report = store.monthly
        let providers = report?.providerShares ?? []
        let models = report?.modelShares ?? []
        StatsSubpage(store: store, title: L10n.tr("analytics.shares.title", default: "费用构成")) {
            VStack(alignment: .leading, spacing: 0) {
                Text(store.resolvedDateSpanLabel)
                    .font(.subheadline)
                    .foregroundStyle(SemanticColors.textSecondary)
                Headline(value: store.money(report?.apiEquivalentCostMicroUsd ?? 0))
                InlineShareBar(segments: providers.prefix(6).map {
                    ShareBarSegment(id: $0.key, label: $0.label, sharePercent: $0.costSharePercent,
                                    color: TokenVaneFormatters.providerColor($0.key))
                }, height: 10)
                .padding(.top, 18)
                .accessibilityHidden(true)
            }
            shares(L10n.tr("overview.shares.by_provider", default: "服务商"), providers, dots: true)
            shares(L10n.tr("overview.shares.top_models", default: "主要模型"), models, dots: false)
            CardList {
                ValueRow(title: L10n.tr("analytics.monthly.saved", default: "缓存节省"),
                         value: store.money(report?.monthCacheSavedMicroUsd ?? 0))
            }
        }
    }

    @ViewBuilder
    private func shares(_ title: String, _ items: [UsageShareItemDTO], dots: Bool) -> some View {
        if !items.isEmpty {
            PageSection(title) {
                CardList {
                    ForEach(items) { item in
                        ValueRow(
                            title: item.label,
                            detail: "\(TokenVaneFormatters.formatPercent(item.costSharePercent)) · \(TokenVaneFormatters.formatCompactTokens(item.tokens)) Token",
                            value: store.money(item.costMicroUsd),
                            dot: dots ? TokenVaneFormatters.providerColor(item.key) : nil
                        )
                    }
                }
            }
        }
    }
}

private struct SubscriptionReturnView: View {
    let store: AppStore

    var body: some View {
        StatsSubpage(store: store, title: L10n.tr("analytics.roi.title", default: "订阅回本")) {
            if let report = store.monthly, let roi = report.roiText {
                VStack(alignment: .leading, spacing: 0) {
                    Text(store.resolvedDateSpanLabel)
                        .font(.subheadline)
                        .foregroundStyle(SemanticColors.textSecondary)
                    Headline(value: roi)
                    Text(L10n.tr("analytics.roi.explain", default: "同样的用量按 API 计价，相当于订阅费的倍数"))
                        .font(.subheadline)
                        .foregroundStyle(SemanticColors.textSecondary)
                }
                CardList {
                    ValueRow(title: L10n.tr("models.sort.cost", default: "等效费用"),
                             value: store.money(report.apiEquivalentCostMicroUsd))
                    ValueRow(title: L10n.tr("analytics.roi.period_fee", default: "周期订阅费"),
                             value: store.money(report.periodFeeMicroUsd))
                    ValueRow(title: L10n.tr("analytics.roi.net_saved", default: "净节省"),
                             value: store.money(max(0, report.apiEquivalentCostMicroUsd - report.periodFeeMicroUsd)))
                }
            } else if let report = store.monthly, report.feePeriodIsUnknown {
                CardList {
                    ValueRow(title: L10n.tr("analytics.roi.period_fee", default: "周期订阅费"),
                             detail: L10n.tr("analytics.roi.no_start", default: "还没有用量记录，无法确定从哪天算起"),
                             value: "—")
                }
            } else {
                EmptyPage(
                    icon: "creditcard",
                    title: L10n.tr("analytics.roi.empty_title", default: "还没有订阅计划"),
                    message: L10n.tr("analytics.roi.empty", default: "在「订阅」页添加付费计划后，这里会显示回本倍数。")
                ) { EmptyView() }
            }
        }
    }
}

private struct LedgerView: View {
    let store: AppStore
    @State private var sort = LedgerSortMode.date
    @State private var sortedRows: [MonthlyDailyLedgerRowDTO]

    init(store: AppStore) {
        self.store = store
        self._sortedRows = State(initialValue: Self.sorted(store.monthly?.dailyLedger ?? [], by: .date))
    }

    var body: some View {
        let rows = sortedRows
        StatsSubpage(store: store, title: L10n.tr("analytics.ledger.title", default: "按日明细")) {
            Picker(L10n.tr("analytics.ledger.sort", default: "排序"), selection: $sort) {
                ForEach(LedgerSortMode.allCases) { Text($0.label).tag($0) }
            }
            .pickerStyle(.segmented)

            LazyVStack(spacing: 0) {
                if rows.isEmpty {
                    ValueRow(title: L10n.tr("analytics.heatmap.none", default: "没有用量"))
                }
                ForEach(rows) { day in
                    let tokens = TokenVaneFormatters.formatCompactTokens(day.totalTokens)
                    if day.id != rows.first?.id { HairlineDivider() }
                    PageLink(ValueRow(
                        title: DayLabel.text(day.date),
                        value: sort == .cost ? store.money(day.costMicroUsd) : tokens,
                        valueDetail: sort == .cost ? tokens : store.money(day.costMicroUsd)
                    )) { DayDetail(store: store, date: day.date) }
                }
            }
            .modifier(SurfaceCardModifier(padding: EdgeInsets(top: 4, leading: 18, bottom: 4, trailing: 18)))
        }
        .onChange(of: sort) { _, next in
            sortedRows = Self.sorted(store.monthly?.dailyLedger ?? [], by: next)
        }
        .onChange(of: store.monthlyDataRevision) { _, _ in
            sortedRows = Self.sorted(store.monthly?.dailyLedger ?? [], by: sort)
        }
    }

    private static func sorted(_ rows: [MonthlyDailyLedgerRowDTO], by mode: LedgerSortMode) -> [MonthlyDailyLedgerRowDTO] {
        switch mode {
        case .date: return rows.sorted { $0.date > $1.date }
        case .cost: return rows.sorted { $0.costMicroUsd > $1.costMicroUsd }
        case .tokens: return rows.sorted { $0.totalTokens > $1.totalTokens }
        }
    }
}

private struct DayDetail: View {
    let store: AppStore
    let date: String

    var body: some View {
        StatsSubpage(store: store, title: DayLabel.text(date)) {
            if let day = store.monthly?.dailyLedger.first(where: { $0.date == date }) {
                sections(day)
            } else {
                NoUsageView(store: store)
            }
        }
    }

    @ViewBuilder
    private func sections(_ day: MonthlyDailyLedgerRowDTO) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(verbatim: "Token")
                .font(.subheadline)
                .foregroundStyle(SemanticColors.textSecondary)
            Headline(value: TokenVaneFormatters.formatCompactTokens(day.totalTokens))
        }
        CardList {
            ValueRow(title: L10n.tr("models.sort.cost", default: "等效费用"), value: store.money(day.costMicroUsd))
            ValueRow(title: L10n.tr("analytics.monthly.saved", default: "缓存节省"), value: store.money(day.cacheSavedMicroUsd))
            ValueRow(title: L10n.tr("overview.metric.requests", default: "请求数"), value: TokenVaneFormatters.formatExactInt(day.requests))
            if let model = day.topModel, !model.isEmpty {
                ValueRow(title: L10n.tr("stats.top_model", default: "主要模型"), value: model)
            }
        }
        PageSection(L10n.tr("stats.token_types", default: "Token 构成")) {
            TokenTypeList(input: day.inputTokens, output: day.outputTokens, reasoning: day.reasoningTokens,
                          cacheRead: day.cacheReadTokens, cacheWrite: day.cacheWriteTokens)
        }
    }
}

struct TokenTypeList: View {
    let input: Int64
    let output: Int64
    let reasoning: Int64
    let cacheRead: Int64
    let cacheWrite: Int64

    var body: some View {
        CardList {
            row(L10n.tr("tokens.input", default: "输入"), input)
            row(L10n.tr("tokens.output", default: "输出"), output)
            if reasoning > 0 { row(L10n.tr("tokens.reasoning", default: "推理"), reasoning) }
            row(L10n.tr("tokens.cache_read", default: "缓存读取"), cacheRead)
            row(L10n.tr("tokens.cache_write", default: "缓存写入"), cacheWrite)
        }
    }

    private func row(_ title: String, _ value: Int64) -> ValueRow {
        ValueRow(title: title, value: TokenVaneFormatters.formatCompactTokens(value))
    }
}

private struct ExportFileItem: Identifiable {
    let id = UUID()
    let url: URL
}

private struct ShareSheetView: UIViewControllerRepresentable {
    let url: URL

    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: [url], applicationActivities: nil)
    }

    func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}
