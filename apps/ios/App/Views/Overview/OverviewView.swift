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
    @State private var wide = false
    @State private var showIdle = false
    @State private var pulseDimension = StackDimensionDTO.provider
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
                    let layout = wide && dynamicTypeSize < .xxLarge
                        ? AnyLayout(HStackLayout(alignment: .top, spacing: 14))
                        : AnyLayout(VStackLayout(alignment: .leading, spacing: 14))
                    layout {
                        heroMetricsCard
                        intradayPulseCard
                    }
                    if let sessions = store.overview?.activeSessions, !sessions.isEmpty {
                        RecentActivityCard(sessions: sessions, currency: store.currency, rate: store.usdToCnyRate)
                    }
                    topQuotasCard
                    sharesBreakdownCard
                    syncedDevicesPulseCard
                    if !(store.overview?.providers.isEmpty ?? true) {
                        providerSummaryCard
                    }
                }
            }
            .padding(.horizontal, 11)
            .padding(.top, 12)
            .padding(.bottom, 28)
        }
        .onGeometryChange(for: Bool.self) { $0.size.width >= 780 } action: { wide = $0 }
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
        let speeds = ov?.liveModelSpeeds ?? []
        let hasLiveSpeed = !speeds.isEmpty && (ov?.latestOutputTps ?? 0) > 0
        let liveTps: Double? = hasLiveSpeed ? ov?.latestOutputTps : nil
        let largeText = dynamicTypeSize >= .xxLarge
        let heroLayout = largeText
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 12))
            : AnyLayout(HStackLayout(alignment: .top, spacing: 12))

        return VStack(alignment: .leading, spacing: 18) {
            heroLayout {
                VStack(alignment: .leading, spacing: 6) {
                    Text(L10n.tr("overview.hero.today_tokens", default: "今日 Token 消耗"))
                        .font(.subheadline.weight(.medium))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.secondary)

                    // The change moves below the number before the number loses its unit.
                    ViewThatFits(in: .horizontal) {
                        HStack(alignment: .firstTextBaseline, spacing: 10) {
                            heroTokens(ov)
                            heroDelta(ov)
                        }
                        VStack(alignment: .leading, spacing: 6) {
                            heroTokens(ov)
                            heroDelta(ov)
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)

                VStack(alignment: largeText ? .leading : .trailing, spacing: 5) {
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
                            .minimumScaleFactor(0.7)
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

            HairlineDivider()
            LazyVGrid(
                columns: Array(repeating: GridItem(.flexible(), spacing: 16), count: dynamicTypeSize.isAccessibilitySize ? 1 : 2),
                alignment: .leading,
                spacing: 16
            ) {
                metricCells(ov: ov)
            }
        }
        .surfaceCard()
    }

    private func heroTokens(_ ov: OverviewReportDTO?) -> some View {
        Text(TokenVaneFormatters.formatCompactTokens(ov?.todayTokens ?? 0))
            .font(.system(size: 32, weight: .bold))
            .tracking(VaneTypography.Tracking.kpi)
            .rollingMetrics(ov?.todayTokens)
            .lineLimit(1)
            .minimumScaleFactor(0.7)
            .accessibilityIdentifier("overview.totalTokens")
    }

    private func heroDelta(_ ov: OverviewReportDTO?) -> some View {
        DeltaBadge(percent: ov?.todayTokensDeltaPct, prefix: "", style: .pill)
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
            Text(L10n.tr("overview.metric.today_cost", default: "今日等效费用"))
                .font(.caption2)
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Text(TokenVaneFormatters.formatCurrency(ov?.todayCostMicroUsd ?? 0, currency: cur, rateString: rate))
                .font(.headline.weight(.semibold))
                .tracking(VaneTypography.Tracking.kpi)
                .rollingMetrics(ov?.todayCostMicroUsd)
                .lineLimit(1)
                .minimumScaleFactor(0.7)
            DeltaBadge(percent: ov?.todayCostDeltaPct)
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
        let dayStart = pulsePoints.first.map { Date(timeIntervalSince1970: Double($0.bucketStartMs) / 1000) }
            ?? Calendar.current.startOfDay(for: Date())
        let segments = pulseDimension == .tokenType ? buildPulseSegments(from: pulsePoints) : groupedPulse
        let labels = segments.reduce(into: [String]()) { result, segment in
            if !result.contains(segment.typeLabel) { result.append(segment.typeLabel) }
        }
        let colors = labels.enumerated().map { index, label in
            let key = segments.first { $0.typeLabel == label }?.typeKey ?? label
            if key == "__rest" { return Color.gray }
            return TokenVaneFormatters.seriesColor(dimensionKey: pulseDimension.rawValue, seriesKey: key, index: index)
        }

        return VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(L10n.tr("overview.pulse.title", default: "今日每小时用量"))
                    .font(.subheadline.weight(.semibold))
                    .tracking(VaneTypography.Tracking.title)
                Spacer()
                Picker(L10n.tr("overview.pulse.group", default: "分组"), selection: $pulseDimension) {
                    ForEach(StackDimensionDTO.allCases, id: \.self) { value in
                        Text(value.label).tag(value)
                    }
                }
                .pickerStyle(.menu)
                .font(.caption)
                .accessibilityIdentifier("overview.pulseGroup")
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
                .chartXScale(domain: dayStart...dayStart.addingTimeInterval(86_400))
                .chartForegroundStyleScale(domain: labels, range: colors)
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

    private var groupedPulse: [IntradayPulseSegment] {
        let byModel = pulseDimension == .model
        let series = (byModel ? store.overview?.todayHourlyModelSeries : store.overview?.todayHourlyProviderSeries) ?? []
        var result = [IntradayPulseSegment]()
        var other = [Int64: Double]()
        for (index, item) in series.filter({ $0.totalTokens > 0 }).enumerated() {
            let label = byModel ? (item.label.isEmpty ? item.key : item.label)
                                : TokenVaneFormatters.providerDisplayName(item.key)
            for point in item.points {
                let ms = point.bucketStartMs
                if byModel && index >= 6 {
                    other[ms, default: 0] += Double(point.tokens)
                } else {
                    result.append(IntradayPulseSegment(bucketStartMs: ms, date: Date(timeIntervalSince1970: Double(ms) / 1000),
                                                       typeKey: item.key, typeLabel: label, tokens: Double(point.tokens)))
                }
            }
        }
        for ms in other.keys.sorted() {
            result.append(IntradayPulseSegment(bucketStartMs: ms, date: Date(timeIntervalSince1970: Double(ms) / 1000),
                                               typeKey: "__rest", typeLabel: L10n.tr("overview.pulse.other", default: "其他"),
                                               tokens: other[ms] ?? 0))
        }
        return result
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
                            Text(TokenVaneFormatters.formatCompactTokens(dev.todayTokens))
                                .font(.subheadline.weight(.medium))
                                .rollingMetrics(dev.todayTokens)
                            Text(
                                L10n.trFormat(
                                    "overview.devices.today_prefix",
                                    default: "今日 %@",
                                    TokenVaneFormatters.formatCurrency(dev.todayCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)
                                )
                            )
                            .font(.caption2)
                            .rollingMetrics(dev.todayCostMicroUsd)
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
        let all = store.overview?.providers ?? []
        let active = all.filter { $0.todayTokens > 0 || $0.monthTokens > 0 || $0.activeWindowUsedPercent != nil || $0.lastError?.isEmpty == false }
        let rows = showIdle || active.isEmpty ? all : active
        return VStack(alignment: .leading, spacing: 12) {
            Text(L10n.tr("overview.providers.title", default: "服务商用量"))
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
                            if let error = row.lastError, !error.isEmpty {
                                Text(error).font(.caption2).foregroundStyle(SemanticColors.statusDanger)
                                    .lineLimit(2)
                            }
                            Text("今日 \(TokenVaneFormatters.formatCurrency(row.todayCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)) · 本月 \(TokenVaneFormatters.formatCurrency(row.monthCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))")
                                .font(.caption2)
                                .rollingMetrics(row.todayCostMicroUsd)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        VStack(alignment: .trailing, spacing: 3) {
                            Text(TokenVaneFormatters.formatCompactTokens(row.todayTokens))
                                .font(.subheadline.weight(.medium))
                                .rollingMetrics(row.todayTokens)
                            Text("本月 \(TokenVaneFormatters.formatCompactTokens(row.monthTokens))")
                                .font(.caption2)
                                .rollingMetrics(row.monthTokens)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 5)
                    if row.id != rows.last?.id {
                        HairlineDivider()
                    }
                }
            }
            if !active.isEmpty && all.count > active.count {
                Button(showIdle ? L10n.tr("overview.collapse", default: "收起")
                       : L10n.trFormat("overview.providers.idle", default: "显示 %lld 个闲置服务商", Int64(all.count - active.count))) {
                    showIdle.toggle()
                }
                .font(.caption.weight(.medium))
            }
        }
        .surfaceCard()
    }

    private var topQuotasCard: some View {
        let subscriptions = store.selectedDeviceId.map { device in
            (store.bootstrap?.remoteSubscriptions ?? []).filter { $0.deviceId == device }
        } ?? store.bootstrap?.mergedSubscriptions ?? []
        let sorted = subscriptions.filter { store.selectedProviderId == nil || $0.providerId == store.selectedProviderId }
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
                .foregroundStyle(.tint)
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
