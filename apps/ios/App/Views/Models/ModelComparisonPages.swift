import Charts
import SwiftUI

private extension View {
    func subpage(_ title: String) -> some View {
        navigationTitle(title).navigationBarTitleDisplayMode(.inline)
    }
}

/// A page that compares models over the chosen range.
private struct ModelsSubpage<Content: View>: View {
    let store: AppStore
    let title: String
    var showsRange = true
    @ViewBuilder let content: Content

    var body: some View {
        PageScroll(store: store) {
            if showsRange { TimeRangeControlBar(store: store) }
            if let error = store.lastErrorMessage {
                Text(error).font(.footnote).foregroundStyle(SemanticColors.textDanger)
            }
            Group { content }
                .faded(unless: store.modelsAreCurrent, store)
        }
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
        .task { await store.ensureModelsLoaded() }
    }
}

/// A model row that opens the model's own page.
private struct ModelLink: View {
    let store: AppStore
    let modelId: String
    let providerId: String
    let value: String

    var body: some View {
        PageLink(ValueRow(
            title: modelId,
            detail: TokenVaneFormatters.providerDisplayName(providerId),
            value: value,
            dot: TokenVaneFormatters.providerColor(providerId)
        )) {
            ModelDetailView(store: store, modelKey: "\(providerId)::\(modelId)", modelId: modelId, providerId: providerId)
        }
    }
}

// MARK: - Speed

private struct SpeedBarPoint: Identifiable {
    /// Provider and model: two providers can offer a model of the same name.
    let modelKey: String
    let metric: String
    let value: Double

    var id: String { "\(modelKey)::\(metric)" }
}

struct ModelSpeedView: View {
    let store: AppStore

    var body: some View {
        let models = store.speedReport?.models ?? []
        let snappiest = store.modelComparison.filter { $0.avgTtftMs != nil }.min { ($0.avgTtftMs ?? 0) < ($1.avgTtftMs ?? 0) }
        let fastest = models.max { $0.meanTps < $1.meanTps }
        ModelsSubpage(store: store, title: L10n.tr("models.subtab.speed", default: "速度")) {
            if models.isEmpty {
                EmptyPage(
                    icon: "speedometer",
                    title: L10n.tr("models.speed.empty_title", default: "还没有速度数据"),
                    message: L10n.tr("models.speed.empty", default: "需要更多流式生成的记录才能计算速度。")
                ) { EmptyView() }
            } else {
                CardList {
                    if let fastest {
                        ValueRow(title: L10n.tr("models.highlight.fastest", default: "生成最快"), detail: fastest.modelId,
                                 value: TokenVaneFormatters.formatTps(fastest.meanTps))
                    }
                    if let snappiest, let latency = snappiest.avgTtftMs {
                        ValueRow(title: L10n.tr("models.highlight.snappiest", default: "首字最快"), detail: snappiest.modelId,
                                 value: TokenVaneFormatters.formatDurationMs(latency))
                    }
                }
                PageSection(L10n.tr("models.speed.chart_title", default: "平均与 P95（tok/s）")) {
                    chart(Array(models.sorted { $0.meanTps > $1.meanTps }.prefix(6)))
                    if store.speedReport?.fromHourlyRollups == true {
                        Text(L10n.tr("models.rollups_badge", default: "这段时间按小时汇总统计"))
                            .font(.footnote)
                            .foregroundStyle(SemanticColors.textSecondary)
                    }
                }
                PageSection(L10n.tr("models.sort.tps", default: "平均速率")) {
                    CardList {
                        ForEach(models.sorted { $0.meanTps > $1.meanTps }) { item in
                            ModelLink(store: store, modelId: item.modelId, providerId: item.providerId,
                                      value: TokenVaneFormatters.formatTps(item.meanTps))
                        }
                    }
                }
            }
        }
    }

    private func chart(_ models: [ModelSpeedStatsDTO]) -> some View {
        let mean = L10n.tr("models.speed.mean", default: "平均")
        func key(_ model: ModelSpeedStatsDTO) -> String { "\(model.providerId)::\(model.modelId)" }
        let points = models.flatMap { model in
            [SpeedBarPoint(modelKey: key(model), metric: mean, value: model.meanTps),
             SpeedBarPoint(modelKey: key(model), metric: "P95", value: model.p95Tps)]
        }
        let labels = Dictionary(models.map { model in
            let shared = models.filter { $0.modelId == model.modelId }.count > 1
            return (key(model), shared
                ? "\(model.modelId) · \(TokenVaneFormatters.providerDisplayName(model.providerId))" : model.modelId)
        }, uniquingKeysWith: { first, _ in first })
        return Chart(points) { point in
            BarMark(
                x: .value(L10n.tr("models.sort.tps", default: "平均速率"), point.value),
                y: .value(L10n.tr("dim.model", default: "模型"), point.modelKey),
                height: .fixed(9)
            )
            .cornerRadius(3)
            .foregroundStyle(by: .value(L10n.tr("usage.metric", default: "指标"), point.metric))
            .position(by: .value(L10n.tr("usage.metric", default: "指标"), point.metric))
        }
        .chartForegroundStyleScale(domain: [mean, "P95"], range: [store.themeAccentColor, Color.secondary.opacity(0.55)])
        .chartLegend(position: .bottom, alignment: .leading, spacing: 14)
        .chartXAxis {
            AxisMarks(values: .automatic(desiredCount: 4)) { _ in
                AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5)).foregroundStyle(SemanticColors.hairline)
                AxisValueLabel().font(.caption)
            }
        }
        .chartYAxis {
            AxisMarks { value in
                AxisValueLabel {
                    if let key = value.as(String.self) { Text(labels[key] ?? key).font(.caption) }
                }
            }
        }
        .frame(height: CGFloat(models.count) * 48 + 64)
    }
}

// MARK: - Cost

struct ModelCostView: View {
    let store: AppStore

    var body: some View {
        let report = store.modelsReport
        let rows = (report?.rows ?? []).sorted { $0.estimatedCostMicroUsd > $1.estimatedCostMicroUsd }
        let allocations = report?.subscriptionAllocations ?? []
        let cheapest = store.modelComparison.filter { ($0.costPerMMicroUsd ?? 0) > 0 }
            .min { ($0.costPerMMicroUsd ?? 0) < ($1.costPerMMicroUsd ?? 0) }
        ModelsSubpage(store: store, title: L10n.tr("models.subtab.cost", default: "费用")) {
            if rows.isEmpty {
                NoUsageView(store: store)
            } else {
                VStack(alignment: .leading, spacing: 0) {
                    Text(L10n.tr("models.cost.total", default: "等效费用合计"))
                        .font(.subheadline)
                        .foregroundStyle(SemanticColors.textSecondary)
                    Headline(value: store.money(report?.totalCostMicroUsd ?? 0))
                }
                CardList {
                    ValueRow(title: L10n.tr("models.cost.saved", default: "缓存节省"), value: store.money(report?.totalCacheSavedMicroUsd ?? 0))
                    if let cheapest, let price = cheapest.costPerMMicroUsd {
                        ValueRow(title: L10n.tr("models.highlight.cheapest", default: "每百万 Token 均价最低"),
                                 detail: "\(cheapest.modelId) · \(PriceBasis.actual.label)",
                                 value: store.price(price, basis: .actual))
                    }
                }
                if !allocations.isEmpty {
                    PageSection(L10n.tr("models.cost.subscription_allocations", default: "订阅分摊")) {
                        CardList {
                            ForEach(allocations) { item in
                                ValueRow(title: TokenVaneFormatters.providerDisplayName(item.providerId),
                                         detail: item.planNames.joined(separator: " + "),
                                         value: store.money(item.periodFeeMicroUsd),
                                         dot: TokenVaneFormatters.providerColor(item.providerId))
                            }
                        }
                    }
                }
                PageSection(L10n.tr("models.cost.by_model", default: "按模型")) {
                    CardList {
                        ForEach(rows) { row in
                            ModelLink(store: store, modelId: row.modelId, providerId: row.providerId,
                                      value: store.money(row.estimatedCostMicroUsd))
                        }
                    }
                }
            }
        }
    }
}

// MARK: - Providers

struct ProviderComparisonView: View {
    let store: AppStore
    @State private var sortKey = ComparisonSortKey.totalTokens
    @State private var sortDescending = true

    var body: some View {
        let rows = ModelComparisonBuilder.sortComparisonRows(
            store.providerComparison,
            key: sortKey,
            descending: sortDescending
        )
        ModelsSubpage(store: store, title: L10n.tr("models.providers.title", default: "服务商表现")) {
            if rows.isEmpty {
                NoUsageView(store: store)
            } else {
                VStack(alignment: .leading, spacing: 12) {
                    RankingTitle(sortKey: sortKey, descending: sortDescending)
                        .accessibilityIdentifier("models.providerRankingTitle")
                    CardList {
                        ForEach(rows) { row in
                            PageLink(ValueRow(
                                title: TokenVaneFormatters.providerDisplayName(row.providerId),
                                detail: detail(row),
                                value: store.metricText(row, for: sortKey, basis: .actual),
                                valueDetail: sortKey == .totalTokens
                                    ? TokenVaneFormatters.formatPercent(row.tokenShare * 100)
                                    : "\(TokenVaneFormatters.formatCompactTokens(row.totalTokens)) Token",
                                dot: TokenVaneFormatters.providerColor(row.providerId)
                            )) { ProviderComparisonDetail(store: store, providerId: row.providerId) }
                        }
                    }
                }
            }
        }
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                ComparisonSortMenu(sortKey: $sortKey, descending: $sortDescending)
                    .accessibilityIdentifier("models.providerSortMenu")
            }
        }
    }
}

private extension ProviderComparisonView {
    func detail(_ row: ProviderComparisonRow) -> String {
        let count = L10n.trFormat("models.providers.count", default: "%lld 个模型", Int64(row.modelCount))
        guard sortKey == .costPerMMicroUsd, row.pricePartial else { return count }
        return "\(count) · \(L10n.tr("models.price.partial_hint", default: "不含没有单价的模型"))"
    }
}

private extension AppStore {
    var providerComparison: [ProviderComparisonRow] {
        cachedProviderComparison
    }
}

private struct ProviderComparisonDetail: View {
    let store: AppStore
    let providerId: String

    var body: some View {
        ModelsSubpage(store: store, title: TokenVaneFormatters.providerDisplayName(providerId), showsRange: false) {
            if let current = store.providerComparison.first(where: { $0.providerId == providerId }) {
                sections(current)
            } else {
                NoUsageView(store: store)
            }
        }
    }

    @ViewBuilder
    private func sections(_ current: ProviderComparisonRow) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Token · \(store.timeRange.title)")
                .font(.subheadline)
                .foregroundStyle(SemanticColors.textSecondary)
            Headline(value: TokenVaneFormatters.formatCompactTokens(current.totalTokens))
        }
        CardList {
            ValueRow(title: L10n.tr("models.sort.cost", default: "等效费用"), value: store.money(current.costMicroUsd))
            ValueRow(title: L10n.tr("models.cost.saved", default: "缓存节省"), value: store.money(current.cacheSavedMicroUsd))
            ValueRow(title: L10n.tr("overview.metric.requests", default: "请求数"), value: TokenVaneFormatters.formatExactInt(current.requests))
            ValueRow(title: L10n.tr("models.sort.cache", default: "缓存命中"),
                     value: current.cacheHitRatio.map { TokenVaneFormatters.formatPercent($0 * 100) } ?? "—")
        }
        PageSection(L10n.tr("models.subtab.speed", default: "速度")) {
            CardList {
                ValueRow(title: L10n.tr("models.sort.tps", default: "平均速率"), value: TokenVaneFormatters.formatTps(current.meanTps))
                ValueRow(title: L10n.tr("models.sort.p95", default: "P95 速率"), value: TokenVaneFormatters.formatTps(current.p95Tps))
                ValueRow(title: L10n.tr("models.sort.ttft", default: "首字延迟"),
                         value: current.avgTtftMs.map { TokenVaneFormatters.formatDurationMs($0) } ?? "—")
            }
        }
    }
}

// MARK: - Price catalog

struct PricingCatalogView: View {
    private static let posixLocale = Locale(identifier: "en_US_POSIX")
    let store: AppStore
    @State private var query = ""
    @State private var draft: PricingOverrideDraft?
    @State private var filteredEntries: [ModelPricingEntryDTO]

    init(store: AppStore) {
        self.store = store
        self._filteredEntries = State(initialValue: Self.filterEntries(store.modelsReport?.catalog ?? [], query: ""))
    }

    var body: some View {
        let all = store.modelsReport?.catalog ?? []
        let entries = filteredEntries
        PageScroll(store: store) {
            if let updatedAt = store.bootstrap?.preferences.lastPricingSyncAtMs, updatedAt > 0 {
                Text(L10n.trFormat("models.catalog.meta", default: "共 %lld 条 · %@更新", Int64(all.count),
                                   TokenVaneFormatters.formatRelativeSync(atMs: updatedAt)))
                    .font(.subheadline)
                    .foregroundStyle(SemanticColors.textSecondary)
            }

            Text(L10n.tr("models.catalog.unit", default: "单价为美元 / 百万 Token，点一项可以自定义"))
                .font(.footnote)
                .foregroundStyle(SemanticColors.textSecondary)

            LazyVStack(spacing: 0) {
                if entries.isEmpty {
                    ValueRow(title: L10n.tr("models.catalog.empty", default: "没有匹配的单价"),
                             detail: L10n.tr("models.catalog.empty_hint", default: "换个关键词，或添加自定义单价。"))
                }
                ForEach(entries) { entry in
                    if entry.id != entries.first?.id { HairlineDivider() }
                    Button { draft = PricingOverrideDraft.from(entry: entry) } label: {
                        ValueRow(
                            title: entry.modelPattern,
                            detail: entry.isUserOverride
                                ? "\(TokenVaneFormatters.providerDisplayName(entry.providerId)) · \(L10n.tr("models.catalog.custom", default: "自定义"))"
                                : TokenVaneFormatters.providerDisplayName(entry.providerId),
                            value: "\(usd(entry.inputPerMMicroUsd)) / \(usd(entry.outputPerMMicroUsd))",
                            valueDetail: L10n.tr("models.catalog.price_hint", default: "输入 / 输出"),
                            chevron: true
                        )
                    }
                    .buttonStyle(RowButtonStyle())
                }
            }
            .modifier(SurfaceCardModifier(padding: EdgeInsets(top: 4, leading: 18, bottom: 4, trailing: 18)))
        }
        .searchable(text: $query, prompt: L10n.tr("models.catalog.search", default: "搜索模型或服务商"))
        .textInputAutocapitalization(.never)
        .autocorrectionDisabled()
        .onChange(of: query) { _, next in
            filteredEntries = Self.filterEntries(store.modelsReport?.catalog ?? [], query: next)
        }
        .onChange(of: store.modelsReport?.catalog) { _, next in
            filteredEntries = Self.filterEntries(next ?? [], query: query)
        }
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                Button { Task { _ = await store.syncAllCatalogsNow() } } label: {
                    if store.isSyncingCatalogs { ProgressView() } else { Image(systemName: "arrow.clockwise") }
                }
                .disabled(store.isSyncingCatalogs)
                .accessibilityLabel(L10n.tr("models.catalog.sync", default: "更新单价目录"))
                Button { draft = PricingOverrideDraft.empty(defaultProvider: store.selectedProviderId ?? "claude_code") } label: {
                    Image(systemName: "plus")
                }
                .accessibilityLabel(L10n.tr("models.catalog.add_override", default: "添加自定义单价"))
            }
        }
        .subpage(L10n.tr("models.subtab.catalog", default: "单价目录"))
        .task { await store.ensureModelsLoaded() }
        .sheet(item: $draft) { draft in
            ModelPricingOverrideSheet(store: store, draft: draft)
        }
    }

    private static func filterEntries(_ entries: [ModelPricingEntryDTO], query: String) -> [ModelPricingEntryDTO] {
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let matched = needle.isEmpty ? entries : entries.filter {
            $0.modelPattern.lowercased().contains(needle)
                || $0.providerId.lowercased().contains(needle)
                || TokenVaneFormatters.providerDisplayName($0.providerId).lowercased().contains(needle)
        }
        return matched.sorted { lhs, rhs in
            lhs.isUserOverride != rhs.isUserOverride ? lhs.isUserOverride : lhs.modelPattern < rhs.modelPattern
        }
    }

    private func usd(_ microUsd: Int64) -> String {
        guard microUsd > 0 else { return "$0" }
        return String(format: "$%.2f", locale: Self.posixLocale, Double(microUsd) / 1_000_000)
    }
}
