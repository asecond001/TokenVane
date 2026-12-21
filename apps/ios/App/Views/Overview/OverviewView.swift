import Charts
import SwiftUI

/// Today at a glance: one number, its shape over the day, the tightest quotas and who is working right now.
struct OverviewView: View {
    @Environment(\.dynamicTypeSize) private var textSize
    @Bindable var store: AppStore
    var openSettings: (SettingsDestination) -> Void = { _ in }
    @State private var quotaDetail: RemoteSubscriptionSnapshotDTO?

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
                        ChangeText(percent: report?.todayTokensDeltaPct, reference: L10n.tr("delta.vs_yesterday", default: "较昨日"))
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
        return Chart(points) { point in
            BarMark(
                x: .value(L10n.tr("chart.axis.time", default: "时间"),
                          Date(timeIntervalSince1970: Double(point.bucketStartMs) / 1000), unit: .hour),
                y: .value(L10n.tr("chart.axis.tokens", default: "Tokens"), point.totalTokens),
                width: .ratio(0.64)
            )
            .cornerRadius(3)
            .foregroundStyle(.tint)
        }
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

    private var quotas: some View {
        let subscriptions = store.selectedDeviceId.map { device in
            (store.bootstrap?.remoteSubscriptions ?? []).filter { $0.deviceId == device }
        } ?? store.bootstrap?.mergedSubscriptions ?? []
        let tightest = subscriptions
            .filter { store.selectedProviderId == nil || $0.providerId == store.selectedProviderId }
            .sorted { $0.usedPercent > $1.usedPercent }
            .prefix(2)
        return PageSection(L10n.tr("overview.quotas.title", default: "订阅余量")) {
            Button { store.selectedTab = .quotas } label: {
                TextLinkLabel(title: L10n.tr("overview.quotas.all", default: "全部"))
            }
            .buttonStyle(.plain)
        } content: {
            CardList {
                if tightest.isEmpty {
                    ValueRow(title: L10n.tr("overview.quotas.waiting", default: "还没有订阅余量"))
                } else {
                    ForEach(tightest) { item in
                        Button { quotaDetail = item } label: {
                            QuotaMeter(
                                title: item.planName,
                                usedPercent: item.usedPercent,
                                resetsAtMs: item.resetsAtMs,
                                estimated: item.isEstimated,
                                window: TokenVaneFormatters.windowTitle(item.windowLabel),
                                chevron: true
                            )
                        }
                        .buttonStyle(RowButtonStyle())
                    }
                }
            }
        }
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
    func price(_ microUsd: Double) -> String {
        Int64(exactly: microUsd.rounded()).map(money) ?? "—"
    }
}

extension TimeBucketPointDTO {
    var totalTokens: Int64 { inputTokens + outputTokens + reasoningTokens + cacheReadTokens + cacheWriteTokens }
}
