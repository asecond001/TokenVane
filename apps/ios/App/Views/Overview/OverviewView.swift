import Charts
import SwiftUI

private enum OverviewShareMetric: String, CaseIterable, Identifiable {
    case tokens
    case cost

    var id: String { rawValue }

    var title: String {
        switch self {
        case .tokens: return L10n.tr("overview.shares.unit", default: "Tokens")
        case .cost: return L10n.tr("overview.shares.unit_cost", default: "费用")
        }
    }
}

private struct IntradayPulseSegment: Identifiable {
    let bucketStartMs: Int64
    let date: Date
    let typeKey: String
    let typeLabel: String
    let tokens: Double

    var id: String { "\(bucketStartMs)::\(typeKey)" }
}

public struct OverviewView: View {
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @Bindable var store: AppStore
    @State private var shareMetric: OverviewShareMetric = .tokens
    @State private var showingSpeedPopover = false

    public init(store: AppStore) {
        self.store = store
    }

    public var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                if let coreError = store.coreInitError {
                    coreErrorBanner(coreError)
                } else if !store.syncConfigConfigured && (store.bootstrap?.syncedDevices.isEmpty ?? true) {
                    unpairedEmptyBanner
                } else {
                    heroMetricsCard
                    intradayPulseCard
                    sharesBreakdownCard
                    syncedDevicesPulseCard
                    if !(store.overview?.providers.isEmpty ?? true) {
                        providerSummaryCard
                    }
                    topQuotasCard
                }
            }
            .padding(.horizontal, 16)
            .padding(.top, 4)
            .padding(.bottom, 28)
        }
        .refreshable {
            await store.triggerManualSync()
        }
        .background(Color.clear)
    }

    private var unpairedEmptyBanner: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(L10n.tr("overview.empty.title", default: "连接云同步"))
                .font(.title3.weight(.semibold))
                .tracking(VaneTypography.Tracking.title)
            Button {
                store.selectedTab = .settings
            } label: {
                Text(L10n.tr("overview.empty.action", default: "配置配对"))
                    .font(.subheadline.weight(.semibold))
                    .tracking(VaneTypography.Tracking.label)
                    .foregroundStyle(store.themeAccentForeground)
                    .padding(.horizontal, 18)
                    .padding(.vertical, 11)
                    .background(store.themeAccentColor, in: Capsule(style: .continuous))
            }
            .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
            .accessibilityIdentifier("overview.pairActionButton")
        }
        .surfaceCard(padding: 20)
    }

    private func coreErrorBanner(_ message: String) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(L10n.tr("overview.core_error.title", default: "数据库打开异常"))
                .font(.title3.weight(.semibold))
                .tracking(VaneTypography.Tracking.title)
            Text(message)
                .font(.caption.monospaced())
                .foregroundStyle(SemanticColors.statusDanger)
                .textSelection(.enabled)
        }
        .surfaceCard(padding: 20)
        .accessibilityIdentifier("overview.coreErrorBanner")
    }

    private var heroMetricsCard: some View {
        let ov = store.overview
        let rate = store.usdToCnyRate
        let cur = store.currency
        let speeds = ov?.liveModelSpeeds ?? []
        let hasLiveSpeed = !speeds.isEmpty && (ov?.latestOutputTps ?? 0) > 0
        let liveTps: Double? = hasLiveSpeed ? ov?.latestOutputTps : nil

        return VStack(alignment: .leading, spacing: 18) {
            HStack(alignment: .top, spacing: 12) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(L10n.tr("overview.hero.today", default: "今日花费"))
                        .font(.subheadline.weight(.medium))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.secondary)

                    HStack(alignment: .firstTextBaseline, spacing: 10) {
                        Text(TokenVaneFormatters.formatCurrency(ov?.todayCostMicroUsd ?? 0, currency: cur, rateString: rate))
                            .font(.system(size: 32, weight: .bold))
                            .tracking(VaneTypography.Tracking.kpi)
                            .rollingMetrics(ov?.todayCostMicroUsd)
                            .lineLimit(1)
                            .minimumScaleFactor(0.7)
                            .accessibilityIdentifier("overview.totalCost")

                        DeltaBadge(percent: ov?.todayCostDeltaPct, prefix: "", style: .pill)
                    }
                }

                Spacer(minLength: 8)

                VStack(alignment: .trailing, spacing: 5) {
                    Text(L10n.tr("overview.metric.tps_live", default: "实时速率"))
                        .font(.caption2)
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.secondary)
                    Button {
                        showingSpeedPopover.toggle()
                    } label: {
                        HStack(spacing: 5) {
                            Circle()
                                .fill(hasLiveSpeed ? SemanticColors.statusLive : Color.secondary.opacity(0.4))
                                .frame(width: 7, height: 7)
                            Text(
                                hasLiveSpeed
                                    ? TokenVaneFormatters.formatTps(liveTps)
                                    : L10n.tr("overview.live_speed.idle", default: "空闲")
                            )
                            .font(.caption.weight(.semibold))
                            .tracking(VaneTypography.Tracking.label)
                            .rollingMetrics(liveTps)
                            .lineLimit(1)
                            if !speeds.isEmpty {
                                Image(systemName: "chevron.down")
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .liquidGlassControl(interactive: true)
                    }
                    .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                    .popover(isPresented: $showingSpeedPopover) {
                        liveSpeedPopoverContent(speeds: speeds, ov: ov)
                    }

                    if let avg = ov?.avgOutputTps, avg > 0 {
                        Text(L10n.trFormat("overview.tps_avg_sub", default: "今日均 %@", TokenVaneFormatters.formatTps(avg)))
                            .font(.caption2)
                            .tracking(VaneTypography.Tracking.compact)
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                    }
                }
            }

            LazyVGrid(
                columns: [
                    GridItem(.flexible(), spacing: dynamicTypeSize.isAccessibilitySize ? 12 : 16),
                    GridItem(.flexible(), spacing: dynamicTypeSize.isAccessibilitySize ? 12 : 16)
                ],
                alignment: .leading,
                spacing: 16
            ) {
                metricCells(ov: ov)
            }
        }
        .surfaceCard()
    }

    @ViewBuilder
    private func liveSpeedPopoverContent(speeds: [LiveModelSpeedDTO], ov: OverviewReportDTO?) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(L10n.tr("overview.live_speed.popover_title", default: "近期生成速率"))
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
            if speeds.isEmpty {
                Text(L10n.tr("overview.live_speed.popover_empty", default: "等待活跃生成"))
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(speeds) { item in
                    HStack(spacing: 8) {
                        Circle()
                            .fill(item.activityState == "active" ? SemanticColors.statusLive : SemanticColors.statusWarning)
                            .frame(width: 6, height: 6)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(item.modelId)
                                .font(.caption.weight(.medium))
                                .lineLimit(2)
                                .fixedSize(horizontal: false, vertical: true)
                            Text(TokenVaneFormatters.providerDisplayName(item.providerId))
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                        Spacer(minLength: 12)
                        Text(TokenVaneFormatters.formatTps(item.outputTps))
                            .font(.caption.weight(.semibold))
                            .tabularMetrics()
                    }
                }
            }
            if let peak = ov?.peakOutputTps, peak > 0 {
                HairlineDivider()
                HStack {
                    Text(L10n.tr("overview.live_speed.peak", default: "今日峰值"))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                    Spacer()
                    Text(TokenVaneFormatters.formatTps(peak))
                        .font(.caption2.weight(.semibold))
                        .tabularMetrics()
                }
            }
        }
        .padding(14)
        .frame(minWidth: 260, idealWidth: 320, maxWidth: 380)
        .presentationCompactAdaptation(.popover)
    }

    @ViewBuilder
    private func metricCells(ov: OverviewReportDTO?) -> some View {
        let rate = store.usdToCnyRate
        let cur = store.currency

        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("overview.metric.today_tokens", default: "今日 Tokens"))
                .font(.caption2)
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Text(TokenVaneFormatters.formatCompactTokens(ov?.todayTokens ?? 0))
                .font(.headline.weight(.semibold))
                .tracking(VaneTypography.Tracking.kpi)
                .rollingMetrics(ov?.todayTokens)
                .lineLimit(1)
            DeltaBadge(percent: ov?.todayTokensDeltaPct)
        }
        .frame(maxWidth: .infinity, alignment: .leading)

        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("overview.metric.cache_hit", default: "缓存命中"))
                .font(.caption2)
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Text(TokenVaneFormatters.formatPercent((ov?.todayCacheHitRatio ?? 0) * 100.0))
                .font(.headline.weight(.semibold))
                .tracking(VaneTypography.Tracking.kpi)
                .rollingMetrics(ov?.todayCacheHitRatio)
                .lineLimit(1)
            Text(
                L10n.trFormat(
                    "overview.cache_saved_sub",
                    default: "已省 %@",
                    TokenVaneFormatters.formatCurrency(ov?.todayCacheSavedMicroUsd ?? 0, currency: cur, rateString: rate)
                )
            )
            .font(.caption2)
            .tracking(VaneTypography.Tracking.compact)
            .tabularMetrics()
            .foregroundStyle(.secondary)
            .lineLimit(1)
        }
        .frame(maxWidth: .infinity, alignment: .leading)

        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("overview.metric.requests", default: "请求数"))
                .font(.caption2)
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Text(TokenVaneFormatters.formatExactInt(ov?.todayRequests ?? 0))
                .font(.headline.weight(.semibold))
                .tracking(VaneTypography.Tracking.kpi)
                .rollingMetrics(ov?.todayRequests)
                .lineLimit(1)
            Text(
                L10n.trFormat(
                    "overview.peak_tps_sub",
                    default: "峰值 %@",
                    TokenVaneFormatters.formatTps(ov?.peakOutputTps)
                )
            )
            .font(.caption2)
            .tracking(VaneTypography.Tracking.compact)
            .tabularMetrics()
            .foregroundStyle(.secondary)
            .lineLimit(1)
        }
        .frame(maxWidth: .infinity, alignment: .leading)

        let activeProviders = (ov?.providers ?? []).filter { $0.todayTokens > 0 || $0.periodTokens > 0 }.count
        let devicesCount = store.bootstrap?.syncedDevices.count ?? 0
        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("overview.metric.channels", default: "活跃服务"))
                .font(.caption2)
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Text(L10n.trFormat("overview.providers_active", default: "%lld 服务商", Int64(activeProviders)))
                .font(.headline.weight(.semibold))
                .tracking(VaneTypography.Tracking.kpi)
                .tabularMetrics()
                .lineLimit(1)
            Text(L10n.trFormat("overview.devices.count", default: "%lld 台", Int64(devicesCount)))
                .font(.caption2)
                .tracking(VaneTypography.Tracking.compact)
                .tabularMetrics()
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var intradayPulseCard: some View {
        let pulsePoints = (store.overview?.todayHourlyPulse.isEmpty == false
            ? store.overview?.todayHourlyPulse
            : store.overview?.series) ?? []
        let segments = buildPulseSegments(from: pulsePoints)

        return VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(L10n.tr("overview.pulse.title", default: "今日每小时用量"))
                    .font(.subheadline.weight(.semibold))
                    .tracking(VaneTypography.Tracking.title)
                Spacer()
                Text(L10n.tr("overview.pulse.granularity", default: "按小时"))
                    .font(.caption2)
                    .tracking(VaneTypography.Tracking.label)
                    .foregroundStyle(.secondary)
            }

            if segments.isEmpty {
                Text(L10n.tr("overview.pulse.waiting", default: "今日等待新记录"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 12)
            } else {
                Chart(segments) { seg in
                    BarMark(
                        x: .value(L10n.tr("chart.axis.time", default: "时间"), seg.date, unit: .hour),
                        y: .value(L10n.tr("chart.axis.tokens", default: "Tokens"), seg.tokens)
                    )
                    .cornerRadius(4)
                    .foregroundStyle(by: .value(L10n.tr("chart.axis.series", default: "类型"), seg.typeLabel))
                }
                .chartForegroundStyleScale([
                    "Input": TokenVaneFormatters.tokenTypeColor("input"),
                    "Output": TokenVaneFormatters.tokenTypeColor("output"),
                    "Cache Read": TokenVaneFormatters.tokenTypeColor("cache_read"),
                    "Cache Write": TokenVaneFormatters.tokenTypeColor("cache_write")
                ])
                .chartLegend(position: .bottom, alignment: .leading)
                .chartXAxis {
                    AxisMarks(values: .stride(by: .hour, count: 4)) { value in
                        AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5))
                            .foregroundStyle(SemanticColors.hairline)
                        AxisValueLabel {
                            if let d = value.as(Date.self) {
                                Text(TokenVaneFormatters.formatChartAxisDate(d, subDay: true))
                                    .font(.caption2)
                                    .tracking(VaneTypography.Tracking.compact)
                                    .tabularMetrics()
                            }
                        }
                    }
                }
                .chartYAxis {
                    AxisMarks(position: .trailing) { value in
                        AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5))
                            .foregroundStyle(SemanticColors.hairline)
                        AxisValueLabel {
                            if let v = value.as(Double.self) {
                                Text(TokenVaneFormatters.formatCompactTokens(Int64(v)))
                                    .font(.caption2)
                                    .tracking(VaneTypography.Tracking.compact)
                                    .tabularMetrics()
                            }
                        }
                    }
                }
                .frame(height: 156)
            }
        }
        .surfaceCard()
    }

    private func buildPulseSegments(from points: [TimeBucketPointDTO]) -> [IntradayPulseSegment] {
        var out: [IntradayPulseSegment] = []
        for p in points {
            let date = Date(timeIntervalSince1970: Double(p.bucketStartMs) / 1000.0)
            if p.inputTokens > 0 {
                out.append(IntradayPulseSegment(bucketStartMs: p.bucketStartMs, date: date, typeKey: "input", typeLabel: "Input", tokens: Double(p.inputTokens)))
            }
            let effOut = p.outputTokens + p.reasoningTokens
            if effOut > 0 {
                out.append(IntradayPulseSegment(bucketStartMs: p.bucketStartMs, date: date, typeKey: "output", typeLabel: "Output", tokens: Double(effOut)))
            }
            if p.cacheReadTokens > 0 {
                out.append(IntradayPulseSegment(bucketStartMs: p.bucketStartMs, date: date, typeKey: "cache_read", typeLabel: "Cache Read", tokens: Double(p.cacheReadTokens)))
            }
            if p.cacheWriteTokens > 0 {
                out.append(IntradayPulseSegment(bucketStartMs: p.bucketStartMs, date: date, typeKey: "cache_write", typeLabel: "Cache Write", tokens: Double(p.cacheWriteTokens)))
            }
        }
        return out
    }

    private var sharesBreakdownCard: some View {
        let providers = store.overview?.providerShares ?? []
        let models = store.overview?.topModelShares ?? []
        let segments = providers.prefix(6).map {
            ShareBarSegment(
                id: $0.key,
                label: $0.label,
                sharePercent: shareMetric == .tokens ? $0.tokenSharePercent : $0.costSharePercent,
                color: TokenVaneFormatters.providerColor($0.key)
            )
        }

        return VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text(L10n.tr("overview.shares.today", default: "今日分布"))
                    .font(.subheadline.weight(.semibold))
                    .tracking(VaneTypography.Tracking.title)
                Spacer()
                CapsuleSegmentedControl(
                    options: OverviewShareMetric.allCases,
                    selection: $shareMetric,
                    style: .contained
                ) { $0.title }
            }

            InlineShareBar(segments: segments, height: 7)

            if providers.isEmpty {
                Text(L10n.tr("overview.shares.waiting", default: "等待数据"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 4)
            } else {
                HStack(alignment: .top, spacing: 18) {
                    VStack(alignment: .leading, spacing: 9) {
                        Text(L10n.tr("overview.shares.by_provider", default: "服务商"))
                            .font(.caption2.weight(.medium))
                            .tracking(VaneTypography.Tracking.label)
                            .foregroundStyle(.secondary)
                        ForEach(providers.prefix(5)) { item in
                            let pct = shareMetric == .tokens ? item.tokenSharePercent : item.costSharePercent
                            HStack(spacing: 6) {
                                Circle()
                                    .fill(TokenVaneFormatters.providerColor(item.key))
                                    .frame(width: 7, height: 7)
                                Text(item.label)
                                    .font(.caption)
                                    .lineLimit(1)
                                Spacer(minLength: 4)
                                Text(TokenVaneFormatters.formatPercent(pct))
                                    .font(.caption)
                                    .tabularMetrics()
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)

                    VStack(alignment: .leading, spacing: 9) {
                        Text(L10n.tr("overview.shares.top_models", default: "Top 模型"))
                            .font(.caption2.weight(.medium))
                            .tracking(VaneTypography.Tracking.label)
                            .foregroundStyle(.secondary)
                        ForEach(models.prefix(5)) { item in
                            HStack(spacing: 6) {
                                Text(item.label)
                                    .font(.caption)
                                    .lineLimit(1)
                                Spacer(minLength: 4)
                                Text(
                                    shareMetric == .tokens
                                        ? TokenVaneFormatters.formatCompactTokens(item.tokens)
                                        : TokenVaneFormatters.formatCurrency(item.costMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)
                                )
                                .font(.caption)
                                .tabularMetrics()
                                .foregroundStyle(.secondary)
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
        .surfaceCard()
    }

    private var syncedDevicesPulseCard: some View {
        let devices = store.bootstrap?.syncedDevices ?? []
        return VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(L10n.tr("overview.devices.title", default: "同步设备"))
                    .font(.subheadline.weight(.semibold))
                    .tracking(VaneTypography.Tracking.title)
                Spacer()
                Text(L10n.trFormat("overview.devices.count", default: "%lld 台", Int64(devices.count)))
                    .font(.caption2)
                    .tracking(VaneTypography.Tracking.label)
                    .tabularMetrics()
                    .foregroundStyle(.secondary)
            }

            if devices.isEmpty {
                Text(L10n.tr("overview.devices.waiting", default: "等待设备同步"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(devices) { dev in
                    HStack(spacing: 10) {
                        Circle()
                            .fill(dev.todayTokens > 0 ? SemanticColors.statusLive : Color.secondary.opacity(0.4))
                            .frame(width: 7, height: 7)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(dev.deviceName)
                                .font(.subheadline.weight(.medium))
                            Text(
                                L10n.trFormat(
                                    "overview.devices.last_active",
                                    default: "活跃 · %@",
                                    TokenVaneFormatters.formatRelativeSync(atMs: dev.lastActivityMs)
                                )
                            )
                            .font(.caption2)
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                        }
                        Spacer()
                        VStack(alignment: .trailing, spacing: 3) {
                            Text(TokenVaneFormatters.formatCurrency(dev.todayCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))
                                .font(.subheadline.weight(.medium))
                                .rollingMetrics(dev.todayCostMicroUsd)
                            Text(
                                L10n.trFormat(
                                    "overview.devices.today_prefix",
                                    default: "今日 %@",
                                    TokenVaneFormatters.formatCompactTokens(dev.todayTokens)
                                )
                            )
                            .font(.caption2)
                            .rollingMetrics(dev.todayTokens)
                            .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 5)
                    if dev.id != devices.last?.id {
                        HairlineDivider()
                    }
                }
            }
        }
        .surfaceCard()
    }

    private var providerSummaryCard: some View {
        let rows = (store.overview?.providers ?? [])
            .filter { $0.todayTokens > 0 || $0.monthTokens > 0 }
        return VStack(alignment: .leading, spacing: 12) {
            Text(L10n.tr("overview.providers.title", default: "服务商花费"))
                .font(.subheadline.weight(.semibold))
                .tracking(VaneTypography.Tracking.title)
            if rows.isEmpty {
                Text(L10n.tr("overview.shares.waiting", default: "等待数据"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(rows) { row in
                    HStack(spacing: 10) {
                        Circle()
                            .fill(TokenVaneFormatters.providerColor(row.providerId))
                            .frame(width: 8, height: 8)
                        VStack(alignment: .leading, spacing: 3) {
                            HStack(spacing: 6) {
                                Text(TokenVaneFormatters.providerDisplayName(row.providerId))
                                    .font(.subheadline.weight(.medium))
                                    .lineLimit(1)
                                    .layoutPriority(1)
                                if let label = row.activeWindowLabel, let pct = row.activeWindowUsedPercent {
                                    let severityColor = TokenVaneFormatters.quotaSeverityColor(usedPercent: pct)
                                    Text("\(TokenVaneFormatters.formatWindowLabel(label)) \(TokenVaneFormatters.formatRemainingPercent(fromUsed: pct, decimals: 0))")
                                        .font(.caption2.weight(.medium))
                                        .tabularMetrics()
                                        .lineLimit(1)
                                        .minimumScaleFactor(0.85)
                                        .foregroundStyle(severityColor)
                                        .padding(.horizontal, 7)
                                        .padding(.vertical, 2)
                                        .background(severityColor.opacity(0.11), in: Capsule(style: .continuous))
                                }
                            }
                            Text("今日 \(TokenVaneFormatters.formatCompactTokens(row.todayTokens)) · 本月 \(TokenVaneFormatters.formatCompactTokens(row.monthTokens))")
                                .font(.caption2)
                                .rollingMetrics(row.todayTokens)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        VStack(alignment: .trailing, spacing: 3) {
                            Text(TokenVaneFormatters.formatCurrency(row.todayCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))
                                .font(.subheadline.weight(.medium))
                                .rollingMetrics(row.todayCostMicroUsd)
                            Text("本月 \(TokenVaneFormatters.formatCurrency(row.monthCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))")
                                .font(.caption2)
                                .rollingMetrics(row.monthCostMicroUsd)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 5)
                    if row.id != rows.last?.id {
                        HairlineDivider()
                    }
                }
            }
        }
        .surfaceCard()
    }

    private var topQuotasCard: some View {
        let sorted = (store.bootstrap?.mergedSubscriptions ?? [])
            .sorted { $0.usedPercent > $1.usedPercent }
        return VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text(L10n.tr("overview.quotas.title", default: "订阅配额"))
                    .font(.subheadline.weight(.semibold))
                    .tracking(VaneTypography.Tracking.title)
                Spacer()
                Button(L10n.tr("overview.quotas.all", default: "全部")) {
                    store.selectedTab = .quotas
                }
                .font(.caption.weight(.medium))
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(store.themeAccentColor)
            }

            if sorted.isEmpty {
                Text(L10n.tr("overview.quotas.waiting", default: "配额待同步"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(sorted.prefix(3)) { sub in
                    VStack(alignment: .leading, spacing: 7) {
                        HStack {
                            Text("\(sub.planName) · \(TokenVaneFormatters.formatWindowLabel(sub.windowLabel))")
                                .font(.caption.weight(.medium))
                            Text("(\(sub.deviceDisplayName))")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                            Spacer()
                            Text(TokenVaneFormatters.formatRemainingPercent(fromUsed: sub.usedPercent, decimals: 1))
                                .font(.caption.weight(.semibold))
                                .rollingMetrics(sub.usedPercent)
                                .foregroundStyle(TokenVaneFormatters.quotaSeverityColor(usedPercent: sub.usedPercent))
                        }
                        LinearProgressStrip(
                            progressPercent: TokenVaneFormatters.remainingPercent(fromUsed: sub.usedPercent),
                            tint: TokenVaneFormatters.quotaSeverityColor(usedPercent: sub.usedPercent)
                        )
                        HStack {
                            Text(
                                sub.source == "official_header" || sub.source == "official_api" || sub.source == "official_cli" || sub.source == "official_log_snapshot"
                                    ? L10n.tr("overview.quotas.source.official", default: "官方")
                                    : L10n.tr("overview.quotas.source.estimated", default: "推算")
                            )
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                            Spacer()
                            QuotaCountdownText(
                                resetsAtMs: sub.resetsAtMs,
                                activePrefix: L10n.tr("overview.quotas.reset_prefix", default: "重置 · ")
                            )
                            .font(.caption2)
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 5)
                    if sub.id != sorted.prefix(3).last?.id {
                        HairlineDivider()
                    }
                }
            }
        }
        .surfaceCard()
    }
}
