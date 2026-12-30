import SwiftUI

/// Models ranked by one metric at a time; everything else about a model lives on its own page.
public struct ModelsCompareView: View {
    @Bindable var store: AppStore
    @State private var sortKey = ComparisonSortKey.totalTokens
    @State private var sortDescending = true
    @State private var priceBasis = PriceBasis.actual
    @State private var showsAll = false

    private static let collapsedCount = 8

    public init(store: AppStore) {
        self.store = store
    }

    public var body: some View {
        let rows = store.modelComparison
        PageScroll(store: store) {
            PageNotices(store: store)
            TimeRangeControlBar(store: store)

            if store.modelsReport == nil {
                if store.lastErrorMessage == nil {
                    ProgressView().frame(maxWidth: .infinity, minHeight: 240)
                }
            } else {
                Group {
                    if rows.isEmpty { NoUsageView(store: store) } else { ranking(rows) }
                }
                .faded(unless: store.modelsAreCurrent, store)
            }

            comparisons(store.modelsAreCurrent ? rows : [])
        }
        .toolbar { ToolbarItem(placement: .topBarTrailing) {
            ComparisonSortMenu(sortKey: $sortKey, descending: $sortDescending)
                .accessibilityIdentifier("models.sortMenu")
        } }
        .scopeFilter(store)
        .task { await store.ensureModelsLoaded() }
    }

    private func ranking(_ rows: [ModelComparisonRow]) -> some View {
        let sorted = ModelComparisonBuilder.sortComparisonRows(
            ModelComparisonBuilder.applyPriceBasis(rows, basis: priceBasis),
            key: sortKey,
            descending: sortDescending
        )
        let highest = sorted.compactMap { $0.sortValue(for: sortKey) }.max() ?? 0
        let visible = showsAll ? sorted : Array(sorted.prefix(Self.collapsedCount))

        return VStack(alignment: .leading, spacing: 12) {
            RankingTitle(sortKey: sortKey, descending: sortDescending)
                .accessibilityIdentifier("models.rankingTitle")

            if sortKey == .costPerMMicroUsd {
                Picker(L10n.tr("models.price_basis", default: "计价口径"), selection: $priceBasis) {
                    ForEach(PriceBasis.allCases) { Text($0.label).tag($0) }
                }
                .pickerStyle(.segmented)
                .accessibilityIdentifier("models.priceBasisPicker")
                Text(priceBasis.hint)
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            CardList {
                ForEach(visible) { row in
                    NavigationLink {
                        ModelDetailView(store: store, modelKey: row.key, modelId: row.modelId, providerId: row.providerId)
                    } label: {
                        RankedRow(
                            title: row.modelId,
                            detail: detail(row),
                            value: store.metricText(row, for: sortKey, basis: priceBasis),
                            ratio: highest > 0 ? (row.sortValue(for: sortKey) ?? 0) / highest : 0,
                            color: TokenVaneFormatters.providerColor(row.providerId)
                        )
                    }
                    .buttonStyle(RowButtonStyle())
                }
                if sorted.count > Self.collapsedCount {
                    Button { showsAll.toggle() } label: {
                        ValueRow(title: showsAll
                            ? L10n.tr("overview.collapse", default: "收起")
                            : L10n.trFormat("models.expand", default: "展开其余 %lld 个模型", Int64(sorted.count - visible.count)))
                    }
                    .buttonStyle(RowButtonStyle())
                }
            }
        }
    }

    private func detail(_ row: ModelComparisonRow) -> String {
        let provider = TokenVaneFormatters.providerDisplayName(row.providerId)
        guard sortKey == .costPerMMicroUsd, row.priceFallback else { return provider }
        return "\(provider) · \(L10n.tr("models.price.fallback_hint", default: "无分摊，按实付"))"
    }

    private func comparisons(_ rows: [ModelComparisonRow]) -> some View {
        let fastest = rows.compactMap(\.meanTps).max()
        let providers = Set(rows.map(\.providerId)).count
        return PageSection(L10n.tr("models.deep_dive", default: "深入对比")) {
            CardList {
                PageLink(ValueRow(
                    title: L10n.tr("models.subtab.speed", default: "速度"),
                    value: fastest.map { L10n.trFormat("models.fastest", default: "最快 %@", TokenVaneFormatters.formatTps($0)) } ?? "",
                    quiet: true
                )) { ModelSpeedView(store: store) }
                PageLink(ValueRow(
                    title: L10n.tr("models.subtab.cost", default: "费用"),
                    value: !store.modelsAreCurrent ? "" : store.modelsReport.map { store.money($0.totalCostMicroUsd) } ?? "",
                    quiet: true
                )) { ModelCostView(store: store) }
                PageLink(ValueRow(
                    title: L10n.tr("models.providers.title", default: "服务商表现"),
                    value: providers > 0 ? L10n.trFormat("models.providers.number", default: "%lld 家", Int64(providers)) : "",
                    quiet: true
                )) { ProviderComparisonView(store: store) }
                PageLink(ValueRow(title: L10n.tr("models.subtab.catalog", default: "单价目录"))) {
                    PricingCatalogView(store: store)
                }
            }
        }
    }
}

/// "By Token usage ↓": what a ranked list is sorted by.
struct RankingTitle: View {
    let sortKey: ComparisonSortKey
    let descending: Bool

    var body: some View {
        let title = L10n.trFormat("models.ranked_by", default: "按%@", sortKey.label).replacingOccurrences(of: "按T", with: "按 T")
        let direction = descending
            ? L10n.tr("models.sort.descending", default: "从高到低")
            : L10n.tr("models.sort.ascending", default: "从低到高")
        HStack(spacing: 6) {
            Text(title)
            Image(systemName: descending ? "arrow.down" : "arrow.up").font(.body.weight(.semibold))
        }
        .font(.title3.weight(.semibold))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(title)，\(direction)")
        .accessibilityAddTraits(.isHeader)
    }
}

struct ComparisonSortMenu: View {
    @Binding var sortKey: ComparisonSortKey
    @Binding var descending: Bool

    var body: some View {
        Menu {
            Picker(L10n.tr("models.sort.title", default: "排序指标"), selection: Binding(
                get: { sortKey },
                set: { next in
                    sortKey = next
                    // Lower is better for latency and unit price.
                    descending = next != .avgTtftMs && next != .costPerMMicroUsd
                }
            )) {
                ForEach(ComparisonSortKey.allCases) { Text($0.label).tag($0) }
            }
            Picker(L10n.tr("models.sort.direction", default: "顺序"), selection: $descending) {
                Text(L10n.tr("models.sort.descending", default: "从高到低")).tag(true)
                Text(L10n.tr("models.sort.ascending", default: "从低到高")).tag(false)
            }
        } label: {
            Image(systemName: "arrow.up.arrow.down")
        }
        .accessibilityLabel(L10n.tr("models.sort.button", default: "排序"))
    }
}

extension AppStore {
    var modelComparison: [ModelComparisonRow] {
        cachedModelComparison
    }

    func metricText(_ row: some ComparisonSortableRow, for key: ComparisonSortKey, basis: PriceBasis) -> String {
        guard let value = row.sortValue(for: key) else { return "—" }
        switch key {
        case .totalTokens: return TokenVaneFormatters.formatCompactTokens(Int64(value))
        case .costMicroUsd: return money(Int64(value))
        case .costPerMMicroUsd: return price(value, basis: basis)
        case .meanTps, .p95Tps: return TokenVaneFormatters.formatTps(value)
        case .avgTtftMs: return TokenVaneFormatters.formatDurationMs(value)
        case .cacheHitRatio: return TokenVaneFormatters.formatPercent(value * 100)
        }
    }
}

/// A row with a thin bar showing its size next to the largest one.
private struct RankedRow: View {
    let title: String
    let detail: String
    let value: String
    let ratio: Double
    let color: Color

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ValueRow(title: title, detail: detail, value: value, chevron: true)
            GeometryReader { geo in
                Capsule()
                    .fill(color)
                    .frame(width: ratio > 0 ? max(4, geo.size.width * min(1, ratio)) : 0)
            }
            .frame(height: 4)
            .padding(.bottom, 14)
            .accessibilityHidden(true)
        }
    }
}
