import SwiftUI

/// Everything known about one model in the chosen range.
struct ModelDetailView: View {
    let store: AppStore
    let modelKey: String
    let modelId: String
    let providerId: String
    @State private var pricingDraft: PricingOverrideDraft?

    var body: some View {
        let comparison = store.modelComparison.first { $0.key == modelKey }
        let row = store.modelsReport?.rows.first { $0.modelId == modelId && $0.providerId == providerId }
        let speed = store.speedReport?.models.first { $0.modelId == modelId && $0.providerId == providerId }
        PageScroll(store: store) {
            Group {
                VStack(alignment: .leading, spacing: 0) {
                    HStack(spacing: 8) {
                        Circle()
                            .fill(TokenVaneFormatters.providerColor(providerId))
                            .frame(width: 9, height: 9)
                        Text("\(TokenVaneFormatters.providerDisplayName(providerId)) · \(store.timeRange.title)")
                    }
                    .font(.subheadline)
                    .foregroundStyle(SemanticColors.textSecondary)
                    Headline(value: TokenVaneFormatters.formatCompactTokens(comparison?.totalTokens ?? 0))
                }

                if comparison == nil { NoUsageView(store: store) }
                if let comparison, let row { cost(comparison, row) }
                if let comparison { speedSection(comparison, speed) }
                if let row { usage(row) }
            }
            .faded(unless: store.modelsAreCurrent, store)
        }
        .task { await store.ensureModelsLoaded() }
        .navigationTitle(modelId)
        .navigationBarTitleDisplayMode(.inline)
        .sheet(item: $pricingDraft) { draft in
            ModelPricingOverrideSheet(store: store, draft: draft)
        }
    }

    private func cost(_ comparison: ModelComparisonRow, _ row: ModelStatRowDTO) -> some View {
        PageSection(L10n.tr("models.subtab.cost", default: "费用")) {
            Button { pricingDraft = PricingOverrideDraft.from(row: row) } label: {
                TextLinkLabel(title: L10n.tr("models.action.edit_price", default: "自定义单价"))
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("models.editPrice")
        } content: {
            CardList {
                ValueRow(
                    title: L10n.tr("models.sort.cost", default: "等效费用"),
                    detail: row.effectivePricing?.isUserOverride == true
                        ? L10n.tr("models.pricing.override_badge", default: "使用自定义单价") : nil,
                    value: store.money(row.estimatedCostMicroUsd)
                )
                ValueRow(title: L10n.tr("models.cost.saved", default: "缓存节省"), value: store.money(row.cacheSavedMicroUsd))
                if let share = row.subscriptionCostMicroUsd, share > 0 {
                    ValueRow(title: L10n.tr("models.cost.subscription_allocations", default: "订阅分摊"), value: store.money(share))
                }
                ForEach(PriceBasis.allCases) { basis in
                    if let price = ModelComparisonBuilder.priceForBasis(row: comparison, basis: basis), price.basis == basis {
                        ValueRow(
                            title: L10n.tr("models.sort.cost_per_m", default: "每百万 Token 均价"),
                            detail: basis.label,
                            value: store.price(price.perMMicroUsd, basis: basis)
                        )
                    }
                }
            }
        }
    }

    private func speedSection(_ row: ModelComparisonRow, _ speed: ModelSpeedStatsDTO?) -> some View {
        PageSection(L10n.tr("models.subtab.speed", default: "速度")) {
            CardList {
                ValueRow(
                    title: L10n.tr("models.sort.tps", default: "平均速率"),
                    detail: speed?.speedBasis.map {
                        $0 == .decode
                            ? L10n.tr("models.speed.basis_decode", default: "只算生成阶段")
                            : L10n.tr("models.speed.basis_end_to_end", default: "从请求到结束")
                    },
                    value: TokenVaneFormatters.formatTps(row.meanTps)
                )
                if let speed {
                    ValueRow(title: L10n.tr("models.speed.p50", default: "中位数（P50）"), value: TokenVaneFormatters.formatTps(speed.p50Tps))
                    ValueRow(title: L10n.tr("models.speed.p95", default: "较快时（P95）"), value: TokenVaneFormatters.formatTps(speed.p95Tps))
                    ValueRow(title: L10n.tr("models.speed.max", default: "最快"), value: TokenVaneFormatters.formatTps(speed.maxTps))
                    ValueRow(title: L10n.tr("models.sort.ttft", default: "首字延迟"),
                             value: row.avgTtftMs.map { TokenVaneFormatters.formatDurationMs($0) } ?? "—")
                    ValueRow(title: L10n.tr("models.speed.samples", default: "样本"), value: TokenVaneFormatters.formatExactInt(speed.sampleCount))
                }
            }
        }
    }

    private func usage(_ row: ModelStatRowDTO) -> some View {
        Group {
            PageSection(L10n.tr("today.usage", default: "用量")) {
                CardList {
                    ValueRow(title: L10n.tr("overview.metric.requests", default: "请求数"), value: TokenVaneFormatters.formatExactInt(row.requests))
                    ValueRow(title: L10n.tr("models.sort.cache", default: "缓存命中"), value: TokenVaneFormatters.formatPercent(row.cacheHitPercent))
                }
            }
            PageSection(L10n.tr("stats.token_types", default: "Token 构成")) {
                TokenTypeList(input: row.inputTokens, output: row.outputTokens, reasoning: row.reasoningTokens,
                              cacheRead: row.cacheReadTokens, cacheWrite: row.cacheWriteTokens)
            }
        }
    }
}
