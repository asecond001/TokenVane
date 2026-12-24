import SwiftUI

enum ShareMetric: String, CaseIterable, Identifiable {
    case tokens
    case cost

    var id: String { rawValue }

    var title: String {
        switch self {
        case .tokens: return L10n.tr("overview.shares.unit", default: "Token")
        case .cost: return L10n.tr("overview.shares.unit_cost", default: "费用")
        }
    }
}

/// Today's usage by provider and by model.
struct TodayUsageView: View {
    let store: AppStore
    @State private var metric = ShareMetric.tokens
    @State private var showsIdle = false

    var body: some View {
        let shares = store.overview?.providerShares ?? []
        let models = store.overviewIsFromEarlierDay ? [] : store.overview?.topModelShares ?? []
        PageScroll(store: store) {
            if store.todayIsUnknown {
                Text(store.todayUnknownReason)
                    .font(.subheadline)
                    .foregroundStyle(SemanticColors.textSecondary)
            }
            Group {
                VStack(alignment: .leading, spacing: 20) {
                    Picker(L10n.tr("usage.metric", default: "指标"), selection: $metric) {
                        ForEach(ShareMetric.allCases) { Text($0.title).tag($0) }
                    }
                    .pickerStyle(.segmented)
                    if !store.todayIsUnknown {
                        InlineShareBar(segments: shares.prefix(6).map { item in
                            ShareBarSegment(id: item.key, label: item.label, sharePercent: percent(item),
                                            color: TokenVaneFormatters.providerColor(item.key))
                        }, height: 10)
                        .accessibilityHidden(true)
                    }
                }

                providers(shares)

                if !models.isEmpty {
                    PageSection(L10n.tr("overview.shares.top_models", default: "主要模型")) {
                        CardList {
                            ForEach(models) { item in
                                ValueRow(title: item.label,
                                         detail: TokenVaneFormatters.formatPercent(percent(item)),
                                         value: amount(tokens: item.tokens, cost: item.costMicroUsd))
                            }
                        }
                    }
                }
            }
            .faded(unless: store.overviewIsCurrent, store)
        }
        .navigationTitle(L10n.tr("usage.title", default: "服务商与模型"))
        .navigationBarTitleDisplayMode(.inline)
    }

    private func percent(_ item: UsageShareItemDTO) -> Double {
        metric == .tokens ? item.tokenSharePercent : item.costSharePercent
    }

    private func amount(tokens: Int64, cost: Int64) -> String {
        store.today(tokens, metric == .tokens ? TokenVaneFormatters.formatCompactTokens(tokens) : store.money(cost))
    }

    private func providers(_ shares: [UsageShareItemDTO]) -> some View {
        let all = store.overview?.providers ?? []
        let active = all.filter {
            $0.todayTokens > 0 || $0.monthTokens > 0 || !$0.shownQuotaWindows.isEmpty || $0.lastError?.isEmpty == false
        }
        let rows = (showsIdle || active.isEmpty ? all : active).sorted {
            metric == .tokens ? $0.todayTokens > $1.todayTokens : $0.todayCostMicroUsd > $1.todayCostMicroUsd
        }
        return PageSection(L10n.tr("overview.shares.by_provider", default: "服务商")) {
            CardList {
                if rows.isEmpty {
                    ValueRow(title: L10n.tr("overview.shares.waiting", default: "等待数据"))
                }
                ForEach(rows) { row in
                    let error = row.lastError?.isEmpty == false ? row.lastError : nil
                    PageLink(ValueRow(
                        title: TokenVaneFormatters.providerDisplayName(row.providerId),
                        detail: error ?? (store.todayIsUnknown ? nil : shares.first { $0.key == row.providerId }.map { TokenVaneFormatters.formatPercent(percent($0)) }),
                        detailColor: error == nil ? SemanticColors.textSecondary : SemanticColors.textDanger,
                        value: amount(tokens: row.todayTokens, cost: row.todayCostMicroUsd),
                        dot: TokenVaneFormatters.providerColor(row.providerId)
                    )) { ProviderUsageDetail(store: store, provider: row) }
                }
            }
            if !active.isEmpty && all.count > active.count {
                Button { showsIdle.toggle() } label: {
                    TextLinkLabel(title: showsIdle
                        ? L10n.tr("overview.collapse", default: "收起")
                        : L10n.trFormat("overview.providers.idle", default: "显示 %lld 个闲置服务商", Int64(all.count - active.count)))
                }
                .buttonStyle(.plain)
                .padding(.vertical, 8)
            }
        }
    }
}

private struct ProviderUsageDetail: View {
    let store: AppStore
    let provider: ProviderSummaryRowDTO

    var body: some View {
        PageScroll(store: store) {
            // A filter set on another tab can exclude this provider.
            if let row = store.overview?.providers.first(where: { $0.id == provider.id }) {
                Group { sections(row) }.faded(unless: store.overviewIsCurrent, store)
            } else {
                NoUsageView(store: store)
            }
        }
        .navigationTitle(TokenVaneFormatters.providerDisplayName(provider.providerId))
        .navigationBarTitleDisplayMode(.inline)
    }

    @ViewBuilder
    private func sections(_ row: ProviderSummaryRowDTO) -> some View {
        if let error = row.lastError, !error.isEmpty {
            Text(error)
                .font(.subheadline)
                .foregroundStyle(SemanticColors.textDanger)
                .textSelection(.enabled)
        }
        period(L10n.tr("range.today", default: "今日"),
               tokens: store.today(row.todayTokens, TokenVaneFormatters.formatCompactTokens(row.todayTokens)),
               cost: store.today(row.todayTokens, store.money(row.todayCostMicroUsd)))
        period(L10n.tr("range.month", default: "本月"),
               tokens: store.overviewMonth(TokenVaneFormatters.formatCompactTokens(row.monthTokens)),
               cost: store.overviewMonth(store.money(row.monthCostMicroUsd)))
        let windows = row.shownQuotaWindows
        if !windows.isEmpty {
            CardList {
                ForEach(windows) { window in
                    ValueRow(title: TokenVaneFormatters.windowTitle(window.label),
                             value: TokenVaneFormatters.formatRemainingPercent(fromUsed: window.usedPercent, decimals: 0),
                             valueColor: TokenVaneFormatters.quotaTextColor(usedPercent: window.usedPercent, normal: .primary))
                }
            }
        }
    }

    private func period(_ title: String, tokens: String, cost: String) -> some View {
        PageSection(title) {
            CardList {
                ValueRow(title: "Token", value: tokens)
                ValueRow(title: L10n.tr("models.sort.cost", default: "等效费用"), value: cost)
            }
        }
    }
}

struct DevicesView: View {
    let store: AppStore

    var body: some View {
        let devices = store.bootstrap?.syncedDevices ?? []
        PageScroll(store: store) {
            CardList {
                if devices.isEmpty {
                    ValueRow(title: L10n.tr("overview.devices.waiting_long", default: "等待设备同步"))
                }
                ForEach(devices) { device in
                    PageLink(ValueRow(
                        title: device.deviceName,
                        detail: L10n.trFormat("overview.devices.last_active", default: "活跃 · %@",
                                              TokenVaneFormatters.formatRelativeSync(atMs: device.lastActivityMs)),
                        value: store.accountToday(device.todayTokens, TokenVaneFormatters.formatCompactTokens(device.todayTokens)),
                        dot: device.todayTokens > 0 && store.accountsAreFrom(.day) ? SemanticColors.statusLive : Color.secondary.opacity(0.5)
                    )) { DeviceDetail(store: store, device: device) }
                }
            }
        }
        .navigationTitle(L10n.tr("overview.devices.title", default: "同步设备"))
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct DeviceDetail: View {
    let store: AppStore
    let device: SyncedDevicePulseDTO

    var body: some View {
        let row = store.bootstrap?.syncedDevices.first { $0.id == device.id } ?? device
        PageScroll(store: store) {
            section(L10n.tr("range.today", default: "今日"),
                    store.accountToday(row.todayTokens, TokenVaneFormatters.formatCompactTokens(row.todayTokens)),
                    store.accountToday(row.todayTokens, store.money(row.todayCostMicroUsd)))
            section(L10n.tr("device.total", default: "累计"),
                    TokenVaneFormatters.formatCompactTokens(row.totalTokens), store.money(row.totalCostMicroUsd))
        }
        .navigationTitle(row.deviceName)
        .navigationBarTitleDisplayMode(.inline)
    }

    private func section(_ title: String, _ tokens: String, _ cost: String) -> some View {
        PageSection(title) {
            CardList {
                ValueRow(title: "Token", value: tokens)
                ValueRow(title: L10n.tr("models.sort.cost", default: "等效费用"), value: cost)
            }
        }
    }
}
