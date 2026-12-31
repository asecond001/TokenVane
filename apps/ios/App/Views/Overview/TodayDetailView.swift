import Charts
import SwiftUI

struct IntradayPulseSegment: Identifiable {
    let bucketStartMs: Int64
    let typeKey: String
    let typeLabel: String
    let providerId: String?
    let tokens: Double

    init(
        bucketStartMs: Int64,
        typeKey: String,
        typeLabel: String,
        providerId: String? = nil,
        tokens: Double
    ) {
        self.bucketStartMs = bucketStartMs
        self.typeKey = typeKey
        self.typeLabel = typeLabel
        self.providerId = providerId
        self.tokens = tokens
    }

    var date: Date { Date(timeIntervalSince1970: Double(bucketStartMs) / 1000) }
    var id: String { "\(bucketStartMs)::\(typeKey)" }

    /// Hourly usage split by provider or model; models past the sixth are combined.
    static func grouped(_ report: OverviewReportDTO?, by dimension: StackDimensionDTO) -> [IntradayPulseSegment] {
        let byModel = dimension == .model
        return grouped((byModel ? report?.todayHourlyModelSeries : report?.todayHourlyProviderSeries) ?? [], byModel: byModel)
    }

    static func grouped(_ series: [TrendSeriesDTO], byModel: Bool) -> [IntradayPulseSegment] {
        var result = [IntradayPulseSegment]()
        var other = [Int64: Double]()
        for (index, item) in series.filter({ $0.totalTokens > 0 }).enumerated() {
            let label = byModel ? (item.label.isEmpty ? item.key : item.label)
                                : TokenVaneFormatters.providerDisplayName(item.key)
            for point in item.points {
                if byModel && index >= 6 {
                    other[point.bucketStartMs, default: 0] += Double(point.tokens)
                } else {
                    result.append(IntradayPulseSegment(bucketStartMs: point.bucketStartMs, typeKey: item.key,
                                                       typeLabel: label, providerId: item.providerId,
                                                       tokens: Double(point.tokens)))
                }
            }
        }
        for ms in other.keys.sorted() {
            result.append(IntradayPulseSegment(bucketStartMs: ms, typeKey: "__rest",
                                               typeLabel: L10n.tr("overview.pulse.other", default: "其他"),
                                               tokens: other[ms] ?? 0))
        }
        return result
    }

    /// Each series once, in drawing order, with its color.
    static func legend(_ segments: [IntradayPulseSegment], dimension: StackDimensionDTO) -> [(label: String, color: Color)] {
        var seen = Set<String>()
        let unique = segments.filter { seen.insert($0.typeLabel).inserted }
        let modelColors: [String: Color] = dimension == .model
            ? TokenVaneFormatters.modelSeriesColors(
                unique.filter { $0.typeKey != "__rest" }.map { (key: $0.typeKey, providerId: $0.providerId) }
            )
            : [:]
        return unique.enumerated().map { index, segment in
            if segment.typeKey == "__rest" {
                return (segment.typeLabel, TokenVaneFormatters.otherSeriesColor)
            }
            if dimension == .model, let color = modelColors[segment.typeKey] {
                return (segment.typeLabel, color)
            }
            return (segment.typeLabel, TokenVaneFormatters.seriesColor(
                dimensionKey: dimension.rawValue,
                seriesKey: segment.typeKey,
                index: index,
                providerId: segment.providerId
            ))
        }
    }
}

/// Everything about today that does not fit in one glance.
struct TodayDetailView: View {
    private static let posixLocale = Locale(identifier: "en_US_POSIX")
    let store: AppStore
    @State private var dimension = StackDimensionDTO.provider

    var body: some View {
        let report = store.overview
        PageScroll(store: store) {
            if store.todayIsUnknown {
                EmptyPage(icon: "clock", title: store.todayUnknownReason, message: "") { EmptyView() }
            } else {
                Group { sections(report) }
                    .faded(unless: store.overviewIsCurrent, store)
            }
        }
        .navigationTitle(L10n.tr("today.title", default: "今日用量与速率"))
        .navigationBarTitleDisplayMode(.inline)
    }

    @ViewBuilder
    private func sections(_ report: OverviewReportDTO?) -> some View {
        PageSection(L10n.tr("overview.pulse.title", default: "每小时用量")) {
            Picker(L10n.tr("overview.pulse.group", default: "分组"), selection: $dimension) {
                ForEach(StackDimensionDTO.allCases, id: \.self) { Text($0.label).tag($0) }
            }
            .pickerStyle(.menu)
            .accessibilityIdentifier("overview.pulseGroup")
        } content: {
            chart
        }

        PageSection(L10n.tr("today.usage", default: "用量")) {
            CardList {
                ValueRow(title: L10n.tr("overview.metric.requests", default: "请求数"),
                         value: TokenVaneFormatters.formatExactInt(report?.todayRequests ?? 0))
                ValueRow(title: L10n.tr("models.sort.cost", default: "等效费用"),
                         detail: change(report?.todayCostDeltaPct),
                         value: store.money(report?.todayCostMicroUsd ?? 0))
                ValueRow(title: L10n.tr("overview.metric.cache_hit", default: "缓存命中"),
                         value: TokenVaneFormatters.formatPercent((report?.todayCacheHitRatio ?? 0) * 100))
            }
        }

        PageSection(L10n.tr("today.speed", default: "生成速率")) {
            CardList {
                let live = (report?.liveModelSpeeds.isEmpty == false && (report?.latestOutputTps ?? 0) > 0) ? report?.latestOutputTps : nil
                ValueRow(title: L10n.tr("overview.metric.tps_live", default: "当前"),
                         value: live.map { TokenVaneFormatters.formatTps($0) } ?? L10n.tr("overview.live_speed.idle", default: "空闲"))
                ValueRow(title: L10n.tr("today.speed.mean", default: "今日平均"), value: speed(report?.avgOutputTps))
                ValueRow(title: L10n.tr("overview.live_speed.peak", default: "今日峰值"), value: speed(report?.peakOutputTps))
            }
        }

        if let speeds = report?.liveModelSpeeds, !speeds.isEmpty {
            PageSection(L10n.tr("overview.live_speed.popover_title", default: "近期各模型速率")) {
                CardList {
                    ForEach(speeds) { item in
                        ValueRow(title: item.modelId,
                                 detail: TokenVaneFormatters.providerDisplayName(item.providerId),
                                 value: TokenVaneFormatters.formatTps(item.outputTps),
                                 dot: item.activityState == "active" ? SemanticColors.statusLive : Color.secondary.opacity(0.5))
                    }
                }
            }
        }
    }

    private func speed(_ value: Double?) -> String {
        guard let value, value > 0 else { return "—" }
        return TokenVaneFormatters.formatTps(value)
    }

    private func change(_ percent: Double?) -> String? {
        guard let percent, percent.isFinite else { return nil }
        return "\(L10n.tr("delta.vs_yesterday", default: "较昨日同期")) \(String(format: "%+.1f%%", locale: Self.posixLocale, percent))"
    }

    @ViewBuilder
    private var chart: some View {
        let points = store.overview?.todayHourlyPulse ?? []
        let start = points.first.map { Date(timeIntervalSince1970: Double($0.bucketStartMs) / 1000) }
            ?? Calendar.current.startOfDay(for: Date())
        let segments = dimension == .tokenType
            ? tokenTypeSegments(points) : IntradayPulseSegment.grouped(store.overview, by: dimension)
        let legend = IntradayPulseSegment.legend(segments, dimension: dimension)
        if segments.isEmpty {
            Text(L10n.tr("overview.pulse.waiting", default: "今天还没有用量"))
                .foregroundStyle(SemanticColors.textSecondary)
                .padding(.vertical, 24)
        } else {
            Chart(segments) { segment in
                BarMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), segment.date, unit: .hour),
                    y: .value(L10n.tr("chart.axis.tokens", default: "Tokens"), segment.tokens),
                    width: .ratio(0.64)
                )
                .cornerRadius(2)
                .foregroundStyle(by: .value(L10n.tr("chart.axis.series", default: "系列"), segment.typeLabel))
            }
            .chartXScale(domain: start...start.addingTimeInterval(86_400))
            .chartForegroundStyleScale(domain: legend.map(\.label), range: legend.map(\.color))
            .chartLegend(position: .bottom, alignment: .leading, spacing: 16)
            .chartXAxis {
                AxisMarks(values: .stride(by: .hour, count: 6)) { value in
                    AxisValueLabel {
                        if let date = value.as(Date.self) {
                            Text(TokenVaneFormatters.formatChartAxisDate(date, subDay: true)).font(.caption)
                        }
                    }
                }
            }
            .chartYAxis {
                AxisMarks(position: .trailing, values: .automatic(desiredCount: 3)) { value in
                    AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5)).foregroundStyle(SemanticColors.hairline)
                    AxisValueLabel {
                        if let tokens = value.as(Double.self) {
                            Text(TokenVaneFormatters.formatCompactTokens(Int64(tokens))).font(.caption)
                        }
                    }
                }
            }
            .frame(height: 230)
        }
    }

    private func tokenTypeSegments(_ points: [TimeBucketPointDTO]) -> [IntradayPulseSegment] {
        points.flatMap { point in
            [("input", "Input", point.inputTokens),
             ("output", "Output", point.outputTokens + point.reasoningTokens),
             ("cache_read", "Cache Read", point.cacheReadTokens),
             ("cache_write", "Cache Write", point.cacheWriteTokens)]
                .filter { $0.2 > 0 }
                .map { IntradayPulseSegment(bucketStartMs: point.bucketStartMs, typeKey: $0.0, typeLabel: $0.1, tokens: Double($0.2)) }
        }
    }
}
