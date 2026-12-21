import Charts
import SwiftUI
import UIKit

private enum LedgerSortMode: String, CaseIterable, Identifiable {
    case date
    case tokens
    case cost

    var id: String { rawValue }

    var label: String {
        switch self {
        case .date: return L10n.tr("analytics.ledger.sort.date", default: "日期")
        case .cost: return L10n.tr("analytics.ledger.sort.cost", default: "花费")
        case .tokens: return L10n.tr("analytics.ledger.sort.tokens", default: "Tokens")
        }
    }
}

private struct FlatTrendPoint: Identifiable {
    let seriesKey: String
    let seriesLabel: String
    let date: Date
    let bucketMs: Int64
    let value: Double
    let tokens: Int64
    let costMicroUsd: Int64
    let requests: Int64

    var id: String { "\(seriesKey)::\(bucketMs)" }
}

private struct PreviousOverlayPoint: Identifiable {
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
    let cacheHitPct: Double?
    let previousValue: Double?
    /// Largest series first; everything that does not fit the callout is summed into `othersValue`.
    let items: [TrendBucketSeriesItem]
    let othersCount: Int
    let othersValue: Double?
}

private struct TrendsChartRenderKey: Equatable {
    let trends: TrendsReportDTO?
    let previousTrends: TrendsReportDTO?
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

public struct AnalyticsView: View {
    @Bindable var store: AppStore
    @State private var selectedBucketMs: Int64?
    @State private var selectedChartDate: Date?
    @State private var selectedHeatmapDate: String?
    @State private var exportItem: ExportFileItem?
    @State private var showingShareReceipt = false
    @State private var roiExpanded = true
    @State private var ledgerSort: LedgerSortMode = .date
    @State private var chartModel: TrendsChartModel = .empty
    @State private var heatmapGrid: HeatmapGridModel = .empty

    public init(store: AppStore) {
        self.store = store
    }

    private var trendsRenderKey: TrendsChartRenderKey {
        TrendsChartRenderKey(
            trends: store.trends,
            previousTrends: store.previousPeriodTrends,
            granularity: store.trendGranularity,
            dimension: store.trendDimension,
            metric: store.trendMetric,
            chartStyle: store.trendChartStyle,
            comparePrevious: store.comparePreviousPeriod,
            timeRange: store.timeRange,
            focusedSeriesKey: store.focusedSeriesKey,
            currency: store.currency,
            usdToCnyRate: store.usdToCnyRate
        )
    }

    private var heatmapRenderKey: HeatmapRenderKey {
        let mo = store.monthly
        return HeatmapRenderKey(
            cells: mo?.heatmap365d ?? [],
            year: mo?.year ?? store.selectedYear,
            month: mo?.month ?? store.selectedMonth
        )
    }

    public var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                CapsuleSegmentedControl(
                    options: AnalyticsSubMode.allCases,
                    selection: $store.selectedAnalyticsSubMode,
                    style: .floating
                ) { $0.title }
                .accessibilityIdentifier("analytics.subModePicker")

                TimeRangeControlBar(store: store)

                Group {
                    if store.selectedAnalyticsSubMode == .trends {
                        trendsSection
                    } else {
                        monthlySection
                    }
                }
                .animation(.snappy(duration: 0.22), value: store.selectedAnalyticsSubMode)
            }
            .padding(.horizontal, 11)
            .padding(.top, 12)
            .padding(.bottom, 28)
        }
        .refreshable {
            await store.triggerManualSync()
        }
        .task(id: store.selectedAnalyticsSubMode) {
            await store.ensureAnalyticsSubModeLoaded(store.selectedAnalyticsSubMode)
        }
        .onChange(of: trendsRenderKey, initial: true) { oldKey, nextKey in
            if oldKey.trends?.buckets != nextKey.trends?.buckets {
                selectedBucketMs = nil
                selectedChartDate = nil
            }
            chartModel = buildTrendsChartModel(from: nextKey)
        }
        .onChange(of: heatmapRenderKey, initial: true) { _, nextKey in
            let nextGrid = HeatmapGridModel.build(
                cells: nextKey.cells,
                year: Int(nextKey.year),
                month: Int(nextKey.month)
            )
            heatmapGrid = nextGrid
            if let sel = selectedHeatmapDate, nextGrid.slot(forDateKey: sel) == nil {
                selectedHeatmapDate = nil
            }
        }
        .background(Color.clear)
        .sheet(item: $exportItem) { item in
            ShareSheetView(url: item.url)
        }
        .sheet(isPresented: $showingShareReceipt) {
            if let mo = store.monthly {
                ShareReceiptSheet(
                    report: mo,
                    currency: store.currency,
                    usdToCnyRate: store.usdToCnyRate,
                    periodLabel: store.resolvedDateSpanLabel
                )
            }
        }
    }

    private var trendsSection: some View {
        let report = store.trends
        let model = chartModel
        let granularity = report?.effectiveGranularity ?? store.trendGranularity

        return VStack(alignment: .leading, spacing: 14) {
            // Single-row primary metric selector directly on neutral canvas
            CapsuleSegmentedControl(
                options: TrendMetricMode.allCases,
                selection: $store.trendMetric,
                style: .floating
            ) { $0.label }
            .onChange(of: store.trendMetric) { _, nextMetric in
                if nextMetric == .cacheHit && store.trendDimension == .tokenType {
                    store.trendDimension = .provider
                    store.focusedSeriesKey = nil
                    Task { await store.reloadTrendsOnly() }
                }
            }

            // Main chart card
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 8) {
                    if let bucketMs = selectedBucketMs,
                       let summary = model.bucketBreakdownByMs[bucketMs] {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(TokenVaneFormatters.formatBucketTimestamp(bucketMs, isDateOnly: !model.isSubDay))
                                .font(.caption.weight(.semibold))
                                .tabularMetrics()
                            Text("\(TokenVaneFormatters.formatCompactTokens(summary.tokens)) · \(TokenVaneFormatters.formatCurrency(summary.costMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)) · \(summary.requests) req")
                                .font(.caption2.weight(.semibold))
                                .tabularMetrics()
                                .foregroundStyle(store.themeAccentColor)
                        }
                    } else {
                        Text(store.resolvedDateSpanLabel)
                            .font(.caption.weight(.semibold))
                            .tracking(VaneTypography.Tracking.compact)
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                    }

                    Spacer()

                    if store.comparePreviousPeriod && store.timeRange != .all && !model.overlayPoints.isEmpty {
                        HStack(spacing: 4) {
                            Rectangle()
                                .stroke(style: StrokeStyle(lineWidth: 1.5, dash: [3, 3]))
                                .foregroundStyle(.secondary)
                                .frame(width: 12, height: 2)
                            Text(L10n.tr("trends.prev_period", default: "上期"))
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                    }
                }

                // Inline PC-aligned chart controls (granularity, dimension, style, previous comparison)
                ScrollView(.horizontal, showsIndicators: false) {
                    LiquidGlassContainer(spacing: 8) {
                        HStack(spacing: 8) {
                            Menu {
                                ForEach(TrendGranularityDTO.allCases, id: \.self) { gran in
                                    Button {
                                        guard store.trendGranularity != gran else { return }
                                        store.trendGranularity = gran
                                        selectedBucketMs = nil
                                        selectedChartDate = nil
                                        Task { await store.reloadTrendsOnly() }
                                    } label: {
                                        if store.trendGranularity == gran {
                                            Label(gran.label, systemImage: "checkmark")
                                        } else {
                                            Text(gran.label)
                                        }
                                    }
                                }
                            } label: {
                                HStack(spacing: 4) {
                                    Text(L10n.trFormat("analytics.granularity_chip", default: "粒度: %@", granularity.label))
                                        .font(.caption2.weight(.medium))
                                        .tracking(VaneTypography.Tracking.compact)
                                    Image(systemName: "chevron.down")
                                        .font(.system(size: 9, weight: .semibold))
                                }
                                .foregroundStyle(.primary)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 6)
                                .liquidGlassControl(interactive: true)
                            }
                            .accessibilityIdentifier("analytics.granularityMenu")

                            Menu {
                                ForEach(StackDimensionDTO.allCases, id: \.self) { dim in
                                    Button {
                                        guard store.trendDimension != dim else { return }
                                        store.trendDimension = dim
                                        selectedBucketMs = nil
                                        selectedChartDate = nil
                                        store.focusedSeriesKey = nil
                                        Task { await store.reloadTrendsOnly() }
                                    } label: {
                                        if store.trendDimension == dim {
                                            Label(dim.label, systemImage: "checkmark")
                                        } else {
                                            Text(dim.label)
                                        }
                                    }
                                    .disabled(store.trendMetric == .cacheHit && dim == .tokenType)
                                }
                            } label: {
                                HStack(spacing: 4) {
                                    Text(store.trendDimension.label)
                                        .font(.caption2.weight(.medium))
                                        .tracking(VaneTypography.Tracking.compact)
                                    Image(systemName: "chevron.down")
                                        .font(.system(size: 9, weight: .semibold))
                                }
                                .foregroundStyle(.primary)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 6)
                                .liquidGlassControl(interactive: true)
                            }
                            .accessibilityIdentifier("analytics.dimensionMenu")

                            Button {
                                withAnimation(.snappy(duration: 0.22)) {
                                    store.trendChartStyle = (store.trendChartStyle == .line) ? .bar : .line
                                }
                            } label: {
                                HStack(spacing: 4) {
                                    Image(systemName: store.trendChartStyle == .line ? "chart.xyaxis.line" : "chart.bar.fill")
                                        .font(.caption2)
                                    Text(store.trendChartStyle.label)
                                        .font(.caption2.weight(.medium))
                                        .tracking(VaneTypography.Tracking.compact)
                                }
                                .foregroundStyle(.primary)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 6)
                                .liquidGlassControl(interactive: true)
                            }
                            .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))

                            if store.timeRange != .all {
                                Button {
                                    Task { await store.setComparePreviousPeriod(!store.comparePreviousPeriod) }
                                } label: {
                                    HStack(spacing: 4) {
                                        Image(systemName: store.comparePreviousPeriod ? "checkmark.circle.fill" : "circle")
                                            .font(.caption2)
                                        Text(L10n.tr("trends.compare_prev", default: "对比上期"))
                                            .font(.caption2.weight(.medium))
                                            .tracking(VaneTypography.Tracking.compact)
                                    }
                                    .foregroundStyle(store.comparePreviousPeriod ? store.themeAccentForeground : .secondary)
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 6)
                                    .background {
                                        if store.comparePreviousPeriod {
                                            Capsule(style: .continuous)
                                                .fill(store.themeAccentColor)
                                        }
                                    }
                                    .liquidGlassControl(interactive: true, isEnabled: !store.comparePreviousPeriod)
                                }
                                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                            }
                        }
                    }
                }

                if model.flatPoints.isEmpty {
                    Text(L10n.tr("analytics.trends.waiting", default: "等待趋势数据"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.vertical, 40)
                } else {
                    trendsChart(model: model)
                }

                if !model.scaleEntries.isEmpty {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 10) {
                            Button {
                                store.focusedSeriesKey = nil
                            } label: {
                                Text(L10n.tr("trends.series.all", default: "全部显示"))
                                    .font(.caption2.weight(store.focusedSeriesKey == nil ? .semibold : .regular))
                                    .foregroundStyle(store.focusedSeriesKey == nil ? store.themeAccentForeground : .secondary)
                                    .padding(.horizontal, 9)
                                    .padding(.vertical, 4)
                                    .background(
                                        store.focusedSeriesKey == nil ? store.themeAccentColor : SemanticColors.surfaceSubtle,
                                        in: Capsule(style: .continuous)
                                    )
                            }
                            .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))

                            ForEach(model.scaleEntries, id: \.key) { entry in
                                let focused = store.focusedSeriesKey == entry.key
                                let dimmed = (store.focusedSeriesKey != nil && !focused)
                                Button {
                                    store.focusedSeriesKey = focused ? nil : entry.key
                                } label: {
                                    HStack(spacing: 5) {
                                        Circle()
                                            .fill(entry.color)
                                            .frame(width: 7, height: 7)
                                        Text(entry.label)
                                            .font(.caption2.weight(focused ? .semibold : .regular))
                                            .tracking(VaneTypography.Tracking.compact)
                                            .foregroundStyle(focused ? Color.primary : Color.secondary)
                                            .lineLimit(1)
                                    }
                                    .opacity(dimmed ? 0.42 : 1.0)
                                }
                                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                            }

                            // Explains the gray segment; it is a sum, so there is nothing to focus.
                            if let others = model.activeScaleEntries.first(where: { $0.key == Self.othersSeriesKey }) {
                                HStack(spacing: 5) {
                                    Circle()
                                        .fill(others.color)
                                        .frame(width: 7, height: 7)
                                    Text(others.label)
                                        .font(.caption2)
                                        .tracking(VaneTypography.Tracking.compact)
                                        .foregroundStyle(.secondary)
                                        .lineLimit(1)
                                }
                            }
                        }
                    }
                }
            }
            .surfaceCard()

            // Standalone period-over-period comparison card
            VStack(alignment: .leading, spacing: 12) {
                Text(L10n.tr("analytics.comparison.title", default: "环比对比"))
                    .font(.subheadline.weight(.semibold))
                    .tracking(VaneTypography.Tracking.title)

                let comparisons = report?.comparisons ?? []
                if comparisons.isEmpty {
                    Text(L10n.tr("analytics.comparison.waiting", default: "等待周期对比数据"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .padding(.vertical, 6)
                } else {
                    ForEach(Array(comparisons.enumerated()), id: \.element.id) { idx, row in
                        let dotColor = model.colorByKey[row.key]
                            ?? TokenVaneFormatters.seriesColor(
                                dimensionKey: store.trendDimension.rawValue,
                                seriesKey: row.key,
                                index: idx
                            )
                        let isFocused = store.focusedSeriesKey == row.key
                        let delta = store.trendMetric == .cost ? row.costDeltaPct : row.deltaPct

                        Button {
                            store.focusedSeriesKey = isFocused ? nil : row.key
                        } label: {
                            HStack(spacing: 10) {
                                Circle()
                                    .fill(dotColor)
                                    .frame(width: 8, height: 8)
                                VStack(alignment: .leading, spacing: 3) {
                                    Text(row.label)
                                        .font(.subheadline.weight(isFocused ? .semibold : .medium))
                                        .foregroundStyle(.primary)
                                        .lineLimit(1)
                                    Text("\(TokenVaneFormatters.formatExactInt(row.requests)) req · 命中 \(TokenVaneFormatters.formatPercent(row.cacheHitRatio * 100, decimals: 0))")
                                        .font(.caption2)
                                        .tracking(VaneTypography.Tracking.compact)
                                        .tabularMetrics()
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                VStack(alignment: .trailing, spacing: 3) {
                                    Text(comparisonPrimaryValue(row))
                                        .font(.subheadline.weight(.semibold))
                                        .tabularMetrics()
                                        .foregroundStyle(.primary)
                                    Text(store.timeRange == .all ? "—" : formatDelta(delta))
                                        .font(.caption2.weight(.medium))
                                        .tracking(VaneTypography.Tracking.compact)
                                        .tabularMetrics()
                                        .foregroundStyle(store.timeRange == .all ? Color.secondary : deltaColor(delta))
                                }
                            }
                            .padding(.vertical, 8)
                            .padding(.horizontal, isFocused ? 8 : 0)
                            .background(
                                isFocused ? SemanticColors.surfaceSubtle : Color.clear,
                                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
                            )
                        }
                        .buttonStyle(.plain)

                        if row.id != comparisons.last?.id {
                            HairlineDivider()
                        }
                    }
                }
            }
            .surfaceCard()
        }
    }

    @ViewBuilder
    private func trendsChart(model: TrendsChartModel) -> some View {
        GeometryReader { geo in
            let barWidth = computedBarWidth(
                chartWidth: geo.size.width,
                buckets: model.buckets,
                stepMs: model.stepMs
            )
            Chart {
                trendsMarks(model: model, barWidth: barWidth)
            }
            .chartForegroundStyleScale(
                domain: model.activeScaleEntries.map(\.label),
                range: model.activeScaleEntries.map(\.color)
            )
            .chartXScale(domain: model.domainRange)
            .chartLegend(.hidden)
            .chartXAxis {
                AxisMarks(values: model.tickDates) { value in
                    AxisGridLine(stroke: StrokeStyle(lineWidth: 0.5))
                        .foregroundStyle(SemanticColors.hairline)
                    AxisValueLabel {
                        if let d = value.as(Date.self) {
                            let bucketStart = d.addingTimeInterval(-model.stepSec * 0.5)
                            Text(TokenVaneFormatters.formatChartAxisDate(bucketStart, subDay: model.isSubDay))
                                .font(.caption2)
                                .tracking(VaneTypography.Tracking.compact)
                                .tabularMetrics()
                                .foregroundStyle(.secondary)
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
                            Text(formatChartYAxisValue(v))
                                .font(.caption2)
                                .tracking(VaneTypography.Tracking.compact)
                                .tabularMetrics()
                                .foregroundStyle(.secondary)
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
        .frame(height: 228)
    }

    @ChartContentBuilder
    private func trendsMarks(model: TrendsChartModel, barWidth: CGFloat) -> some ChartContent {
        if store.trendChartStyle == .bar {
            ForEach(model.flatPoints) { pt in
                BarMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), pt.date),
                    y: .value(store.trendMetric.label, pt.value),
                    width: .fixed(barWidth)
                )
                .cornerRadius(4)
                .foregroundStyle(by: .value(L10n.tr("chart.axis.series", default: "系列"), pt.seriesLabel))
            }
        } else {
            ForEach(model.flatPoints) { pt in
                LineMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), pt.date),
                    y: .value(store.trendMetric.label, pt.value),
                    series: .value(L10n.tr("chart.axis.series", default: "系列"), pt.seriesLabel)
                )
                .interpolationMethod(.monotone)
                .lineStyle(StrokeStyle(lineWidth: 2.2, lineCap: .round, lineJoin: .round))
                .foregroundStyle(by: .value(L10n.tr("chart.axis.series", default: "系列"), pt.seriesLabel))
            }
        }

        if store.comparePreviousPeriod && store.timeRange != .all {
            ForEach(model.overlayPoints) { prevPt in
                LineMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), prevPt.date),
                    y: .value(store.trendMetric.label, prevPt.value),
                    series: .value("Comparison", "__previous__")
                )
                .interpolationMethod(.monotone)
                .lineStyle(StrokeStyle(lineWidth: 1.4, dash: [4, 4]))
                .foregroundStyle(Color.secondary.opacity(0.55))
            }
        }

        if store.trendChartStyle == .line,
           let selectedBucketMs,
           let highlightedPoints = model.activePointByBucket[selectedBucketMs] {
            ForEach(highlightedPoints) { pt in
                PointMark(
                    x: .value(L10n.tr("chart.axis.time", default: "时间"), pt.date),
                    y: .value(store.trendMetric.label, pt.value)
                )
                .symbolSize(48)
                .foregroundStyle(model.colorByKey[pt.seriesKey] ?? store.themeAccentColor)
            }
        }

        if let selectedBucketMs {
            let center = Date(timeIntervalSince1970: Double(selectedBucketMs) / 1000.0 + model.stepSec * 0.5)
            RuleMark(x: .value(L10n.tr("chart.axis.selected", default: "选中"), center))
                .lineStyle(StrokeStyle(lineWidth: 1.2, dash: [3, 3]))
                .foregroundStyle(store.themeAccentColor)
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
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                Text(TokenVaneFormatters.formatBucketTimestamp(bucketMs, isDateOnly: !isSubDay))
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(.primary)
                Text("\(breakdown.requests) req")
                    .font(.system(size: 10))
                    .foregroundStyle(.secondary)
            }

            ForEach(breakdown.items) { item in
                HStack(spacing: 5) {
                    Circle()
                        .fill(item.color)
                        .frame(width: 6, height: 6)
                    Text(item.label)
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    Text(formatMetricScalar(item.value))
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(.primary)
                }
            }

            if breakdown.othersCount > 0 {
                HStack(spacing: 5) {
                    // Hollow: this row sums up the rows that did not fit, not the gray bar segment.
                    Circle()
                        .strokeBorder(Self.othersColor, lineWidth: 1)
                        .frame(width: 6, height: 6)
                    Text(L10n.trFormat("trends.others_count", default: "其余 %lld 项", Int64(breakdown.othersCount)))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    if let othersValue = breakdown.othersValue {
                        Text(formatMetricScalar(othersValue))
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.primary)
                    }
                }
            }

            if let prevVal = breakdown.previousValue, store.trendMetric != .cacheHit {
                HStack(spacing: 5) {
                    Rectangle()
                        .stroke(style: StrokeStyle(lineWidth: 1.2, dash: [2, 2]))
                        .foregroundStyle(.secondary)
                        .frame(width: 8, height: 1.5)
                    Text(L10n.tr("trends.prev_period", default: "上期"))
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                    Spacer(minLength: 8)
                    Text(formatMetricScalar(prevVal))
                        .font(.system(size: 10, weight: .medium))
                        .foregroundStyle(.secondary)
                }
            }
        }
        .tabularMetrics()
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .frame(width: 184, alignment: .leading)
        .background(SemanticColors.surfaceCard, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .strokeBorder(SemanticColors.hairline, lineWidth: 1)
        )
        .shadow(color: Color.black.opacity(0.10), radius: 6, y: 2)
    }

    private var monthlySection: some View {
        let mo = store.monthly
        let feeMicro = mo?.subscriptionPeriodFeeMicroUsd ?? mo?.subscriptionMonthlyFeeMicroUsd ?? 0
        let apiMicro = mo?.apiEquivalentCostMicroUsd ?? 0
        let netSavedMicro = max(Int64(0), apiMicro - feeMicro)

        return VStack(alignment: .leading, spacing: 14) {
            // Card 1: Month Navigator + 4 KPI Summary
            VStack(alignment: .leading, spacing: 16) {
                LiquidGlassContainer(spacing: 8) {
                    HStack(spacing: 8) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(store.resolvedDateSpanLabel)
                                .font(.subheadline.weight(.semibold))
                                .tracking(VaneTypography.Tracking.label)
                                .tabularMetrics()
                                .lineLimit(1)
                            if let mo {
                                Text(String(format: "%04d-%02d", mo.year, mo.month))
                                    .font(.caption2)
                                    .tabularMetrics()
                                    .foregroundStyle(.secondary)
                            }
                        }

                        Spacer()

                        if mo != nil {
                            Button {
                                showingShareReceipt = true
                            } label: {
                                Label(L10n.tr("analytics.monthly.receipt", default: "小票"), systemImage: "doc.text.image")
                                    .font(.caption.weight(.medium))
                                    .tracking(VaneTypography.Tracking.label)
                                    .foregroundStyle(.primary)
                                    .padding(.horizontal, 11)
                                    .padding(.vertical, 6)
                                    .liquidGlassControl(interactive: true)
                            }
                            .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                        }

                        Menu {
                            Button(L10n.tr("analytics.monthly.export_csv", default: "导出 CSV")) {
                                Task {
                                    if let url = await store.generateMonthlyExportFile(format: "csv") {
                                        exportItem = ExportFileItem(url: url)
                                    }
                                }
                            }
                            Button(L10n.tr("analytics.monthly.export_json", default: "导出 JSON")) {
                                Task {
                                    if let url = await store.generateMonthlyExportFile(format: "json") {
                                        exportItem = ExportFileItem(url: url)
                                    }
                                }
                            }
                        } label: {
                            Image(systemName: "square.and.arrow.up")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(.primary)
                                .frame(width: 32, height: 32)
                                .liquidGlassControl(in: Circle(), interactive: true)
                        }
                    }
                }

                LazyVGrid(
                    columns: [GridItem(.flexible(), spacing: 14), GridItem(.flexible(), spacing: 14)],
                    spacing: 14
                ) {
                    monthlySummaryCell(
                        title: L10n.tr("analytics.monthly.tokens", default: "Token 合计"),
                        value: TokenVaneFormatters.formatCompactTokens(mo?.monthTotalTokens ?? 0)
                    )
                    monthlySummaryCell(
                        title: L10n.tr("analytics.monthly.cost", default: "等效花费"),
                        value: TokenVaneFormatters.formatCurrency(apiMicro, currency: store.currency, rateString: store.usdToCnyRate)
                    )
                    monthlySummaryCell(
                        title: L10n.tr("analytics.monthly.requests", default: "请求次数"),
                        value: TokenVaneFormatters.formatExactInt(mo?.monthTotalRequests ?? 0)
                    )
                    monthlySummaryCell(
                        title: L10n.tr("analytics.monthly.saved", default: "缓存节省"),
                        value: TokenVaneFormatters.formatCurrency(mo?.monthCacheSavedMicroUsd ?? 0, currency: store.currency, rateString: store.usdToCnyRate)
                    )
                }
            }
            .surfaceCard()

            // Card 2: Provider & Model Bill Shares
            if !(mo?.providerShares.isEmpty ?? true) || !(mo?.modelShares.isEmpty ?? true) {
                billSharesCard(mo: mo)
            }

            // Card 3: 365-day Interactive Quartile Heatmap
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Text(L10n.tr("analytics.heatmap.title", default: "年度活跃"))
                        .font(.subheadline.weight(.semibold))
                        .tracking(VaneTypography.Tracking.title)
                    Spacer()
                    HStack(spacing: 3) {
                        Text(L10n.tr("analytics.heatmap.less", default: "少"))
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                        ForEach(0..<5, id: \.self) { level in
                            RoundedRectangle(cornerRadius: 1.5)
                                .fill(heatmapColor(for: level, accent: store.themeAccentColor))
                                .frame(width: 8, height: 8)
                        }
                        Text(L10n.tr("analytics.heatmap.more", default: "多"))
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }

                if let selDate = selectedHeatmapDate,
                   let slot = heatmapGrid.slot(forDateKey: selDate) {
                    let cellTokens = slot.cell?.totalTokens ?? 0
                    let cellReqs = slot.cell?.requests ?? 0
                    let cellCost = slot.cell?.costMicroUsd ?? 0
                    HStack(spacing: 8) {
                        Text(slot.dateKey)
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.primary)
                        Text("\(TokenVaneFormatters.formatCompactTokens(cellTokens)) · \(TokenVaneFormatters.formatCurrency(cellCost, currency: store.currency, rateString: store.usdToCnyRate)) · \(cellReqs) req")
                            .font(.caption2.weight(.medium))
                            .foregroundStyle(store.themeAccentColor)
                            .lineLimit(1)
                        if let modelName = slot.cell?.topModel, !modelName.isEmpty {
                            Text("· \(modelName)")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                        Spacer(minLength: 4)
                        Button {
                            selectedHeatmapDate = nil
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                    }
                    .tabularMetrics()
                    .padding(.horizontal, 8)
                    .padding(.vertical, 5)
                    .background(SemanticColors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }

                Heatmap365InteractiveView(
                    grid: heatmapGrid,
                    accentColor: store.themeAccentColor,
                    selectedDateKey: $selectedHeatmapDate
                )
                .frame(height: 92)
            }
            .surfaceCard()

            // Card 4: Collapsible Subscription ROI
            VStack(alignment: .leading, spacing: 12) {
                Button {
                    roiExpanded.toggle()
                } label: {
                    HStack {
                        Text(L10n.tr("analytics.roi.title", default: "订阅回本分析"))
                            .font(.subheadline.weight(.semibold))
                            .tracking(VaneTypography.Tracking.title)
                            .foregroundStyle(.primary)
                        Spacer()
                        if let roi = mo?.roiMultiplier, roi.isFinite, feeMicro > 0 {
                            Text(String(format: "%.2f×", locale: Locale(identifier: "en_US_POSIX"), roi))
                                .font(.caption.weight(.semibold))
                                .tabularMetrics()
                                .foregroundStyle(SemanticColors.statusLive)
                        }
                        Image(systemName: roiExpanded ? "chevron.up" : "chevron.down")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.98))

                if roiExpanded {
                    if feeMicro > 0 {
                        LazyVGrid(
                            columns: [GridItem(.flexible(), spacing: 14), GridItem(.flexible(), spacing: 14)],
                            spacing: 12
                        ) {
                            monthlySummaryCell(
                                title: L10n.tr("analytics.roi.period_fee", default: "周期订阅费"),
                                value: TokenVaneFormatters.formatCurrency(feeMicro, currency: store.currency, rateString: store.usdToCnyRate)
                            )
                            monthlySummaryCell(
                                title: L10n.tr("analytics.roi.net_saved", default: "净节省"),
                                value: TokenVaneFormatters.formatCurrency(netSavedMicro, currency: store.currency, rateString: store.usdToCnyRate)
                            )
                        }
                    } else {
                        Text(L10n.tr("analytics.roi.empty", default: "前往「订阅」页添加付费计划以计算回本率"))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .surfaceCard()

            // Card 5: Daily Ledger
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text(L10n.tr("analytics.ledger.title", default: "按日明细"))
                        .font(.subheadline.weight(.semibold))
                        .tracking(VaneTypography.Tracking.title)
                    Spacer()
                    CapsuleSegmentedControl(
                        options: LedgerSortMode.allCases,
                        selection: $ledgerSort,
                        style: .contained
                    ) { $0.label }
                }

                let rows = sortedLedgerRows(mo?.dailyLedger ?? [])
                if rows.isEmpty {
                    Text(L10n.tr("analytics.ledger.waiting", default: "账单待同步"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else {
                    LazyVStack(spacing: 0) {
                        ForEach(rows) { day in
                            HStack {
                                VStack(alignment: .leading, spacing: 3) {
                                    HStack(spacing: 6) {
                                        Text(day.date)
                                            .font(.caption.weight(.medium))
                                            .tabularMetrics()
                                        if let topModel = day.topModel {
                                            Text(topModel)
                                                .font(.caption2)
                                                .foregroundStyle(.secondary)
                                                .lineLimit(1)
                                        }
                                    }
                                    Text("In \(TokenVaneFormatters.formatCompactTokens(day.inputTokens)) · Out \(TokenVaneFormatters.formatCompactTokens(day.outputTokens)) · Cache \(TokenVaneFormatters.formatCompactTokens(day.cacheReadTokens))")
                                        .font(.caption2)
                                        .tabularMetrics()
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                VStack(alignment: .trailing, spacing: 3) {
                                    Text(TokenVaneFormatters.formatCompactTokens(day.totalTokens))
                                        .font(.caption.weight(.semibold))
                                        .tabularMetrics()
                                    Text("\(TokenVaneFormatters.formatCurrency(day.costMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)) · \(day.requests) req")
                                        .font(.caption2)
                                        .tabularMetrics()
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .padding(.vertical, 6)
                            if day.id != rows.last?.id {
                                HairlineDivider()
                            }
                        }
                    }
                }
            }
            .surfaceCard()
        }
    }

    @ViewBuilder
    private func billSharesCard(mo: MonthlyReportDTO?) -> some View {
        let providers = mo?.providerShares ?? []
        let models = mo?.modelShares ?? []
        let segments = providers.prefix(6).map {
            ShareBarSegment(
                id: $0.key,
                label: $0.label,
                sharePercent: $0.costSharePercent,
                color: TokenVaneFormatters.providerColor($0.key)
            )
        }

        VStack(alignment: .leading, spacing: 12) {
            Text(L10n.tr("analytics.shares.title", default: "账单构成"))
                .font(.subheadline.weight(.semibold))
                .tracking(VaneTypography.Tracking.title)

            if !segments.isEmpty {
                InlineShareBar(segments: segments, height: 7)
            }

            if !providers.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    Text(L10n.tr("overview.shares.by_provider", default: "服务商"))
                        .font(.caption2.weight(.medium))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.secondary)
                    ForEach(providers.prefix(5)) { item in
                        HStack(spacing: 8) {
                            Circle()
                                .fill(TokenVaneFormatters.providerColor(item.key))
                                .frame(width: 7, height: 7)
                            Text(item.label)
                                .font(.caption)
                                .lineLimit(1)
                            Spacer()
                            Text(TokenVaneFormatters.formatPercent(item.costSharePercent))
                                .font(.caption2)
                                .tabularMetrics()
                                .foregroundStyle(.secondary)
                            Text(TokenVaneFormatters.formatCurrency(item.costMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))
                                .font(.caption.weight(.medium))
                                .tabularMetrics()
                                .frame(minWidth: 64, alignment: .trailing)
                        }
                    }
                }
            }

            if !models.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    Text(L10n.tr("overview.shares.top_models", default: "Top 模型"))
                        .font(.caption2.weight(.medium))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.secondary)
                    ForEach(models.prefix(5)) { item in
                        HStack(spacing: 8) {
                            Text(item.label)
                                .font(.caption)
                                .lineLimit(1)
                            Spacer()
                            Text(TokenVaneFormatters.formatCompactTokens(item.tokens))
                                .font(.caption2)
                                .tabularMetrics()
                                .foregroundStyle(.secondary)
                            Text(TokenVaneFormatters.formatCurrency(item.costMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))
                                .font(.caption.weight(.medium))
                                .tabularMetrics()
                                .frame(minWidth: 64, alignment: .trailing)
                        }
                    }
                }
                .padding(.top, 4)
            }
        }
        .surfaceCard()
    }

    private func sortedLedgerRows(_ rows: [MonthlyDailyLedgerRowDTO]) -> [MonthlyDailyLedgerRowDTO] {
        switch ledgerSort {
        case .date: return rows.sorted { $0.date > $1.date }
        case .cost: return rows.sorted { $0.costMicroUsd > $1.costMicroUsd }
        case .tokens: return rows.sorted { $0.totalTokens > $1.totalTokens }
        }
    }

    private func monthlySummaryCell(title: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title)
                .font(.caption2)
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(.secondary)
            Text(value)
                .font(.headline.weight(.semibold))
                .tracking(VaneTypography.Tracking.kpi)
                .tabularMetrics()
                .lineLimit(1)
                .minimumScaleFactor(0.75)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func comparisonPrimaryValue(_ row: TrendComparisonRowDTO) -> String {
        switch store.trendMetric {
        case .tokens: return TokenVaneFormatters.formatCompactTokens(row.currentTokens)
        case .cost: return TokenVaneFormatters.formatCurrency(row.currentCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)
        case .cacheHit: return TokenVaneFormatters.formatPercent(row.cacheHitRatio * 100.0)
        case .requests: return TokenVaneFormatters.formatExactInt(row.requests)
        }
    }

    private func formatChartYAxisValue(_ v: Double) -> String {
        switch store.trendMetric {
        case .tokens:
            return TokenVaneFormatters.formatCompactTokens(Int64(v))
        case .cost:
            let symbol = store.currency.uppercased() == "CNY" ? "¥" : "$"
            return String(format: "%@%.2f", locale: Locale(identifier: "en_US_POSIX"), symbol, v)
        case .cacheHit:
            return String(format: "%.0f%%", locale: Locale(identifier: "en_US_POSIX"), v)
        case .requests:
            return TokenVaneFormatters.formatExactInt(Int64(v.rounded()))
        }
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
        let maxTicks = 5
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

    private func computedBarWidth(chartWidth: CGFloat, buckets: [Int64], stepMs: Int64) -> CGFloat {
        let plotWidth = max(120.0, chartWidth - 56.0)
        guard let first = buckets.first, let last = buckets.last, stepMs > 0 else {
            return 18.0
        }
        let spanSlots = max(1, Int((last - first) / stepMs) + 1)
        let raw = (plotWidth / CGFloat(spanSlots)) * 0.58
        return min(42.0, max(3.0, raw))
    }

    private func buildScaleEntries(from report: TrendsReportDTO?) -> [SeriesScaleEntry] {
        guard let report else { return [] }
        let dim = store.trendDimension.rawValue
        var seenLabels = Set<String>()
        var result: [SeriesScaleEntry] = []
        for (idx, s) in report.series.prefix(6).enumerated() {
            if seenLabels.insert(s.label).inserted {
                result.append(SeriesScaleEntry(
                    key: s.key,
                    label: s.label,
                    color: TokenVaneFormatters.seriesColor(dimensionKey: dim, seriesKey: s.key, index: idx)
                ))
            }
        }
        return result
    }

    private func metricValue(for pt: TrendPointDTO) -> Double {
        switch store.trendMetric {
        case .tokens:
            return Double(pt.tokens)
        case .cost:
            return TokenVaneFormatters.convertMicroUsd(
                pt.costMicroUsd,
                currency: store.currency,
                rateString: store.usdToCnyRate
            )
        case .cacheHit:
            return pt.cacheHitRatio * 100.0
        case .requests:
            return Double(pt.requests)
        }
    }

    private func flattenedPoints(from report: TrendsReportDTO?, stepSec: TimeInterval) -> [FlatTrendPoint] {
        guard let report else { return [] }
        let selectedSeries = report.series.prefix(6).filter { s in
            store.focusedSeriesKey == nil || store.focusedSeriesKey == s.key
        }
        var out: [FlatTrendPoint] = []
        for s in selectedSeries {
            for p in s.points where (p.tokens > 0 || p.requests > 0 || p.costMicroUsd > 0 || store.trendChartStyle == .line) {
                let val = metricValue(for: p)
                if store.trendChartStyle == .bar && val <= 0 { continue }
                out.append(FlatTrendPoint(
                    seriesKey: s.key,
                    seriesLabel: s.label,
                    date: Date(timeIntervalSince1970: Double(p.bucketStartMs) / 1000.0 + stepSec * 0.5),
                    bucketMs: p.bucketStartMs,
                    value: val,
                    tokens: p.tokens,
                    costMicroUsd: p.costMicroUsd,
                    requests: p.requests
                ))
            }
        }
        return out
    }

    private func previousOverlayPoints(
        current: TrendsReportDTO?,
        previous: TrendsReportDTO?,
        stepSec: TimeInterval
    ) -> [PreviousOverlayPoint] {
        guard store.comparePreviousPeriod,
              store.timeRange != .all,
              let current,
              let previous,
              !current.buckets.isEmpty,
              !previous.buckets.isEmpty else {
            return []
        }

        let targetSeries = previous.series.filter { s in
            store.focusedSeriesKey == nil || store.focusedSeriesKey == s.key
        }
        let pointMaps: [[Int64: TrendPointDTO]] = targetSeries.map { s in
            Dictionary(s.points.map { ($0.bucketStartMs, $0) }, uniquingKeysWith: { first, _ in first })
        }

        let count = min(current.buckets.count, previous.buckets.count)
        var out: [PreviousOverlayPoint] = []
        out.reserveCapacity(count)
        for i in 0..<count {
            let curMs = current.buckets[i]
            let prevMs = previous.buckets[i]
            let date = Date(timeIntervalSince1970: Double(curMs) / 1000.0 + stepSec * 0.5)

            if store.trendMetric == .cacheHit {
                var sumRatio = 0.0
                var samples = 0
                for map in pointMaps {
                    if let pt = map[prevMs], pt.tokens > 0 {
                        sumRatio += pt.cacheHitRatio * 100.0
                        samples += 1
                    }
                }
                let avg = samples > 0 ? sumRatio / Double(samples) : 0.0
                out.append(PreviousOverlayPoint(date: date, bucketMs: curMs, value: avg))
            } else {
                var total = 0.0
                for map in pointMaps {
                    if let pt = map[prevMs] {
                        total += metricValue(for: pt)
                    }
                }
                out.append(PreviousOverlayPoint(date: date, bucketMs: curMs, value: total))
            }
        }
        return out
    }

    private func bucketSummary(bucketMs: Int64, report: TrendsReportDTO?) -> (tokens: Int64, costMicroUsd: Int64, requests: Int64)? {
        guard let report else { return nil }
        var tokens: Int64 = 0
        var cost: Int64 = 0
        var requests: Int64 = 0
        for s in report.series {
            if let focused = store.focusedSeriesKey, s.key != focused { continue }
            if let pt = s.points.first(where: { $0.bucketStartMs == bucketMs }) {
                tokens += pt.tokens
                cost += pt.costMicroUsd
                requests += pt.requests
            }
        }
        return (tokens, cost, requests)
    }

    private func formatMetricScalar(_ v: Double) -> String {
        switch store.trendMetric {
        case .tokens:
            return TokenVaneFormatters.formatCompactTokens(Int64(v.rounded()))
        case .cost:
            let symbol = store.currency.uppercased() == "CNY" ? "¥" : "$"
            let decimals = abs(v) >= 100.0 ? 1 : (abs(v) >= 1.0 || abs(v) < 0.0001 ? 2 : 3)
            return String(format: "%@%.\(decimals)f", locale: Locale(identifier: "en_US_POSIX"), symbol, v)
        case .cacheHit:
            return String(format: "%.1f%%", locale: Locale(identifier: "en_US_POSIX"), v)
        case .requests:
            return TokenVaneFormatters.formatExactInt(Int64(v.rounded()))
        }
    }

    private static let othersColor = Color.secondary.opacity(0.5)
    private static let othersSeriesKey = "__others__"

    private func buildTrendsChartModel(from key: TrendsChartRenderKey) -> TrendsChartModel {
        let report = key.trends
        let granularity = report?.effectiveGranularity ?? key.granularity
        let stepSec = bucketDurationSeconds(for: granularity)
        let stepMs = Int64(stepSec * 1000.0)
        let isSubDay = (granularity == .hourly || granularity == .fifteenMinutes)
        let dimRaw = key.dimension.rawValue

        var seenLabels = Set<String>()
        var scaleEntries: [SeriesScaleEntry] = []
        var colorByKey: [String: Color] = [:]
        if let report {
            // The comparison list can focus a series beyond the six that are drawn by default.
            for (idx, s) in report.series.enumerated() where idx < 6 || s.key == key.focusedSeriesKey {
                if seenLabels.insert(s.label).inserted {
                    let c = TokenVaneFormatters.seriesColor(dimensionKey: dimRaw, seriesKey: s.key, index: idx)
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

        for s in selectedSeries {
            let color = colorByKey[s.key] ?? store.themeAccentColor
            for p in s.points {
                tokensByBucket[p.bucketStartMs, default: 0] += p.tokens
                costByBucket[p.bucketStartMs, default: 0] += p.costMicroUsd
                requestsByBucket[p.bucketStartMs, default: 0] += p.requests

                let val = scalarValue(for: p)
                let pt = FlatTrendPoint(
                    seriesKey: s.key,
                    seriesLabel: s.label,
                    date: Date(timeIntervalSince1970: Double(p.bucketStartMs) / 1000.0 + stepSec * 0.5),
                    bucketMs: p.bucketStartMs,
                    value: val,
                    tokens: p.tokens,
                    costMicroUsd: p.costMicroUsd,
                    requests: p.requests
                )

                if p.tokens > 0 || p.requests > 0 || p.costMicroUsd > 0 {
                    seriesItemsByBucket[p.bucketStartMs, default: []].append(
                        TrendBucketSeriesItem(key: s.key, label: s.label, color: color, value: val)
                    )
                    activePointByBucket[p.bucketStartMs, default: []].append(pt)
                } else if key.chartStyle == .line {
                    activePointByBucket[p.bucketStartMs, default: []].append(pt)
                }

                if p.tokens > 0 || p.requests > 0 || p.costMicroUsd > 0 || key.chartStyle == .line {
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
        if key.comparePrevious,
           key.timeRange != .all,
           let current = report,
           let previous = key.previousTrends,
           !current.buckets.isEmpty,
           !previous.buckets.isEmpty {
            let targetPrevSeries = previous.series.filter { s in
                key.focusedSeriesKey == nil || key.focusedSeriesKey == s.key
            }
            let pointMaps: [[Int64: TrendPointDTO]] = targetPrevSeries.map { s in
                Dictionary(s.points.map { ($0.bucketStartMs, $0) }, uniquingKeysWith: { first, _ in first })
            }
            let count = min(current.buckets.count, previous.buckets.count)
            overlayPoints.reserveCapacity(count)
            for i in 0..<count {
                let curMs = current.buckets[i]
                let prevMs = previous.buckets[i]
                let date = Date(timeIntervalSince1970: Double(curMs) / 1000.0 + stepSec * 0.5)
                if key.metric == .cacheHit {
                    var sumRatio = 0.0
                    var samples = 0
                    for map in pointMaps {
                        if let pt = map[prevMs], pt.tokens > 0 {
                            sumRatio += pt.cacheHitRatio * 100.0
                            samples += 1
                        }
                    }
                    let avg = samples > 0 ? sumRatio / Double(samples) : 0.0
                    overlayPoints.append(PreviousOverlayPoint(date: date, bucketMs: curMs, value: avg))
                    prevByBucket[curMs] = avg
                } else {
                    var total = 0.0
                    for map in pointMaps {
                        if let pt = map[prevMs] {
                            total += scalarValue(for: pt)
                        }
                    }
                    overlayPoints.append(PreviousOverlayPoint(date: date, bucketMs: curMs, value: total))
                    prevByBucket[curMs] = total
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
                cacheHitPct: nil,
                previousValue: prevByBucket[b],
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

    private func formatDelta(_ delta: Double?) -> String {
        guard let delta, delta.isFinite else { return "—" }
        let prefix = delta > 0 ? "+" : ""
        return String(format: "%@%.1f%%", locale: Locale(identifier: "en_US_POSIX"), prefix, delta)
    }

    private func deltaColor(_ delta: Double?) -> Color {
        guard let delta, delta.isFinite else { return .secondary }
        if delta > 0 { return SemanticColors.statusWarning }
        if delta < 0 { return SemanticColors.statusLive }
        return .secondary
    }
}

private func heatmapColor(for level: Int, accent: Color) -> Color {
    switch level {
    case 1: return accent.opacity(0.22)
    case 2: return accent.opacity(0.45)
    case 3: return accent.opacity(0.72)
    case 4: return accent.opacity(0.98)
    default: return SemanticColors.surfaceSubtle
    }
}

private struct HeatmapSlot: Identifiable {
    let col: Int
    let row: Int
    let dateKey: String
    let level: Int
    let cell: HeatmapDayCellDTO?

    var id: String { dateKey }
}

private struct HeatmapMonthLabel: Identifiable {
    let col: Int
    let text: String

    var id: Int { col }
}

private struct HeatmapRenderKey: Equatable {
    let cells: [HeatmapDayCellDTO]
    let year: Int32
    let month: UInt32
}

private struct HeatmapGridModel {
    static let cols = 53
    static let rows = 7

    let slots: [HeatmapSlot?]
    let slotByDateKey: [String: HeatmapSlot]
    let monthLabels: [HeatmapMonthLabel]

    static let empty = HeatmapGridModel(slots: Array(repeating: nil, count: 53 * 7), slotByDateKey: [:], monthLabels: [])

    func slot(col: Int, row: Int) -> HeatmapSlot? {
        guard col >= 0, col < Self.cols, row >= 0, row < Self.rows else { return nil }
        return slots[col * Self.rows + row]
    }

    func slot(forDateKey key: String) -> HeatmapSlot? {
        slotByDateKey[key]
    }

    static func build(cells: [HeatmapDayCellDTO], year: Int, month: Int) -> HeatmapGridModel {
        let cal = Calendar(identifier: .gregorian)
        let today = cal.startOfDay(for: Date())
        let endDate: Date = {
            var comps = DateComponents()
            comps.year = year
            comps.month = month
            comps.day = 1
            guard let firstOfMonth = cal.date(from: comps),
                  let nextMonth = cal.date(byAdding: .month, value: 1, to: firstOfMonth),
                  let lastOfMonth = cal.date(byAdding: .day, value: -1, to: nextMonth) else {
                return today
            }
            return min(lastOfMonth, today)
        }()

        let endWeekdayRow = (cal.component(.weekday, from: endDate) + 5) % 7
        let lastWeekMonday = cal.date(byAdding: .day, value: -endWeekdayRow, to: endDate) ?? endDate
        let firstWeekMonday = cal.date(byAdding: .day, value: -52 * 7, to: lastWeekMonday) ?? endDate

        let levelLookup = ReceiptModelBuilder.computeHeatmapIntensityLevels(cells)
        let cellByDate = Dictionary(cells.map { ($0.date, $0) }, uniquingKeysWith: { first, _ in first })
        let symbols = cal.shortMonthSymbols

        var monthLabels: [HeatmapMonthLabel] = []
        var prevMonth = -1
        var lastLabelCol = -4
        for col in 0..<Self.cols {
            guard let colDate = cal.date(byAdding: .day, value: col * 7, to: firstWeekMonday),
                  colDate <= endDate else {
                continue
            }
            let m = cal.component(.month, from: colDate)
            if m != prevMonth {
                prevMonth = m
                if col - lastLabelCol >= 3 && (Self.cols - col) >= 2 {
                    let symbol = (m >= 1 && m <= symbols.count) ? symbols[m - 1] : "\(m)"
                    monthLabels.append(HeatmapMonthLabel(col: col, text: symbol))
                    lastLabelCol = col
                }
            }
        }

        var slots: [HeatmapSlot?] = Array(repeating: nil, count: Self.cols * Self.rows)
        var slotByDateKey: [String: HeatmapSlot] = [:]
        slotByDateKey.reserveCapacity(371)

        for col in 0..<Self.cols {
            for row in 0..<Self.rows {
                let dayOffset = col * Self.rows + row
                guard let cellDate = cal.date(byAdding: .day, value: dayOffset, to: firstWeekMonday),
                      cellDate <= endDate else {
                    continue
                }
                let c = cal.dateComponents([.year, .month, .day], from: cellDate)
                let key = String(format: "%04d-%02d-%02d", c.year ?? 0, c.month ?? 0, c.day ?? 0)
                let slot = HeatmapSlot(
                    col: col,
                    row: row,
                    dateKey: key,
                    level: levelLookup[key] ?? 0,
                    cell: cellByDate[key]
                )
                slots[dayOffset] = slot
                slotByDateKey[key] = slot
            }
        }

        return HeatmapGridModel(slots: slots, slotByDateKey: slotByDateKey, monthLabels: monthLabels)
    }
}

private struct Heatmap365InteractiveView: View {
    let grid: HeatmapGridModel
    let accentColor: Color
    @Binding var selectedDateKey: String?

    private let topMargin: CGFloat = 14
    private let gridOriginX: CGFloat = 16
    private let spacing: CGFloat = 2

    var body: some View {
        GeometryReader { geo in
            let metrics = layoutMetrics(size: geo.size)
            let selectedSlot = selectedDateKey.flatMap { grid.slot(forDateKey: $0) }

            Canvas { context, _ in
                let weekdayMarks: [(row: Int, text: String)] = [
                    (0, L10n.tr("analytics.heatmap.mon", default: "一")),
                    (2, L10n.tr("analytics.heatmap.wed", default: "三")),
                    (4, L10n.tr("analytics.heatmap.fri", default: "五"))
                ]
                for mark in weekdayMarks {
                    let centerY = topMargin + CGFloat(mark.row) * (metrics.cellSide + spacing) + metrics.cellSide * 0.5
                    let resolved = context.resolve(
                        Text(mark.text)
                            .font(.system(size: 9))
                            .foregroundStyle(.secondary)
                    )
                    context.draw(resolved, at: CGPoint(x: 0, y: centerY), anchor: .leading)
                }

                for label in grid.monthLabels {
                    let x = gridOriginX + CGFloat(label.col) * (metrics.cellSide + spacing)
                    let resolved = context.resolve(
                        Text(label.text)
                            .font(.system(size: 9))
                            .foregroundStyle(.secondary)
                    )
                    context.draw(resolved, at: CGPoint(x: x, y: 0), anchor: .topLeading)
                }

                if let selectedSlot {
                    let colCenterX = gridOriginX + CGFloat(selectedSlot.col) * (metrics.cellSide + spacing) + metrics.cellSide * 0.5
                    var guidePath = Path()
                    guidePath.move(to: CGPoint(x: colCenterX, y: topMargin - 2))
                    guidePath.addLine(to: CGPoint(x: colCenterX, y: topMargin + CGFloat(HeatmapGridModel.rows) * (metrics.cellSide + spacing) - spacing))
                    context.stroke(guidePath, with: .color(accentColor.opacity(0.35)), lineWidth: 1)
                }

                for col in 0..<HeatmapGridModel.cols {
                    for row in 0..<HeatmapGridModel.rows {
                        guard let slot = grid.slot(col: col, row: row) else { continue }
                        let x = gridOriginX + CGFloat(col) * (metrics.cellSide + spacing)
                        let y = topMargin + CGFloat(row) * (metrics.cellSide + spacing)
                        let rect = CGRect(x: x, y: y, width: metrics.cellSide, height: metrics.cellSide)
                        let color = heatmapColor(for: slot.level, accent: accentColor)
                        context.fill(Path(roundedRect: rect, cornerRadius: 1.5), with: .color(color))
                    }
                }

                if let selectedSlot {
                    let x = gridOriginX + CGFloat(selectedSlot.col) * (metrics.cellSide + spacing)
                    let y = topMargin + CGFloat(selectedSlot.row) * (metrics.cellSide + spacing)
                    let ringRect = CGRect(x: x, y: y, width: metrics.cellSide, height: metrics.cellSide).insetBy(dx: -0.75, dy: -0.75)
                    context.stroke(Path(roundedRect: ringRect, cornerRadius: 2), with: .color(Color.primary), lineWidth: 1.5)
                }
            }
            .contentShape(Rectangle())
            .simultaneousGesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { value in
                        let step = metrics.cellSide + spacing
                        guard step > 0 else { return }
                        let col = min(max(Int((value.location.x - gridOriginX) / step), 0), HeatmapGridModel.cols - 1)
                        let row = min(max(Int((value.location.y - topMargin) / step), 0), HeatmapGridModel.rows - 1)
                        if let slot = grid.slot(col: col, row: row) {
                            if selectedDateKey != slot.dateKey {
                                selectedDateKey = slot.dateKey
                            }
                        } else if let colFallback = (0..<HeatmapGridModel.rows).reversed().compactMap({ grid.slot(col: col, row: $0) }).first {
                            if selectedDateKey != colFallback.dateKey {
                                selectedDateKey = colFallback.dateKey
                            }
                        }
                    }
            )
            .sensoryFeedback(.selection, trigger: selectedDateKey)
        }
    }

    private func layoutMetrics(size: CGSize) -> (cellSide: CGFloat, step: CGFloat) {
        let cellW = max(2, (size.width - gridOriginX - CGFloat(HeatmapGridModel.cols - 1) * spacing) / CGFloat(HeatmapGridModel.cols))
        let cellH = max(2, (size.height - topMargin - CGFloat(HeatmapGridModel.rows - 1) * spacing) / CGFloat(HeatmapGridModel.rows))
        let side = min(cellW, cellH)
        return (side, side + spacing)
    }
}

private struct ExportFileItem: Identifiable {
    let id = UUID()
    let url: URL
}

private struct ShareSheetView: UIViewControllerRepresentable {
    let url: URL

    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: [url], applicationActivities: nil)
    }

    func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}
