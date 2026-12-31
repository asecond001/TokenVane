import Charts
import SwiftUI
import UIKit

private struct FlatTrendPoint: Identifiable {
    let seriesKey: String
    let seriesLabel: String
    /// Points of one line that belong together; a new run starts after buckets without a value.
    var run = 0
    let date: Date
    let bucketMs: Int64
    let value: Double
    let tokens: Int64
    let costMicroUsd: Int64
    let requests: Int64

    var id: String { "\(seriesKey)::\(bucketMs)" }

}

private struct PreviousOverlayPoint: Identifiable {
    var run = 0
    let date: Date
    let bucketMs: Int64
    let value: Double

    var id: Int64 { bucketMs }
}

private struct SeriesScaleEntry {
    let key: String
    let label: String
    let color: Color
}

private struct TrendBucketSeriesItem: Identifiable {
    let key: String
    let label: String
    let color: Color
    let value: Double

    var id: String { key }
}

private struct TrendBucketBreakdown {
    let tokens: Int64
    let costMicroUsd: Int64
    let requests: Int64
    let previousValue: Double?
    let previousBucketMs: Int64?
    /// Largest series first; everything that does not fit the callout is summed into `othersValue`.
    let items: [TrendBucketSeriesItem]
    let othersCount: Int
    let othersValue: Double?
}

private struct TrendsChartRenderKey: Equatable {
    let dataRevision: Int
    let granularity: TrendGranularityDTO
    let dimension: StackDimensionDTO
    let metric: TrendMetricMode
    let chartStyle: TrendChartStyleMode
    let comparePrevious: Bool
    let timeRange: TimeRangePreset
    let focusedSeriesKey: String?
    let currency: String
    let usdToCnyRate: String
}

private struct DashedRule: View {
    let width: CGFloat

    var body: some View {
        Path { path in
            path.move(to: CGPoint(x: 0, y: 1))
            path.addLine(to: CGPoint(x: width, y: 1))
        }
        .stroke(style: StrokeStyle(lineWidth: 1.5, dash: [4, 3]))
        .frame(width: width, height: 2)
    }
}

private struct TrendsChartModel {
    let flatPoints: [FlatTrendPoint]
    let activePointByBucket: [Int64: [FlatTrendPoint]]
    let overlayPoints: [PreviousOverlayPoint]
    let scaleEntries: [SeriesScaleEntry]
    let activeScaleEntries: [SeriesScaleEntry]
    let colorByKey: [String: Color]
    let domainRange: ClosedRange<Date>
    let tickDates: [Date]
    let stepSec: TimeInterval
    let stepMs: Int64
    let isSubDay: Bool
    let buckets: [Int64]
    let bucketBreakdownByMs: [Int64: TrendBucketBreakdown]

    static let empty = TrendsChartModel(
        flatPoints: [],
        activePointByBucket: [:],
        overlayPoints: [],
        scaleEntries: [],
        activeScaleEntries: [],
        colorByKey: [:],
        domainRange: Date()...Date().addingTimeInterval(3600),
        tickDates: [],
        stepSec: 3600,
        stepMs: 3_600_000,
        isSubDay: false,
        buckets: [],
        bucketBreakdownByMs: [:]
    )
}

/// How usage moved over the chosen range, and which provider or model moved it.
public struct AnalyticsView: View {
    private static let posixLocale = Locale(identifier: "en_US_POSIX")
    @Bindable var store: AppStore
    @Environment(\.dynamicTypeSize) private var textSize
    @State private var showsAllSeries = false
    @State private var chartModel: TrendsChartModel = .empty

    public init(store: AppStore) {
        self.store = store
    }

    /// Hit rates cannot be stacked, so they are always drawn as lines.
    private var chartStyle: TrendChartStyleMode {
        store.trendMetric == .cacheHit ? .line : store.trendChartStyle
    }

    private var comparesPrevious: Bool {
        store.comparePreviousPeriod && store.timeRange.supportsPreviousComparison
    }

    private var trendsRenderKey: TrendsChartRenderKey {
        TrendsChartRenderKey(
            dataRevision: store.trendsDataRevision,
            granularity: store.trendGranularity,
            dimension: store.trendDimension,
            metric: store.trendMetric,
            chartStyle: chartStyle,
            comparePrevious: store.comparePreviousPeriod,
            timeRange: store.timeRange,
            focusedSeriesKey: store.focusedSeriesKey,
            currency: store.currency,
            usdToCnyRate: store.usdToCnyRate
        )
    }

    public var body: some View {
        let rows = store.trends?.comparisons ?? []
        PageScroll(store: store) {
            PageNotices(store: store)
            TimeRangeControlBar(store: store)

            if store.trends == nil {
                if store.lastErrorMessage == nil {
                    ProgressView().frame(maxWidth: .infinity, minHeight: 240)
                }
            } else {
                Group {
                    if !rows.contains(where: { $0.currentTokens > 0 || $0.requests > 0 }) {
                        NoUsageView(store: store)
                    } else {
                        VStack(alignment: .leading, spacing: 0) {
                            summary(rows)
                            TrendsInteractiveChart(
                                model: chartModel,
                                dataRevision: store.trendsDataRevision,
                                chartStyle: chartStyle,
                                metric: store.trendMetric,
                                comparesPrevious: comparesPrevious,
                                currency: store.currency,
                                usdToCnyRate: store.usdToCnyRate,
                                accentColor: store.themeAccentColor,
                                othersColor: Self.othersColor
                            )
                            .padding(.top, 26)
                            if comparesPrevious && !chartModel.overlayPoints.isEmpty {
                                previousLegend.padding(.top, 10)
                            }
                            if store.trendGranularity == .fifteenMinutes, store.trends?.effectiveGranularity == .hourly {
                                Text(L10n.tr("trends.hourly_only", default: "同步来的数据最细到小时，已按小时显示"))
                                    .font(.footnote)
                                    .foregroundStyle(SemanticColors.textSecondary)
                                    .padding(.top, 10)
                            }
                        }
                        breakdown(rows)
                    }
                }
                .faded(unless: store.trendsAreCurrent, store)
            }

            CardList {
                PageLink(ValueRow(
                    title: L10n.tr("stats.title", default: "用量统计"),
                    detail: L10n.tr("stats.subtitle", default: "年度活跃、费用构成与按日明细")
                )) { UsageStatsView(store: store) }
                .accessibilityIdentifier("analytics.stats")
            }
        }
        .toolbar { ToolbarItem(placement: .topBarTrailing) { optionsMenu } }
        .scopeFilter(store)
        .onAppear { store.selectedAnalyticsSubMode = .trends }
        .task { await store.ensureAnalyticsSubModeLoaded(.trends) }
        .onChange(of: trendsRenderKey, initial: true) { _, nextKey in
            // A focused series can be missing from the next range; fall back to all of them.
            if let focused = nextKey.focusedSeriesKey, let report = store.trends,
               !report.comparisons.contains(where: { $0.key == focused }) {
                store.focusedSeriesKey = nil
            }
            chartModel = buildTrendsChartModel(from: nextKey)
        }
    }

    // MARK: - Headline

    private func summary(_ rows: [TrendComparisonRowDTO]) -> some View {
        let focused = rows.first { $0.key == store.focusedSeriesKey }
        let scope = focused.map { [$0] } ?? rows
        return VStack(alignment: .leading, spacing: 0) {
            Menu {
                Picker(L10n.tr("trends.metric", default: "指标"), selection: metricBinding) {
                    ForEach(TrendMetricMode.allCases) { Text($0.label).tag($0) }
                }
            } label: {
                HStack(spacing: 5) {
                    Text(focused.map { "\($0.label) · \(store.trendMetric.label)" } ?? store.trendMetric.label)
                    Image(systemName: "chevron.down").font(.footnote.weight(.semibold))
                }
                .font(.subheadline)
                .foregroundStyle(SemanticColors.textSecondary)
                .frame(minHeight: 44)
                .contentShape(Rectangle())
            }
            .accessibilityIdentifier("analytics.metricMenu")

            Headline(value: headline(scope))
                .accessibilityIdentifier("analytics.headline")

            Group {
                if store.trendMetric == .cacheHit && scope.count > 1 {
                    Text(L10n.tr("trends.hit_range", default: "各项最低–最高"))
                } else {
                    ChangeText(
                        percent: change(focused?.key),
                        reference: TrendComparison.referenceLabel(for: store.timeRange)
                    )
                }
            }
            .font(.subheadline)
            .foregroundStyle(SemanticColors.textSecondary)
        }
    }

    private var metricBinding: Binding<TrendMetricMode> {
        Binding {
            store.trendMetric
        } set: { next in
            store.trendMetric = next
            // Token types have no hit rate of their own.
            if next == .cacheHit && store.trendDimension == .tokenType { selectDimension(.provider) }
        }
    }

    private func headline(_ rows: [TrendComparisonRowDTO]) -> String {
        switch store.trendMetric {
        case .tokens:
            return TokenVaneFormatters.formatCompactTokens(rows.reduce(0) { $0 + $1.currentTokens })
        case .cost:
            return store.money(rows.reduce(0) { $0 + $1.currentCostMicroUsd })
        case .requests:
            return TokenVaneFormatters.formatExactInt(rows.reduce(0) { $0 + $1.requests })
        case .cacheHit:
            let ratios = rows.filter { $0.currentTokens > 0 }.map { $0.cacheHitRatio * 100 }
            guard let low = ratios.min(), let high = ratios.max() else { return "—" }
            let top = TokenVaneFormatters.formatPercent(high, decimals: 0)
            let bottom = TokenVaneFormatters.formatPercent(low, decimals: 0)
            return bottom == top ? top : "\(bottom)–\(top)"
        }
    }

    /// Change against the previous period, or nil when there is nothing to compare with.
    private func change(_ seriesKey: String?) -> Double? {
        guard comparesPrevious else { return nil }
        return TrendComparison.change(store.trendMetric, current: store.trends, previous: store.previousPeriodTrends, key: seriesKey)
    }

    // MARK: - Breakdown

    private func breakdown(_ rows: [TrendComparisonRowDTO]) -> some View {
        let sorted = rows.sorted { sortValue($0) > sortValue($1) }
        // Series drawn in their own color come first; the rest make up the gray segment.
        let colored = sorted.filter { chartModel.colorByKey[$0.key] != nil }
        let rest = sorted.filter { chartModel.colorByKey[$0.key] == nil }
        return PageSection(L10n.trFormat("trends.by_dimension", default: "按%@", store.trendDimension.label)) {
            if store.focusedSeriesKey != nil {
                Button { store.focusedSeriesKey = nil } label: {
                    TextLinkLabel(title: L10n.tr("trends.series.all", default: "显示全部"))
                }
                .buttonStyle(.plain)
            }
        } content: {
            CardList {
                ForEach(showsAllSeries ? colored + rest : colored) { seriesRow($0) }
                if !rest.isEmpty {
                    Button { showsAllSeries.toggle() } label: {
                        ValueRow(
                            title: showsAllSeries
                                ? L10n.tr("overview.collapse", default: "收起")
                                : L10n.trFormat("trends.expand_rest", default: "展开其余 %lld 项", Int64(rest.count)),
                            dot: Self.othersColor
                        )
                    }
                    .buttonStyle(RowButtonStyle())
                }
            }
        }
    }

    private func seriesRow(_ row: TrendComparisonRowDTO) -> some View {
        let focused = store.focusedSeriesKey == row.key
        return Button {
            store.focusedSeriesKey = focused ? nil : row.key
        } label: {
            HStack(spacing: 12) {
                ValueRow(
                    title: row.label,
                    value: headline([row]),
                    valueDetail: change(row.key).map { String(format: "%+.1f%%", locale: Self.posixLocale, $0) },
                    dot: chartModel.colorByKey[row.key] ?? Self.othersColor
                )
                if focused {
                    Image(systemName: "checkmark")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(.tint)
                        .accessibilityHidden(true)
                }
            }
        }
        .buttonStyle(RowButtonStyle())
        .accessibilityAddTraits(focused ? .isSelected : [])
        .accessibilityHint(L10n.tr("trends.focus_hint", default: "只看这一项"))
    }

    private func sortValue(_ row: TrendComparisonRowDTO) -> Double {
        switch store.trendMetric {
        case .tokens: return Double(row.currentTokens)
        case .cost: return Double(row.currentCostMicroUsd)
        case .cacheHit: return row.currentTokens > 0 ? row.cacheHitRatio : -1
        case .requests: return Double(row.requests)
        }
    }

    // MARK: - Chart options

    private var optionsMenu: some View {
        Menu {
            Picker(L10n.tr("trends.option.group", default: "分组"), selection: Binding(
                get: { store.trendDimension }, set: { selectDimension($0) }
            )) {
                ForEach(StackDimensionDTO.allCases.filter { store.trendMetric != .cacheHit || $0 != .tokenType }, id: \.self) {
                    Text($0.label).tag($0)
                }
            }
            Picker(L10n.tr("trends.option.granularity", default: "粒度"), selection: Binding(
                get: { store.trendGranularity }, set: { next in Task { await store.selectTrendGranularity(next) } }
            )) {
                ForEach(TrendGranularityDTO.allCases, id: \.self) { Text($0.label).tag($0) }
            }
            .pickerStyle(.menu)
            if store.trendMetric != .cacheHit {
                Picker(L10n.tr("trends.option.style", default: "图表"), selection: $store.trendChartStyle) {
                    ForEach(TrendChartStyleMode.allCases) { Text($0.label).tag($0) }
                }
                .pickerStyle(.menu)
            }
            if store.timeRange.supportsPreviousComparison {
                Toggle(L10n.tr("trends.compare_prev", default: "对比上期"), isOn: Binding(
                    get: { store.comparePreviousPeriod },
                    set: { next in Task { await store.setComparePreviousPeriod(next) } }
                ))
            }
        } label: {
            Image(systemName: "slider.horizontal.3")
        }
        .accessibilityLabel(L10n.tr("trends.options", default: "图表选项"))
        .accessibilityIdentifier("analytics.optionsMenu")
    }

    private func selectDimension(_ next: StackDimensionDTO) {
        guard store.trendDimension != next else { return }
        store.focusedSeriesKey = nil
        Task { await store.selectTrendDimension(next) }
    }

    private var previousLegend: some View {
        let label = store.trendWindows.map { TrendComparison.legendLabel(for: $0) }
            ?? L10n.tr("trends.prev_period", default: "上期")
        return HStack(spacing: 8) {
            DashedRule(width: 18)
            Text(label)
                .font(.footnote)
        }
        .foregroundStyle(SemanticColors.textSecondary)
        .accessibilityElement(children: .combine)
    }

    private func bucketDurationSeconds(for granularity: TrendGranularityDTO) -> TimeInterval {
        switch granularity {
        case .fifteenMinutes: return 900.0
        case .auto, .hourly: return 3600.0
        case .daily: return 86_400.0
        case .weekly: return 7.0 * 86_400.0
        }
    }

    private func xScaleDomain(buckets: [Int64], stepSec: TimeInterval) -> ClosedRange<Date> {
        guard let first = buckets.first, let last = buckets.last else {
            let now = Date()
            return now...now.addingTimeInterval(stepSec)
        }
        let start = Date(timeIntervalSince1970: Double(first) / 1000.0)
        let end = Date(timeIntervalSince1970: Double(last) / 1000.0 + stepSec)
        return start...end
    }

    private func sampledTickDates(buckets: [Int64], stepSec: TimeInterval) -> [Date] {
        guard !buckets.isEmpty else { return [] }
        let maxTicks = textSize >= .xxLarge ? 3 : buckets.count <= 7 ? 7 : 5
        let indices: [Int]
        if buckets.count <= maxTicks {
            indices = Array(buckets.indices)
        } else {
            var picked = Set<Int>([0, buckets.count - 1])
            let step = Double(buckets.count - 1) / Double(maxTicks - 1)
            for i in 1..<(maxTicks - 1) {
                picked.insert(Int((Double(i) * step).rounded()))
            }
            indices = picked.sorted()
        }
        return indices.map { idx in
            Date(timeIntervalSince1970: Double(buckets[idx]) / 1000.0 + stepSec * 0.5)
        }
    }

    private static let othersColor = Color.secondary.opacity(0.5)
    private static let othersSeriesKey = "__others__"

    private func buildTrendsChartModel(from key: TrendsChartRenderKey) -> TrendsChartModel {
        let report = store.trends
        let granularity = report?.effectiveGranularity ?? key.granularity
        let stepSec = bucketDurationSeconds(for: granularity)
        let stepMs = Int64(stepSec * 1000.0)
        let isSubDay = (granularity == .hourly || granularity == .fifteenMinutes)
        let dimRaw = key.dimension.rawValue

        var seenLabels = Set<String>()
        var scaleEntries: [SeriesScaleEntry] = []
        var colorByKey: [String: Color] = [:]
        if let report {
            let modelColors: [String: Color] = key.dimension == .model
                ? TokenVaneFormatters.modelSeriesColors(
                    report.series.map { (key: $0.key, providerId: $0.providerId) }
                )
                : [:]
            // The comparison list can focus a series beyond the six that are drawn by default.
            for (idx, s) in report.series.enumerated() where idx < 6 || s.key == key.focusedSeriesKey {
                if seenLabels.insert(s.label).inserted {
                    let c = (key.dimension == .model ? modelColors[s.key] : nil)
                        ?? TokenVaneFormatters.seriesColor(
                            dimensionKey: dimRaw,
                            seriesKey: s.key,
                            index: idx,
                            providerId: s.providerId
                        )
                    scaleEntries.append(SeriesScaleEntry(key: s.key, label: s.label, color: c))
                    colorByKey[s.key] = c
                }
            }
        }

        var activeScaleEntries = key.focusedSeriesKey.flatMap { focused in
            let matched = scaleEntries.filter { $0.key == focused }
            return matched.isEmpty ? nil : matched
        } ?? scaleEntries

        let allSeries = report?.series ?? []
        let selectedSeries = key.focusedSeriesKey.map { focused in
            allSeries.filter { $0.key == focused }
        } ?? Array(allSeries.prefix(6))
        let hiddenSeries = key.focusedSeriesKey == nil ? Array(allSeries.dropFirst(6)) : []

        func scalarValue(for pt: TrendPointDTO) -> Double {
            switch key.metric {
            case .tokens:
                return Double(pt.tokens)
            case .cost:
                return TokenVaneFormatters.convertMicroUsd(pt.costMicroUsd, currency: key.currency, rateString: key.usdToCnyRate)
            case .cacheHit:
                return pt.cacheHitRatio * 100.0
            case .requests:
                return Double(pt.requests)
            }
        }

        var flatPoints: [FlatTrendPoint] = []
        var activePointByBucket: [Int64: [FlatTrendPoint]] = [:]
        var seriesItemsByBucket: [Int64: [TrendBucketSeriesItem]] = [:]
        var tokensByBucket: [Int64: Int64] = [:]
        var costByBucket: [Int64: Int64] = [:]
        var requestsByBucket: [Int64: Int64] = [:]

        // A quiet hour or day has no hit rate, which is not the same as 0%.
        let drawsZeros = key.chartStyle == .line && key.metric != .cacheHit
        func hasValue(_ p: TrendPointDTO) -> Bool {
            key.metric == .cacheHit ? p.tokens > 0 : p.tokens > 0 || p.requests > 0 || p.costMicroUsd > 0
        }
        func runs(_ points: [TrendPointDTO]) -> [Int64: Int] {
            guard key.metric == .cacheHit else { return [:] }
            return TrendComparison.hitRateRuns(points, stepMs: stepMs).enumerated().reduce(into: [:]) { result, run in
                for point in run.element { result[point.bucketStartMs] = run.offset }
            }
        }
        for s in selectedSeries {
            let color = colorByKey[s.key] ?? store.themeAccentColor
            let runByBucket = runs(s.points)
            for p in s.points {
                tokensByBucket[p.bucketStartMs, default: 0] += p.tokens
                costByBucket[p.bucketStartMs, default: 0] += p.costMicroUsd
                requestsByBucket[p.bucketStartMs, default: 0] += p.requests

                let val = scalarValue(for: p)
                let pt = FlatTrendPoint(
                    seriesKey: s.key,
                    seriesLabel: s.label,
                    run: runByBucket[p.bucketStartMs] ?? 0,
                    date: Date(timeIntervalSince1970: Double(p.bucketStartMs) / 1000.0 + stepSec * 0.5),
                    bucketMs: p.bucketStartMs,
                    value: val,
                    tokens: p.tokens,
                    costMicroUsd: p.costMicroUsd,
                    requests: p.requests
                )

                if hasValue(p) {
                    seriesItemsByBucket[p.bucketStartMs, default: []].append(
                        TrendBucketSeriesItem(key: s.key, label: s.label, color: color, value: val)
                    )
                    activePointByBucket[p.bucketStartMs, default: []].append(pt)
                } else if drawsZeros {
                    activePointByBucket[p.bucketStartMs, default: []].append(pt)
                }

                if hasValue(p) || drawsZeros {
                    if key.chartStyle == .bar && val <= 0 { continue }
                    flatPoints.append(pt)
                }
            }
        }

        // The remaining series count towards the selected bucket's totals and callout. Stacked bars also draw
        // them as one gray segment, so the bar height equals the total and compares fairly with the last period.
        let othersLabel = L10n.trFormat("trends.others_series", default: "第 7 项起（%lld 项）", Int64(hiddenSeries.count))
        var othersByBucket: [Int64: Double] = [:]
        for s in hiddenSeries {
            for p in s.points where p.tokens > 0 || p.requests > 0 || p.costMicroUsd > 0 {
                tokensByBucket[p.bucketStartMs, default: 0] += p.tokens
                costByBucket[p.bucketStartMs, default: 0] += p.costMicroUsd
                requestsByBucket[p.bucketStartMs, default: 0] += p.requests
                guard hasValue(p) else { continue }
                let val = scalarValue(for: p)
                othersByBucket[p.bucketStartMs, default: 0] += val
                seriesItemsByBucket[p.bucketStartMs, default: []].append(
                    TrendBucketSeriesItem(key: s.key, label: s.label, color: Self.othersColor, value: val)
                )
            }
        }
        if key.chartStyle == .bar, key.metric != .cacheHit, !othersByBucket.isEmpty {
            activeScaleEntries.append(SeriesScaleEntry(key: Self.othersSeriesKey, label: othersLabel, color: Self.othersColor))
            for (bucketMs, value) in othersByBucket.sorted(by: { $0.key < $1.key }) where value > 0 {
                flatPoints.append(FlatTrendPoint(
                    seriesKey: Self.othersSeriesKey,
                    seriesLabel: othersLabel,
                    date: Date(timeIntervalSince1970: Double(bucketMs) / 1000.0 + stepSec * 0.5),
                    bucketMs: bucketMs,
                    value: value,
                    tokens: 0,
                    costMicroUsd: 0,
                    requests: 0
                ))
            }
        }

        var overlayPoints: [PreviousOverlayPoint] = []
        var prevByBucket: [Int64: Double] = [:]
        var prevBucketMsByBucket: [Int64: Int64] = [:]
        if key.comparePrevious,
           key.timeRange.supportsPreviousComparison,
           let current = report,
           let previous = store.previousPeriodTrends,
           let windows = store.trendWindows {
            let onlySeries = key.focusedSeriesKey ?? (key.metric == .cacheHit ? selectedSeries.first?.key : nil)
            let targetPrevSeries = previous.series.filter { onlySeries == nil || onlySeries == $0.key }
            let pointMaps: [[Int64: TrendPointDTO]] = targetPrevSeries.map { s in
                Dictionary(s.points.map { ($0.bucketStartMs, $0) }, uniquingKeysWith: { first, _ in first })
            }
            // Hit rates of several series do not add up to one, so the earlier line needs a single series.
            let previousRuns = key.metric == .cacheHit && selectedSeries.count == 1 && hiddenSeries.isEmpty
                ? runs(targetPrevSeries.first?.points ?? []) : [:]
            let pairs = TrendComparison.aligned(
                current: current.buckets, previous: previous.buckets, windows: windows, stepMs: stepMs
            )
            overlayPoints.reserveCapacity(pairs.count)
            for (prevMs, curMs) in pairs {
                let date = Date(timeIntervalSince1970: Double(curMs) / 1000.0 + stepSec * 0.5)
                if key.metric == .cacheHit {
                    guard let run = previousRuns[prevMs], let pt = pointMaps.first?[prevMs] else { continue }
                    overlayPoints.append(PreviousOverlayPoint(run: run, date: date, bucketMs: curMs, value: pt.cacheHitRatio * 100))
                } else {
                    var total = 0.0
                    for map in pointMaps {
                        if let pt = map[prevMs] {
                            total += scalarValue(for: pt)
                        }
                    }
                    overlayPoints.append(PreviousOverlayPoint(date: date, bucketMs: curMs, value: total))
                    prevByBucket[curMs] = total
                    prevBucketMsByBucket[curMs] = prevMs
                }
            }
        }

        let buckets = report?.buckets ?? []
        var bucketBreakdownByMs: [Int64: TrendBucketBreakdown] = [:]
        bucketBreakdownByMs.reserveCapacity(buckets.count)
        for b in buckets {
            let sortedItems = (seriesItemsByBucket[b] ?? []).sorted { $0.value > $1.value }
            // Five rows fit: show the fifth item itself unless more than one has to be folded.
            let visibleCount = sortedItems.count <= 5 ? sortedItems.count : 4
            let folded = sortedItems.dropFirst(visibleCount)
            bucketBreakdownByMs[b] = TrendBucketBreakdown(
                tokens: tokensByBucket[b] ?? 0,
                costMicroUsd: costByBucket[b] ?? 0,
                requests: requestsByBucket[b] ?? 0,
                previousValue: prevByBucket[b],
                previousBucketMs: prevBucketMsByBucket[b],
                items: Array(sortedItems.prefix(visibleCount)),
                othersCount: folded.count,
                // Hit rates cannot be added up.
                othersValue: key.metric == .cacheHit ? nil : folded.reduce(0) { $0 + $1.value }
            )
        }

        let domainRange = xScaleDomain(buckets: buckets, stepSec: stepSec)
        let tickDates = sampledTickDates(buckets: buckets, stepSec: stepSec)

        return TrendsChartModel(
            flatPoints: flatPoints,
            activePointByBucket: activePointByBucket,
            overlayPoints: overlayPoints,
            scaleEntries: scaleEntries,
            activeScaleEntries: activeScaleEntries,
            colorByKey: colorByKey,
            domainRange: domainRange,
            tickDates: tickDates,
            stepSec: stepSec,
            stepMs: stepMs,
            isSubDay: isSubDay,
            buckets: buckets,
            bucketBreakdownByMs: bucketBreakdownByMs
        )
    }
}

/// Isolated interactive chart so drag-scrubbing selection state only re-evaluates the chart,
/// leaving `AnalyticsView`'s summary, breakdown list, and time-range controls untouched.
private struct TrendsInteractiveChart: View {
    private static let posixLocale = Locale(identifier: "en_US_POSIX")

    let model: TrendsChartModel
    let dataRevision: Int
    let chartStyle: TrendChartStyleMode
    let metric: TrendMetricMode
    let comparesPrevious: Bool
    let currency: String
    let usdToCnyRate: String
    let accentColor: Color
    let othersColor: Color

    @State private var selectedBucketMs: Int64?
    @State private var selectedChartDate: Date?
    @State private var lastBuckets: [Int64] = []

    var body: some View {
        GeometryReader { geo in
            let barWidth = computedBarWidth(
                chartWidth: geo.size.width,
                buckets: model.buckets,
                stepMs: model.stepMs
            )
            Chart {
                trendsMarks(barWidth: barWidth)
            }
            .chartForegroundStyleScale(
                domain: model.activeScaleEntries.map(\.label),
                range: model.activeScaleEntries.map(\.color)
            )
            .chartXScale(domain: model.domainRange)
            .chartLegend(.hidden)
            .chartXAxis {
                AxisMarks(values: model.tickDates) { value in
                    AxisValueLabel(anchor: .top) {
                        if let d = value.as(Date.self) {
                            let bucketStart = d.addingTimeInterval(-model.stepSec * 0.5)
                            Text(TokenVaneFormatters.formatChartAxisDate(bucketStart, subDay: model.isSubDay))
                                .font(.caption)
                                .tabularMetrics()
                                .foregroundStyle(SemanticColors.textSecondary)
                        }
                    }
                }
            }
            .chartYAxis {
                AxisMarks(position: .trailing, values: .automatic(desiredCount: 3)) { value in
                    AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5))
                        .foregroundStyle(SemanticColors.hairline)
                    AxisValueLabel {
                        if let v = value.as(Double.self) {
                            Text(formatChartYAxisValue(v))
                                .font(.caption)
                                .tabularMetrics()
                                .foregroundStyle(SemanticColors.textSecondary)
                        }
                    }
                }
            }
            .chartXSelection(value: $selectedChartDate)
            .animation(nil, value: selectedBucketMs)
            .sensoryFeedback(.selection, trigger: selectedBucketMs)
            .onChange(of: selectedChartDate) { _, newDate in
                guard let newDate, !model.buckets.isEmpty else {
                    selectedBucketMs = nil
                    return
                }
                let targetMs = Int64(newDate.timeIntervalSince1970 * 1000.0)
                let halfStep = model.stepMs / 2
                let nearest = model.buckets.min(by: {
                    abs(($0 + halfStep) - targetMs) < abs(($1 + halfStep) - targetMs)
                })
                if let nearest, nearest != selectedBucketMs {
                    selectedBucketMs = nearest
                }
            }
        }
        .frame(height: 240)
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
        .onChange(of: dataRevision, initial: true) { _, _ in
            if lastBuckets != model.buckets {
                lastBuckets = model.buckets
                selectedBucketMs = nil
                selectedChartDate = nil
            }
        }
    }

    @ChartContentBuilder
    private func trendsMarks(barWidth: CGFloat) -> some ChartContent {
        if chartStyle == .bar {
            ForEach(model.flatPoints) { pt in
                BarMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), pt.date),
                    y: .value(metric.label, pt.value),
                    width: .fixed(barWidth)
                )
                .cornerRadius(4)
                .foregroundStyle(by: .value(L10n.tr("chart.axis.series", default: "系列"), pt.seriesLabel))
            }
        } else {
            ForEach(model.flatPoints) { pt in
                LineMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), pt.date),
                    y: .value(metric.label, pt.value),
                    series: .value(L10n.tr("chart.axis.series", default: "系列"), "\(pt.seriesKey)#\(pt.run)")
                )
                .interpolationMethod(.monotone)
                .lineStyle(StrokeStyle(lineWidth: 2.2, lineCap: .round, lineJoin: .round))
                .foregroundStyle(by: .value(L10n.tr("chart.axis.series", default: "系列"), pt.seriesLabel))
                if metric == .cacheHit {
                    PointMark(
                        x: .value(L10n.tr("chart.axis.time", default: "时间"), pt.date),
                        y: .value(metric.label, pt.value)
                    )
                    .symbolSize(28)
                    .foregroundStyle(by: .value(L10n.tr("chart.axis.series", default: "系列"), pt.seriesLabel))
                }
            }
        }

        if comparesPrevious {
            ForEach(model.overlayPoints) { prevPt in
                LineMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), prevPt.date),
                    y: .value(metric.label, prevPt.value),
                    series: .value("Comparison", "__previous__#\(prevPt.run)")
                )
                .interpolationMethod(.monotone)
                .lineStyle(StrokeStyle(lineWidth: 1.4, dash: [4, 4]))
                .foregroundStyle(Color.secondary.opacity(0.55))
                if metric == .cacheHit {
                    PointMark(
                        x: .value(L10n.tr("chart.axis.time", default: "时间"), prevPt.date),
                        y: .value(metric.label, prevPt.value)
                    )
                    .symbolSize(16)
                    .foregroundStyle(Color.secondary.opacity(0.55))
                }
            }
        }

        if chartStyle == .line,
           let selectedBucketMs,
           let highlightedPoints = model.activePointByBucket[selectedBucketMs] {
            ForEach(highlightedPoints) { pt in
                PointMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), pt.date),
                    y: .value(metric.label, pt.value)
                )
                .symbolSize(48)
                .foregroundStyle(model.colorByKey[pt.seriesKey] ?? accentColor)
            }
        }

        if let selectedBucketMs {
            let center = Date(timeIntervalSince1970: Double(selectedBucketMs) / 1000.0 + model.stepSec * 0.5)
            RuleMark(x: .value(L10n.tr("chart.axis.selected", default: "选中"), center))
                .lineStyle(StrokeStyle(lineWidth: 1.2, dash: [3, 3]))
                .foregroundStyle(accentColor)
                .annotation(
                    position: .top,
                    spacing: 6,
                    overflowResolution: .init(x: .fit(to: .chart), y: .disabled)
                ) {
                    if let breakdown = model.bucketBreakdownByMs[selectedBucketMs] {
                        chartTooltipAnnotation(
                            bucketMs: selectedBucketMs,
                            isSubDay: model.isSubDay,
                            breakdown: breakdown
                        )
                    }
                }
        }
    }

    @ViewBuilder
    private func chartTooltipAnnotation(
        bucketMs: Int64,
        isSubDay: Bool,
        breakdown: TrendBucketBreakdown
    ) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            VStack(alignment: .leading, spacing: 2) {
                Text(TokenVaneFormatters.formatBucketTimestamp(bucketMs, isDateOnly: !isSubDay))
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(.primary)
                Text(L10n.trFormat("trends.bucket_total", default: "共 %@ · %@ · %@ 次请求",
                                   TokenVaneFormatters.formatCompactTokens(breakdown.tokens),
                                   TokenVaneFormatters.formatCurrency(breakdown.costMicroUsd, currency: currency, rateString: usdToCnyRate),
                                   TokenVaneFormatters.formatExactInt(breakdown.requests)))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            }

            ForEach(breakdown.items) { item in
                HStack(spacing: 5) {
                    Circle()
                        .fill(item.color)
                        .frame(width: 8, height: 8)
                    Text(item.label)
                        .font(.footnote)
                        .foregroundStyle(SemanticColors.textSecondary)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    Text(formatMetricScalar(item.value))
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.primary)
                }
            }

            if breakdown.othersCount > 0 {
                HStack(spacing: 5) {
                    // Hollow: this row sums up the rows that did not fit, not the gray bar segment.
                    Circle()
                        .strokeBorder(othersColor, lineWidth: 1)
                        .frame(width: 8, height: 8)
                    Text(L10n.trFormat("trends.others_count", default: "其余 %lld 项", Int64(breakdown.othersCount)))
                        .font(.footnote)
                        .foregroundStyle(SemanticColors.textSecondary)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    if let othersValue = breakdown.othersValue {
                        Text(formatMetricScalar(othersValue))
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(.primary)
                    }
                }
            }

            if let prevVal = breakdown.previousValue, metric != .cacheHit {
                let prevLabel = breakdown.previousBucketMs.map {
                    TokenVaneFormatters.formatBucketTimestamp($0, isDateOnly: !isSubDay)
                } ?? L10n.tr("trends.prev_period", default: "上期")
                HStack(spacing: 5) {
                    DashedRule(width: 9)
                        .foregroundStyle(SemanticColors.textSecondary)
                    Text(prevLabel)
                        .font(.footnote)
                        .foregroundStyle(SemanticColors.textSecondary)
                    Spacer(minLength: 8)
                    Text(formatMetricScalar(prevVal))
                        .font(.footnote.weight(.medium))
                        .foregroundStyle(SemanticColors.textSecondary)
                }
            }
        }
        .tabularMetrics()
        .padding(12)
        .frame(width: 232, alignment: .leading)
        .background(SemanticColors.surfaceCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(SemanticColors.hairline, lineWidth: 1)
        )
        .shadow(color: Color.black.opacity(0.10), radius: 6, y: 2)
    }

    private func formatChartYAxisValue(_ v: Double) -> String {
        switch metric {
        case .tokens:
            return TokenVaneFormatters.formatCompactTokens(Int64(v))
        case .cost:
            let symbol = currency.uppercased() == "CNY" ? "¥" : "$"
            return String(format: "%@%.2f", locale: Self.posixLocale, symbol, v)
        case .cacheHit:
            return String(format: "%.0f%%", locale: Self.posixLocale, v)
        case .requests:
            return TokenVaneFormatters.formatExactInt(Int64(v.rounded()))
        }
    }

    private func computedBarWidth(chartWidth: CGFloat, buckets: [Int64], stepMs: Int64) -> CGFloat {
        let plotWidth = max(120.0, chartWidth - 56.0)
        guard let first = buckets.first, let last = buckets.last, stepMs > 0 else {
            return 18.0
        }
        let spanSlots = max(1, Int((last - first) / stepMs) + 1)
        let raw = (plotWidth / CGFloat(spanSlots)) * 0.58
        return min(42.0, max(3.0, raw))
    }

    private func formatMetricScalar(_ v: Double) -> String {
        switch metric {
        case .tokens:
            return TokenVaneFormatters.formatCompactTokens(Int64(v.rounded()))
        case .cost:
            let symbol = currency.uppercased() == "CNY" ? "¥" : "$"
            let decimals = abs(v) >= 100.0 ? 1 : (abs(v) >= 1.0 || abs(v) < 0.0001 ? 2 : 3)
            return String(format: "%@%.\(decimals)f", locale: Self.posixLocale, symbol, v)
        case .cacheHit:
            return String(format: "%.1f%%", locale: Self.posixLocale, v)
        case .requests:
            return TokenVaneFormatters.formatExactInt(Int64(v.rounded()))
        }
    }
}
