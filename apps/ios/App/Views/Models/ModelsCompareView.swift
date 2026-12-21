import Charts
import Foundation
import SwiftUI

private enum ModelsSubTab: String, CaseIterable, Identifiable {
    case compare
    case cost
    case speed
    case catalog

    var id: String { rawValue }

    var title: String {
        switch self {
        case .compare: return L10n.tr("models.subtab.compare", default: "综合对比")
        case .cost: return L10n.tr("models.subtab.cost", default: "开销")
        case .speed: return L10n.tr("models.subtab.speed", default: "速度")
        case .catalog: return L10n.tr("models.subtab.catalog", default: "单价目录")
        }
    }
}

private struct SpeedBarPoint: Identifiable {
    let modelId: String
    let providerId: String
    let metric: String
    let value: Double

    var id: String { "\(providerId)::\(modelId)::\(metric)" }
}

public struct ModelsCompareView: View {
    @Bindable var store: AppStore
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @State private var subTab: ModelsSubTab = .compare
    @State private var sortKey: ComparisonSortKey = .totalTokens
    @State private var sortDescending = true
    @State private var priceBasis: PriceBasis = .actual
    @State private var catalogQuery = ""
    @State private var editingPricingDraft: PricingOverrideDraft?

    public init(store: AppStore) {
        self.store = store
    }

    public var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                CapsuleSegmentedControl(
                    options: ModelsSubTab.allCases,
                    selection: $subTab,
                    style: .floating
                ) { $0.title }
                .accessibilityIdentifier("models.subTabPicker")

                if subTab != .catalog {
                    TimeRangeControlBar(store: store)
                }

                Group {
                    switch subTab {
                    case .compare:
                        compareSection
                    case .cost:
                        costSection
                    case .speed:
                        speedSection
                    case .catalog:
                        catalogSection
                    }
                }
                .animation(.snappy(duration: 0.24), value: subTab)
            }
            .padding(.horizontal, 11)
            .padding(.top, 12)
            .padding(.bottom, 28)
        }
        .refreshable {
            await store.triggerManualSync()
        }
        .background(Color.clear)
        .sheet(item: $editingPricingDraft) { draft in
            ModelPricingOverrideSheet(draft: draft) { entry in
                await store.upsertModelPricing(entry)
            } onDelete: { pattern in
                await store.deleteModelPricingOverride(modelPattern: pattern)
            }
        }
    }

    // MARK: - 1. 综合对比

    private var compareSection: some View {
        let modelRows = ModelComparisonBuilder.buildModelComparison(
            models: store.modelsReport,
            speed: store.speedReport
        )
        let providerRows = ModelComparisonBuilder.buildProviderComparison(
            rows: modelRows,
            speed: store.speedReport,
            models: store.modelsReport
        )
        let basisRows = ModelComparisonBuilder.applyPriceBasis(modelRows, basis: priceBasis)
        let sortedModels = ModelComparisonBuilder.sortComparisonRows(
            basisRows,
            key: sortKey,
            descending: sortDescending
        )

        return VStack(alignment: .leading, spacing: 14) {
            if modelRows.isEmpty {
                emptyPlaceholderCard(L10n.tr("models.waiting", default: "等待模型数据"))
            } else {
                highlightsGrid(from: modelRows)

                if !providerRows.isEmpty {
                    providerRollupsCard(providerRows: providerRows)
                }

                sortedComparisonCard(sortedModels: sortedModels)
            }
        }
    }

    @ViewBuilder
    private func highlightsGrid(from rows: [ModelComparisonRow]) -> some View {
        let top = rows.filter { $0.totalTokens > 0 }.max { $0.totalTokens < $1.totalTokens }
        let fastest = rows.filter { $0.meanTps != nil }.max { ($0.meanTps ?? 0) < ($1.meanTps ?? 0) }
        let snappiest = rows.filter { $0.avgTtftMs != nil }.min { ($0.avgTtftMs ?? .infinity) < ($1.avgTtftMs ?? .infinity) }
        let cheapest = rows.filter { ($0.costPerMMicroUsd ?? 0) > 0 }.min { ($0.costPerMMicroUsd ?? .infinity) < ($1.costPerMMicroUsd ?? .infinity) }

        LazyVGrid(
            columns: Array(
                repeating: GridItem(.flexible(), spacing: 12),
                count: dynamicTypeSize.isAccessibilitySize ? 1 : 2
            ),
            spacing: 12
        ) {
            highlightCard(
                title: L10n.tr("models.highlight.top_model", default: "主力模型"),
                model: top?.modelId ?? "—",
                metric: top.map { "\(TokenVaneFormatters.formatCompactTokens($0.totalTokens)) tok" } ?? "—"
            )
            highlightCard(
                title: L10n.tr("models.highlight.cheapest", default: "单价最低"),
                model: cheapest?.modelId ?? "—",
                metric: cheapest?.costPerMMicroUsd.map {
                    "\(TokenVaneFormatters.formatCurrency(Int64($0.rounded()), currency: store.currency, rateString: store.usdToCnyRate))/M"
                } ?? "—"
            )
            highlightCard(
                title: L10n.tr("models.highlight.fastest", default: "速率最快"),
                model: fastest?.modelId ?? "—",
                metric: TokenVaneFormatters.formatTps(fastest?.meanTps)
            )
            highlightCard(
                title: L10n.tr("models.highlight.snappiest", default: "首字最快"),
                model: snappiest?.modelId ?? "—",
                metric: snappiest?.avgTtftMs.map { TokenVaneFormatters.formatDurationMs($0) } ?? "—"
            )
        }
    }

    private func highlightCard(title: String, model: String, metric: String) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(title)
                .font(.caption2.weight(.medium))
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(.secondary)
            Text(metric)
                .font(.headline.weight(.semibold))
                .tracking(VaneTypography.Tracking.kpi)
                .tabularMetrics()
                .lineLimit(1)
                .minimumScaleFactor(0.6)
            Text(model)
                .font(.caption2)
                .tracking(VaneTypography.Tracking.compact)
                .foregroundStyle(.secondary)
                .lineLimit(2)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .surfaceCard(padding: 14, cornerRadius: 16)
    }

    private func providerRollupsCard(providerRows: [ProviderComparisonRow]) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(L10n.tr("models.providers.title", default: "服务商综合表现"))
                .font(.subheadline.weight(.semibold))
                .tracking(VaneTypography.Tracking.title)
            let line = dynamicTypeSize >= .xxLarge
                ? AnyLayout(VStackLayout(alignment: .leading, spacing: 3))
                : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 10))
            ForEach(providerRows) { p in
                let tokens = TokenVaneFormatters.formatCompactTokens(p.totalTokens)
                let share = TokenVaneFormatters.formatPercent(p.tokenShare * 100.0)
                HStack(spacing: 10) {
                    Circle()
                        .fill(TokenVaneFormatters.providerColor(p.providerId))
                        .frame(width: 7, height: 7)
                    VStack(alignment: .leading, spacing: 3) {
                        line {
                            let name = Text(TokenVaneFormatters.providerDisplayName(p.providerId))
                                .font(.caption.weight(.medium))
                            let count = Text(L10n.trFormat("models.providers.count", default: "%lld 模型", Int64(p.modelCount)))
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                            ViewThatFits(in: .horizontal) {
                                HStack(spacing: 6) {
                                    name
                                    count
                                }
                                VStack(alignment: .leading, spacing: 2) {
                                    name
                                    count
                                }
                            }
                            .lineLimit(1)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            Text("\(tokens) tok · \(share)")
                                .font(.caption.weight(.semibold))
                                .tabularMetrics()
                                .lineLimit(1)
                                .minimumScaleFactor(0.7)
                                .layoutPriority(1)
                                .accessibilityLabel(L10n.trFormat("models.providers.usage_a11y", default: "%@ Token，占 Token 总量 %@", tokens, share))
                        }
                        line {
                            Text("\(TokenVaneFormatters.formatTps(p.meanTps)) · 缓存 \(p.cacheHitRatio.map { TokenVaneFormatters.formatPercent($0 * 100.0, decimals: 0) } ?? "—") · TTFT \(p.avgTtftMs.map { TokenVaneFormatters.formatDurationMs($0) } ?? "—")")
                                .frame(maxWidth: .infinity, alignment: .leading)
                            Text(TokenVaneFormatters.formatCurrency(p.costMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))
                                .lineLimit(1)
                                .layoutPriority(1)
                        }
                        .font(.caption2)
                        .tabularMetrics()
                        .foregroundStyle(.secondary)
                    }
                }
                .padding(.vertical, 5)
                if p.id != providerRows.last?.id {
                    HairlineDivider()
                }
            }
        }
        .surfaceCard()
    }

    private func sortedComparisonCard(sortedModels: [ModelComparisonRow]) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(L10n.tr("models.table.title", default: "模型横向对比"))
                    .font(.subheadline.weight(.semibold))
                    .tracking(VaneTypography.Tracking.title)
                Spacer()
                Menu {
                    ForEach(ComparisonSortKey.allCases) { key in
                        Button {
                            if sortKey == key {
                                sortDescending.toggle()
                            } else {
                                sortKey = key
                                sortDescending = (key != .avgTtftMs && key != .costPerMMicroUsd)
                            }
                        } label: {
                            if sortKey == key {
                                Label(key.label, systemImage: sortDescending ? "arrow.down" : "arrow.up")
                            } else {
                                Text(key.label)
                            }
                        }
                    }
                } label: {
                    HStack(spacing: 4) {
                        Text(sortKey.label)
                            .font(.caption2.weight(.medium))
                            .tracking(VaneTypography.Tracking.label)
                        Image(systemName: sortDescending ? "arrow.down" : "arrow.up")
                            .font(.caption2)
                    }
                    .foregroundStyle(.primary)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .liquidGlassControl(interactive: true)
                }
            }

            UnderlineTabBar(
                options: PriceBasis.allCases,
                selection: $priceBasis
            ) { $0.label }
            .accessibilityIdentifier("models.priceBasisPicker")

            ForEach(sortedModels) { row in
                VStack(alignment: .leading, spacing: 5) {
                    HStack(alignment: .top, spacing: 8) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(row.modelId)
                                .font(.subheadline.weight(.medium))
                                .lineLimit(2)
                                .fixedSize(horizontal: false, vertical: true)
                            Text(TokenVaneFormatters.providerDisplayName(row.providerId))
                                .font(.caption2.weight(.semibold))
                                .foregroundStyle(TokenVaneFormatters.providerColor(row.providerId))
                        }
                        Spacer()
                        Text("\(TokenVaneFormatters.formatCompactTokens(row.totalTokens)) tok")
                            .font(.subheadline.weight(.semibold))
                            .tabularMetrics()
                    }
                    HStack(spacing: 8) {
                        Text(TokenVaneFormatters.formatCurrency(row.costMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))
                        if let perM = row.costPerMMicroUsd {
                            Text("\(TokenVaneFormatters.formatCurrency(Int64(perM.rounded()), currency: store.currency, rateString: store.usdToCnyRate))/M")
                                .foregroundStyle(row.priceFallback ? HierarchicalShapeStyle.tertiary : HierarchicalShapeStyle.secondary)
                            if row.priceFallback {
                                Text(L10n.tr("models.price.fallback_hint", default: "(实付)"))
                                    .foregroundStyle(.tertiary)
                            }
                        }
                        Spacer()
                        Text("\(TokenVaneFormatters.formatTps(row.meanTps)) · \(row.cacheHitRatio.map { TokenVaneFormatters.formatPercent($0 * 100.0, decimals: 0) } ?? "—")")
                    }
                    .font(.caption2)
                    .tabularMetrics()
                    .foregroundStyle(.secondary)
                }
                .padding(.vertical, 6)
                if row.id != sortedModels.last?.id {
                    HairlineDivider()
                }
            }
        }
        .surfaceCard()
    }

    // MARK: - 2. 开销明细 + 改价

    private var costSection: some View {
        let report = store.modelsReport
        let rows = report?.rows ?? []
        let allocations = report?.subscriptionAllocations ?? []

        return VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(L10n.tr("models.cost.total", default: "周期折算花费"))
                        .font(.caption2)
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.secondary)
                    Text(TokenVaneFormatters.formatCurrency(report?.totalCostMicroUsd ?? 0, currency: store.currency, rateString: store.usdToCnyRate))
                        .font(.title3.weight(.semibold))
                        .tracking(VaneTypography.Tracking.kpi)
                        .tabularMetrics()
                }
                Spacer()
                VStack(alignment: .trailing, spacing: 4) {
                    Text(L10n.tr("models.cost.saved", default: "缓存节省"))
                        .font(.caption2)
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.secondary)
                    Text(TokenVaneFormatters.formatCurrency(report?.totalCacheSavedMicroUsd ?? 0, currency: store.currency, rateString: store.usdToCnyRate))
                        .font(.title3.weight(.semibold))
                        .tracking(VaneTypography.Tracking.kpi)
                        .tabularMetrics()
                        .foregroundStyle(SemanticColors.statusLive)
                }
            }
            .surfaceCard()

            if !allocations.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    Text(L10n.tr("models.cost.subscription_allocations", default: "订阅分摊"))
                        .font(.subheadline.weight(.semibold))
                        .tracking(VaneTypography.Tracking.title)
                    ForEach(allocations) { alloc in
                        HStack(spacing: 8) {
                            Circle()
                                .fill(TokenVaneFormatters.providerColor(alloc.providerId))
                                .frame(width: 7, height: 7)
                            Text(TokenVaneFormatters.providerDisplayName(alloc.providerId))
                                .font(.caption.weight(.medium))
                            Text(alloc.planNames.joined(separator: " + "))
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                            Spacer()
                            Text(TokenVaneFormatters.formatCurrency(alloc.periodFeeMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))
                                .font(.caption.weight(.semibold))
                                .tabularMetrics()
                        }
                        .padding(.vertical, 3)
                    }
                }
                .surfaceCard()
            }

            if rows.isEmpty {
                emptyPlaceholderCard(L10n.tr("models.waiting", default: "等待模型数据"))
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(rows) { row in
                        VStack(alignment: .leading, spacing: 6) {
                            HStack(spacing: 6) {
                                Circle()
                                    .fill(TokenVaneFormatters.providerColor(row.providerId))
                                    .frame(width: 7, height: 7)
                                Text(row.modelId)
                                    .font(.subheadline.weight(.medium))
                                    .lineLimit(2)
                                    .fixedSize(horizontal: false, vertical: true)
                                if row.effectivePricing?.isUserOverride == true {
                                    Text(L10n.tr("models.pricing.override_badge", default: "自定义价"))
                                        .font(.caption2)
                                        .foregroundStyle(store.themeAccentColor)
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(SemanticColors.surfaceSubtle, in: Capsule(style: .continuous))
                                }
                                Spacer()
                                Button(L10n.tr("models.action.edit_price", default: "改价")) {
                                    editingPricingDraft = PricingOverrideDraft.from(row: row)
                                }
                                .font(.caption2.weight(.medium))
                                .tracking(VaneTypography.Tracking.label)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .liquidGlassControl(interactive: true)
                                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.95))
                            }

                            HStack {
                                Text("In \(TokenVaneFormatters.formatCompactTokens(row.inputTokens)) · Out \(TokenVaneFormatters.formatCompactTokens(row.outputTokens)) · Cache \(TokenVaneFormatters.formatCompactTokens(row.cacheReadTokens))")
                                    .font(.caption2)
                                    .tabularMetrics()
                                    .foregroundStyle(.secondary)
                                Spacer()
                                Text(TokenVaneFormatters.formatCurrency(row.estimatedCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))
                                    .font(.caption.weight(.semibold))
                                    .tabularMetrics()
                            }

                            HStack {
                                Text("\(row.requests) req · 命中 \(TokenVaneFormatters.formatPercent(row.cacheHitPercent, decimals: 0))")
                                    .font(.caption2)
                                    .tabularMetrics()
                                    .foregroundStyle(.secondary)
                                Spacer()
                                if let subCost = row.subscriptionCostMicroUsd, subCost > 0 {
                                    Text(
                                        L10n.trFormat(
                                            "models.cost.sub_share_value",
                                            default: "分摊 %@",
                                            TokenVaneFormatters.formatCurrency(subCost, currency: store.currency, rateString: store.usdToCnyRate)
                                        )
                                    )
                                    .font(.caption2)
                                    .tabularMetrics()
                                    .foregroundStyle(.secondary)
                                }
                                Text("省 \(TokenVaneFormatters.formatCurrency(row.cacheSavedMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))")
                                    .font(.caption2)
                                    .tabularMetrics()
                                    .foregroundStyle(SemanticColors.statusLive)
                            }
                        }
                        .padding(.vertical, 6)
                        if row.id != rows.last?.id {
                            HairlineDivider()
                        }
                    }
                }
                .surfaceCard()
            }
        }
    }

    // MARK: - 3. 速度分析

    private var speedSection: some View {
        let report = store.speedReport
        let models = report?.models ?? []
        let fromRollups = report?.fromHourlyRollups ?? false
        let barPoints = buildSpeedBarPoints(from: Array(models.prefix(8)))

        return VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text(L10n.tr("models.speed.chart_title", default: "均值 vs P95 速率 (tok/s)"))
                        .font(.subheadline.weight(.semibold))
                        .tracking(VaneTypography.Tracking.title)
                    Spacer()
                    if fromRollups {
                        Text(L10n.tr("models.rollups_badge", default: "按小时统计"))
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 3)
                            .background(SemanticColors.surfaceSubtle, in: Capsule(style: .continuous))
                    }
                }

                if models.isEmpty {
                    Text(L10n.tr("models.speed.empty", default: "等待更多有效流式生成样本"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .padding(.vertical, 20)
                } else {
                    Chart(barPoints) { pt in
                        BarMark(
                            x: .value(L10n.tr("models.sort.tps", default: "速率"), pt.value),
                            y: .value(L10n.tr("analytics.dimension.model", default: "模型"), pt.modelId)
                        )
                        .cornerRadius(4)
                        .foregroundStyle(by: .value("Stat", pt.metric))
                        .position(by: .value("Stat", pt.metric))
                    }
                    .chartForegroundStyleScale([
                        L10n.tr("models.speed.mean", default: "均值"): Color(red: 0.310, green: 0.420, blue: 0.941),
                        "P95": Color(red: 0.141, green: 0.608, blue: 0.455)
                    ])
                    .chartLegend(position: .bottom, alignment: .leading)
                    .frame(height: CGFloat(max(140, min(320, models.prefix(8).count * 38))))
                }
            }
            .surfaceCard()

            if !models.isEmpty {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(models) { item in
                        VStack(alignment: .leading, spacing: 5) {
                            HStack {
                                Circle()
                                    .fill(TokenVaneFormatters.providerColor(item.providerId))
                                    .frame(width: 7, height: 7)
                                Text(item.modelId)
                                    .font(.subheadline.weight(.medium))
                                    .lineLimit(2)
                                    .fixedSize(horizontal: false, vertical: true)
                                if let basis = item.speedBasis {
                                    Text(
                                        basis == .decode
                                            ? L10n.tr("models.speed.basis_decode", default: "生成速度")
                                            : L10n.tr("models.speed.basis_end_to_end", default: "全程速度")
                                    )
                                    .font(.caption2)
                                    .foregroundStyle(basis == .decode ? store.themeAccentColor : .secondary)
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 2)
                                    .background(SemanticColors.surfaceSubtle, in: Capsule(style: .continuous))
                                }
                                Spacer()
                                Text(TokenVaneFormatters.formatTps(item.meanTps))
                                    .font(.subheadline.weight(.semibold))
                                    .tabularMetrics()
                            }
                            HStack(spacing: 10) {
                                Text("P50 \(String(format: "%.1f", item.p50Tps))")
                                Text("P95 \(String(format: "%.1f", item.p95Tps))")
                                Text("Max \(String(format: "%.1f", item.maxTps))")
                                Spacer()
                                if let ttft = item.avgTtftMs {
                                    Text("TTFT \(TokenVaneFormatters.formatDurationMs(ttft))")
                                }
                                Text("\(item.sampleCount) 样本")
                            }
                            .font(.caption2)
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                        }
                        .padding(.vertical, 6)
                        if item.id != models.last?.id {
                            HairlineDivider()
                        }
                    }
                }
                .surfaceCard()
            }
        }
    }

    private func buildSpeedBarPoints(from models: [ModelSpeedStatsDTO]) -> [SpeedBarPoint] {
        let meanLabel = L10n.tr("models.speed.mean", default: "均值")
        var out: [SpeedBarPoint] = []
        for m in models {
            out.append(SpeedBarPoint(modelId: m.modelId, providerId: m.providerId, metric: meanLabel, value: m.meanTps))
            if m.p95Tps > 0 {
                out.append(SpeedBarPoint(modelId: m.modelId, providerId: m.providerId, metric: "P95", value: m.p95Tps))
            }
        }
        return out
    }

    // MARK: - 4. 单价目录

    private var catalogSection: some View {
        let allEntries = store.modelsReport?.catalog ?? []
        let query = catalogQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let filtered = allEntries
            .filter { entry in
                if query.isEmpty { return true }
                return entry.modelPattern.lowercased().contains(query)
                    || entry.providerId.lowercased().contains(query)
            }
            .sorted { lhs, rhs in
                if lhs.isUserOverride != rhs.isUserOverride {
                    return lhs.isUserOverride
                }
                return lhs.modelPattern < rhs.modelPattern
            }

        return VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    TextField(L10n.tr("models.catalog.search", default: "搜索模型名或服务商"), text: $catalogQuery)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .font(.subheadline)
                        .padding(10)
                        .background(SemanticColors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))

                    Button {
                        Task { _ = await store.syncAllCatalogsNow() }
                    } label: {
                        if store.isSyncingCatalogs {
                            ProgressView()
                                .controlSize(.small)
                                .padding(.horizontal, 10)
                        } else {
                            Label(L10n.tr("models.catalog.sync", default: "同步"), systemImage: "arrow.clockwise")
                                .font(.caption.weight(.medium))
                                .tracking(VaneTypography.Tracking.label)
                                .foregroundStyle(.primary)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 10)
                                .liquidGlassControl(interactive: true)
                        }
                    }
                    .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                    .disabled(store.isSyncingCatalogs)
                }

                HStack {
                    Text(
                        L10n.trFormat(
                            "models.catalog.meta",
                            default: "共 %lld 条 · 更新 %@",
                            Int64(allEntries.count),
                            TokenVaneFormatters.formatRelativeSync(atMs: store.bootstrap?.preferences.lastPricingSyncAtMs)
                        )
                    )
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    Spacer()
                    Button(L10n.tr("models.catalog.add_override", default: "+ 自定义单价")) {
                        editingPricingDraft = PricingOverrideDraft.empty(defaultProvider: store.selectedProviderId ?? "claude_code")
                    }
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(store.themeAccentColor)
                }
            }
            .surfaceCard()

            if filtered.isEmpty {
                emptyPlaceholderCard(L10n.tr("models.catalog.empty", default: "可调整搜索词或新增自定义单价"))
            } else {
                let displayRows = Array(filtered.prefix(150))
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(displayRows) { entry in
                        HStack(alignment: .top, spacing: 8) {
                            VStack(alignment: .leading, spacing: 4) {
                                HStack(spacing: 6) {
                                    Text(entry.modelPattern)
                                        .font(.caption.weight(.semibold))
                                        .lineLimit(2)
                                        .fixedSize(horizontal: false, vertical: true)
                                    Text(TokenVaneFormatters.providerDisplayName(entry.providerId))
                                        .font(.caption2.weight(.semibold))
                                        .foregroundStyle(TokenVaneFormatters.providerColor(entry.providerId))
                                    if entry.isUserOverride {
                                        Text(L10n.tr("models.pricing.override_badge", default: "自定义"))
                                            .font(.caption2)
                                            .foregroundStyle(store.themeAccentColor)
                                    }
                                }
                                Text("In \(formatUsdPerM(entry.inputPerMMicroUsd)) · Out \(formatUsdPerM(entry.outputPerMMicroUsd)) · Cache \(formatUsdPerM(entry.cacheReadPerMMicroUsd))")
                                    .font(.caption2)
                                    .tabularMetrics()
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            HStack(spacing: 8) {
                                if entry.isUserOverride {
                                    Button(L10n.tr("models.pricing.revert", default: "还原")) {
                                        Task { _ = await store.deleteModelPricingOverride(modelPattern: entry.modelPattern) }
                                    }
                                    .font(.caption2)
                                    .foregroundStyle(SemanticColors.statusDanger)
                                }
                                Button(L10n.tr("models.action.edit", default: "编辑")) {
                                    editingPricingDraft = PricingOverrideDraft.from(entry: entry)
                                }
                                .font(.caption2.weight(.medium))
                                .foregroundStyle(store.themeAccentColor)
                            }
                        }
                        .padding(.vertical, 5)
                        if entry.id != displayRows.last?.id {
                            HairlineDivider()
                        }
                    }
                }
                .surfaceCard()
            }
        }
    }

    private func formatUsdPerM(_ microUsd: Int64) -> String {
        let val = Double(microUsd) / 1_000_000.0
        if val <= 0 { return "$0" }
        return String(format: "$%.2f", locale: Locale(identifier: "en_US_POSIX"), val)
    }

    private func emptyPlaceholderCard(_ message: String) -> some View {
        Text(message)
            .font(.caption)
            .foregroundStyle(.secondary)
            .padding(.vertical, 16)
            .surfaceCard()
    }
}

private struct PricingOverrideDraft: Identifiable {
    let id = UUID()
    var isEditingExistingOverride: Bool
    var modelPattern: String
    var providerId: String
    var inputUsd: String
    var outputUsd: String
    var cacheReadUsd: String
    var cacheWriteUsd: String
    var reasoningUsd: String

    static func empty(defaultProvider: String) -> PricingOverrideDraft {
        PricingOverrideDraft(
            isEditingExistingOverride: false,
            modelPattern: "",
            providerId: defaultProvider,
            inputUsd: "3.0",
            outputUsd: "15.0",
            cacheReadUsd: "0.3",
            cacheWriteUsd: "3.75",
            reasoningUsd: "15.0"
        )
    }

    static func from(entry: ModelPricingEntryDTO) -> PricingOverrideDraft {
        PricingOverrideDraft(
            isEditingExistingOverride: entry.isUserOverride,
            modelPattern: entry.modelPattern,
            providerId: entry.providerId,
            inputUsd: formatRate(entry.inputPerMMicroUsd),
            outputUsd: formatRate(entry.outputPerMMicroUsd),
            cacheReadUsd: formatRate(entry.cacheReadPerMMicroUsd),
            cacheWriteUsd: formatRate(entry.cacheWritePerMMicroUsd),
            reasoningUsd: formatRate(entry.reasoningPerMMicroUsd)
        )
    }

    static func from(row: ModelStatRowDTO) -> PricingOverrideDraft {
        if let eff = row.effectivePricing {
            return from(entry: eff)
        }
        return PricingOverrideDraft(
            isEditingExistingOverride: false,
            modelPattern: row.modelId,
            providerId: row.providerId,
            inputUsd: "0",
            outputUsd: "0",
            cacheReadUsd: "0",
            cacheWriteUsd: "0",
            reasoningUsd: "0"
        )
    }

    private static func formatRate(_ micro: Int64) -> String {
        String(format: "%.4g", locale: Locale(identifier: "en_US_POSIX"), Double(micro) / 1_000_000.0)
    }
}

private struct ModelPricingOverrideSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State var draft: PricingOverrideDraft
    let onSave: @MainActor (ModelPricingEntryDTO) async -> Bool
    let onDelete: @MainActor (String) async -> Bool

    var body: some View {
        NavigationStack {
            Form {
                Section(L10n.tr("models.override.target", default: "模型匹配规则")) {
                    TextField(L10n.tr("models.override.pattern_placeholder", default: "模型名或前缀 (如 claude-sonnet-4-5)"), text: $draft.modelPattern)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField(L10n.tr("models.override.provider", default: "服务商 ID"), text: $draft.providerId)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                }

                Section(L10n.tr("models.override.rates_usd_per_m", default: "USD / 1M Tokens 单价")) {
                    rateField("Input", text: $draft.inputUsd)
                    rateField("Output", text: $draft.outputUsd)
                    rateField("Cache Read", text: $draft.cacheReadUsd)
                    rateField("Cache Write", text: $draft.cacheWriteUsd)
                    rateField("Reasoning", text: $draft.reasoningUsd)
                }

                if draft.isEditingExistingOverride {
                    Section {
                        Button(role: .destructive) {
                            let pattern = draft.modelPattern
                            Task {
                                if await onDelete(pattern) {
                                    dismiss()
                                }
                            }
                        } label: {
                            Text(L10n.tr("models.override.delete", default: "恢复目录默认价格"))
                        }
                    }
                }
            }
            .navigationTitle(L10n.tr("models.override.title", default: "自定义模型单价"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L10n.tr("pairing.alert.cancel", default: "取消")) {
                        dismiss()
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("common.save", default: "保存")) {
                        Task { await submit() }
                    }
                    .disabled(draft.modelPattern.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
    }

    private func rateField(_ title: String, text: Binding<String>) -> some View {
        HStack {
            Text(title)
                .font(.subheadline)
            Spacer()
            TextField("0", text: text)
                .keyboardType(.decimalPad)
                .multilineTextAlignment(.trailing)
                .frame(width: 96)
        }
    }

    private func submit() async {
        let pattern = draft.modelPattern.trimmingCharacters(in: .whitespacesAndNewlines)
        let provider = draft.providerId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !pattern.isEmpty else { return }

        func toMicro(_ raw: String) -> Int64 {
            let val = Double(raw.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 0
            return Int64(max(0, (val * 1_000_000.0).rounded()))
        }

        let entry = ModelPricingEntryDTO(
            modelPattern: pattern,
            providerId: provider.isEmpty ? "claude_code" : provider,
            inputPerMMicroUsd: toMicro(draft.inputUsd),
            outputPerMMicroUsd: toMicro(draft.outputUsd),
            cacheReadPerMMicroUsd: toMicro(draft.cacheReadUsd),
            cacheWritePerMMicroUsd: toMicro(draft.cacheWriteUsd),
            reasoningPerMMicroUsd: toMicro(draft.reasoningUsd),
            isUserOverride: true,
            effectiveFrom: TokenVaneFormatters.formatDayKey(Date())
        )
        if await onSave(entry) {
            dismiss()
        }
    }
}
