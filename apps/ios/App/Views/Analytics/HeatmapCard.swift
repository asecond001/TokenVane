import SwiftUI

struct HeatmapSlot: Identifiable {
    let col: Int
    let row: Int
    let dateKey: String
    let level: Int
    let cell: HeatmapDayCellDTO?

    var id: String { dateKey }
}

struct HeatmapMonthLabel: Identifiable {
    let col: Int
    let text: String

    var id: Int { col }
}

private struct HeatmapRenderKey: Equatable {
    let monthlyRevision: Int
    let endDate: String?
    let hasMonthly: Bool
}

/// The selected days in weeks and weekdays. Weeks count from a fixed Monday, so they stay valid when the calendar moves.
struct HeatmapSpan: Equatable {
    var startWeek: Int
    var startRow: Int
    var endWeek: Int
    var endRow: Int

    /// Eight corners clockwise from the first day. Every span has all of them (some coincide), so any
    /// outline can turn into any other corner by corner.
    var corners: HeatmapCorners {
        let oneWeek = startWeek == endWeek
        let top = Double(oneWeek ? startRow : 0)
        let bottom = Double(oneWeek ? endRow + 1 : 7)
        let (x0, y0, x1, y1) = (Double(startWeek), Double(startRow), Double(endWeek), Double(endRow + 1))
        return HeatmapCorners(values: SIMD16(
            x0, y0, x0 + 1, y0, x0 + 1, top, x1 + 1, top,
            x1 + 1, y1, x1, y1, x1, bottom, x0, bottom
        ))
    }
}

struct HeatmapCorners: VectorArithmetic {
    var values: SIMD16<Double>

    static var zero: Self { Self(values: .zero) }
    static func + (lhs: Self, rhs: Self) -> Self { Self(values: lhs.values + rhs.values) }
    static func - (lhs: Self, rhs: Self) -> Self { Self(values: lhs.values - rhs.values) }
    mutating func scale(by rhs: Double) { values *= rhs }
    var magnitudeSquared: Double { (values * values).sum() }
}

/// Outline around the selected days that reshapes when the range changes.
struct HeatmapRangeOutline: View, @preconcurrency Animatable {
    var corners: HeatmapCorners
    let originWeek: Int

    var animatableData: HeatmapCorners {
        get { corners }
        set { corners = newValue }
    }

    /// 1 for two neighbouring weeks with days between them, which are two separate boxes. On the way there the
    /// boxes replace the single loop, so the bridge between them fades instead of vanishing at the end.
    /// Weeks that touch at a corner, as in most 7-day ranges, stay one loop that narrows to a point.
    static func splitShare(_ corners: HeatmapCorners) -> Double {
        let v = corners.values
        let bridgeWidth = v[10] - v[2]
        let bridgeLength = v[3] - v[11]
        return (1 - min(1, max(0, bridgeWidth))) * min(1, max(0, bridgeLength * 2))
    }

    var body: some View {
        // Runs through the middle of the 3 pt gaps between days.
        let p = (0..<8).map { index in
            CGPoint(
                x: (corners.values[index * 2] - Double(originWeek)) * HeatmapGridModel.step - 0.5,
                y: HeatmapGridModel.top + corners.values[index * 2 + 1] * HeatmapGridModel.step - 1.5
            )
        }
        let split = Self.splitShare(corners)
        let style = StrokeStyle(lineWidth: 1.5, lineJoin: .round)
        // One of the two is always fully opaque, so the shared edges never dim.
        ZStack {
            Path { Self.addLoop(p, to: &$0) }
                .stroke(.primary, style: style)
                .opacity(min(1, 2 - 2 * split))
            Path { path in
                Self.addLoop([p[0], p[1], CGPoint(x: p[1].x, y: p[6].y), p[7]], to: &path)
                Self.addLoop([CGPoint(x: p[5].x, y: p[2].y), p[3], p[4], p[5]], to: &path)
            }
            .stroke(.primary, style: style)
            .opacity(min(1, 2 * split))
        }
    }

    private static func addLoop(_ points: [CGPoint], to path: inout Path) {
        func length(_ a: CGPoint, _ b: CGPoint) -> CGFloat { hypot(a.x - b.x, a.y - b.y) }
        let loop = points.indices.filter { length(points[$0], points[($0 + points.count - 1) % points.count]) > 0.01 }.map { points[$0] }
        for (index, point) in loop.enumerated() {
            let previous = loop[(index + loop.count - 1) % loop.count]
            let next = loop[(index + 1) % loop.count]
            let radius = min(4, length(point, previous) / 2, length(point, next) / 2)
            func toward(_ other: CGPoint) -> CGPoint {
                let share = radius / length(point, other)
                return CGPoint(x: point.x + (other.x - point.x) * share, y: point.y + (other.y - point.y) * share)
            }
            if index == 0 { path.move(to: toward(previous)) } else { path.addLine(to: toward(previous)) }
            path.addQuadCurve(to: toward(next), control: point)
        }
        if !loop.isEmpty { path.closeSubpath() }
    }
}

struct HeatmapGridModel {
    static let cols = 53
    static let rows = 7
    static let cell: CGFloat = 14
    static let step: CGFloat = 17
    static let top: CGFloat = 22

    let slots: [HeatmapSlot?]
    let slotByDateKey: [String: HeatmapSlot]
    let populatedKeys: [String]
    let monthLabels: [HeatmapMonthLabel]
    /// Pre-batched rounded-rect paths by intensity level (0...4) so Canvas draws in at most 5 fills.
    let levelPaths: [Path]
    /// Week of the first column, counted like `HeatmapSpan`.
    let originWeek: Int

    static let empty = HeatmapGridModel(
        slots: Array(repeating: nil, count: 53 * 7),
        slotByDateKey: [:],
        populatedKeys: [],
        monthLabels: [],
        levelPaths: Array(repeating: Path(), count: 5),
        originWeek: 0
    )

    /// The part of a range (`yyyy-MM-dd`, inclusive) the calendar shows; nil when it shows none of it.
    func span(from startKey: String, to endKey: String) -> HeatmapSpan? {
        guard let first = populatedKeys.first(where: { $0 >= startKey }).flatMap({ slotByDateKey[$0] }),
              let last = populatedKeys.last(where: { $0 <= endKey }).flatMap({ slotByDateKey[$0] }),
              first.dateKey <= last.dateKey else { return nil }
        return HeatmapSpan(startWeek: originWeek + first.col, startRow: first.row, endWeek: originWeek + last.col, endRow: last.row)
    }

    func slot(col: Int, row: Int) -> HeatmapSlot? {
        guard col >= 0, col < Self.cols, row >= 0, row < Self.rows else { return nil }
        return slots[col * Self.rows + row]
    }

    func slot(forDateKey key: String) -> HeatmapSlot? {
        slotByDateKey[key]
    }

    static func build(cells: [HeatmapDayCellDTO], endDateKey: String?) -> HeatmapGridModel {
        var cal = Calendar(identifier: .gregorian)
        cal.locale = .current
        let today = cal.startOfDay(for: Date())
        // The core counts up to this day; later days would look like days without usage.
        let endDate = endDateKey.flatMap { date($0, cal) }.map { min($0, today) } ?? today

        // The core counts 365 days; the days before them in the first week stay empty.
        let startDate = cal.date(byAdding: .day, value: -364, to: endDate) ?? endDate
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
        var populatedKeys: [String] = []
        populatedKeys.reserveCapacity(371)
        var levelPaths = Array(repeating: Path(), count: 5)
        let cornerSize = CGSize(width: 3, height: 3)

        for col in 0..<Self.cols {
            for row in 0..<Self.rows {
                let dayOffset = col * Self.rows + row
                guard let cellDate = cal.date(byAdding: .day, value: dayOffset, to: firstWeekMonday),
                      cellDate >= startDate, cellDate <= endDate else {
                    continue
                }
                let c = cal.dateComponents([.year, .month, .day], from: cellDate)
                let key = String(format: "%04d-%02d-%02d", c.year ?? 0, c.month ?? 0, c.day ?? 0)
                let level = min(4, max(0, levelLookup[key] ?? 0))
                let slot = HeatmapSlot(
                    col: col,
                    row: row,
                    dateKey: key,
                    level: level,
                    cell: cellByDate[key]
                )
                slots[dayOffset] = slot
                slotByDateKey[key] = slot
                populatedKeys.append(key)
                let rect = CGRect(
                    x: CGFloat(col) * Self.step + 1,
                    y: Self.top + CGFloat(row) * Self.step,
                    width: Self.cell,
                    height: Self.cell
                )
                levelPaths[level].addRoundedRect(in: rect, cornerSize: cornerSize)
            }
        }

        return HeatmapGridModel(
            slots: slots,
            slotByDateKey: slotByDateKey,
            populatedKeys: populatedKeys,
            monthLabels: monthLabels,
            levelPaths: levelPaths,
            originWeek: week(of: firstWeekMonday, cal)
        )
    }

    private static func date(_ key: String, _ cal: Calendar) -> Date? {
        let parts = key.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3 else { return nil }
        return cal.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2]))
    }

    private static func week(of monday: Date, _ cal: Calendar) -> Int {
        guard let reference = date("2001-01-01", cal) else { return 0 }
        return (cal.dateComponents([.day], from: reference, to: monday).day ?? 0) / rows
    }
}

/// One year of days. Cells keep a readable size and scroll sideways, starting at the most recent week.
struct HeatmapCard: View {
    @Environment(\.vaneAccentColor) private var accent
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let store: AppStore
    @State private var grid = HeatmapGridModel.empty
    @State private var selectedDate: String?
    /// Last range on the calendar, kept while the outline fades out.
    @State private var outlined: HeatmapSpan?
    @State private var scroll = ScrollPosition(edge: .trailing)
    @State private var viewportWidth: CGFloat = 0

    private static let cell: CGFloat = HeatmapGridModel.cell
    private static let step: CGFloat = HeatmapGridModel.step
    private static let top: CGFloat = HeatmapGridModel.top
    /// Room for the range outline at either end of the year.
    private static let inset: CGFloat = 2

    private var key: HeatmapRenderKey {
        HeatmapRenderKey(
            monthlyRevision: store.monthlyDataRevision,
            endDate: store.monthly.flatMap { report in
                report.heatmapEndDate ?? report.rangeEndMs.map(Self.dayKey)
            },
            hasMonthly: store.monthly != nil
        )
    }

    /// Follows the range control right away instead of waiting for the new report.
    private var span: HeatmapSpan? {
        let filter = store.currentFilter
        return grid.span(from: filter.allTime ? "" : Self.dayKey(filter.startMs), to: Self.dayKey(filter.endMs))
    }

    private static func dayKey(_ ms: Int64) -> String {
        TokenVaneFormatters.formatDayKey(Date(timeIntervalSince1970: Double(ms) / 1000))
    }

    var body: some View {
        let selected = selectedDate.flatMap { grid.slot(forDateKey: $0) }
        let span = span
        VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .top, spacing: 10) {
                VStack(spacing: 0) {
                    ForEach(0..<HeatmapGridModel.rows, id: \.self) { row in
                        Text(weekday(row))
                            .font(.caption2)
                            .foregroundStyle(SemanticColors.textSecondary)
                            .frame(height: Self.step)
                    }
                }
                .dynamicTypeSize(...DynamicTypeSize.xLarge)
                .padding(.top, Self.top - 1)
                .accessibilityHidden(true)

                ScrollView(.horizontal, showsIndicators: false) {
                    days(selected)
                        .overlay {
                            if let outlined {
                                HeatmapRangeOutline(corners: outlined.corners, originWeek: grid.originWeek)
                                    .opacity(span == nil ? 0 : 1)
                                    .allowsHitTesting(false)
                                    .accessibilityHidden(true)
                            }
                        }
                        .padding(.horizontal, Self.inset)
                }
                .defaultScrollAnchor(.trailing)
                .scrollPosition($scroll)
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width in
                    viewportWidth = width
                    if let span { reveal(span) }
                }
            }

            if let selected {
                VStack(alignment: .leading, spacing: 3) {
                    Text(DayLabel.text(selected.dateKey))
                        .fontWeight(.semibold)
                    Text(summary(selected))
                        .font(.footnote)
                        .foregroundStyle(SemanticColors.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .monospacedDigit()
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("stats.heatmapSelection")
            } else {
                Text(span == nil
                    ? L10n.tr("analytics.heatmap.hint_outside", default: "点一天看用量，所选区间不在图中")
                    : L10n.tr("analytics.heatmap.hint", default: "点一天看用量，颜色越浓越多，线框为所选区间"))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            }
        }
        .surfaceCard()
        .onChange(of: key, initial: true) { _, next in
            grid = HeatmapGridModel.build(cells: store.monthly?.heatmap365d ?? [], endDateKey: next.endDate)
            if let selectedDate, grid.slot(forDateKey: selectedDate) == nil { self.selectedDate = nil }
        }
        .onChange(of: span, initial: true) { previous, next in
            // A day looked up in the last range would hide the note about this one.
            if previous != next { selectedDate = nil }
            // Later outlines grow out of the last one, unless the calendar has moved away from it.
            let weeks = grid.originWeek..<(grid.originWeek + HeatmapGridModel.cols)
            let growsFromLast = outlined.map { weeks.contains($0.startWeek) || weeks.contains($0.endWeek) } ?? false
            let animation: Animation? = !growsFromLast || reduceMotion ? nil : .smooth(duration: 0.42)
            withAnimation(animation) {
                if let next {
                    outlined = next
                    reveal(next)
                }
            }
        }
        .sensoryFeedback(.selection, trigger: selectedDate)
    }

    /// Scrolls the range into view: centered when it fits, otherwise at its most recent day.
    private func reveal(_ span: HeatmapSpan) {
        guard viewportWidth > 0 else { return }
        let start = CGFloat(span.startWeek - grid.originWeek) * Self.step
        let end = CGFloat(span.endWeek - grid.originWeek + 1) * Self.step
        let content = CGFloat(HeatmapGridModel.cols) * Self.step + Self.inset * 2
        let x = end - start <= viewportWidth ? (start + end - viewportWidth) / 2 : end - viewportWidth
        scroll.scrollTo(x: min(max(0, x + Self.inset), max(0, content - viewportWidth)))
    }

    private func days(_ selected: HeatmapSlot?) -> some View {
        Canvas { context, _ in
            for label in grid.monthLabels {
                context.draw(
                    Text(label.text).font(.caption2).foregroundStyle(SemanticColors.textSecondary),
                    at: CGPoint(x: CGFloat(label.col) * Self.step + 1, y: 0),
                    anchor: .topLeading
                )
            }
            for level in 0..<grid.levelPaths.count {
                let path = grid.levelPaths[level]
                if !path.isEmpty {
                    context.fill(path, with: .color(color(level)))
                }
            }
            if let selected {
                // A dot rather than a frame, which would read as another selected range.
                context.fill(Path(ellipseIn: rect(selected).insetBy(dx: 4, dy: 4)), with: .color(.primary))
            }
        }
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .frame(width: CGFloat(HeatmapGridModel.cols) * Self.step, height: Self.top + CGFloat(HeatmapGridModel.rows) * Self.step)
        .contentShape(Rectangle())
        .onTapGesture(coordinateSpace: .local) { point in
            let col = min(max(Int(point.x / Self.step), 0), HeatmapGridModel.cols - 1)
            let row = min(max(Int((point.y - Self.top) / Self.step), 0), HeatmapGridModel.rows - 1)
            if let slot = grid.slot(col: col, row: row) { selectedDate = slot.dateKey }
        }
        .accessibilityElement()
        .accessibilityLabel(L10n.tr("analytics.heatmap.title", default: "年度活跃"))
        .accessibilityValue(selected.map { "\(DayLabel.text($0.dateKey))，\(summary($0))" } ?? "")
        .accessibilityAdjustableAction { direction in
            let keys = grid.populatedKeys
            let index = selectedDate.flatMap { keys.firstIndex(of: $0) } ?? keys.count
            let next = direction == .increment ? index + 1 : index - 1
            if keys.indices.contains(next) { selectedDate = keys[next] }
        }
        .accessibilityIdentifier("stats.heatmap")
    }

    private func rect(_ slot: HeatmapSlot) -> CGRect {
        CGRect(x: CGFloat(slot.col) * Self.step + 1, y: Self.top + CGFloat(slot.row) * Self.step, width: Self.cell, height: Self.cell)
    }

    private func color(_ level: Int) -> Color {
        switch level {
        case 1: return accent.opacity(0.28)
        case 2: return accent.opacity(0.5)
        case 3: return accent.opacity(0.74)
        case 4: return accent
        default: return Color.primary.opacity(0.08)
        }
    }

    private func weekday(_ row: Int) -> String {
        switch row {
        case 0: return L10n.tr("analytics.heatmap.mon", default: "一")
        case 2: return L10n.tr("analytics.heatmap.wed", default: "三")
        case 4: return L10n.tr("analytics.heatmap.fri", default: "五")
        default: return " "
        }
    }

    private func summary(_ slot: HeatmapSlot) -> String {
        guard let cell = slot.cell, cell.totalTokens > 0 || cell.requests > 0 else {
            return L10n.tr("analytics.heatmap.none", default: "没有用量")
        }
        var parts = [
            "\(TokenVaneFormatters.formatCompactTokens(cell.totalTokens)) Token",
            store.money(cell.costMicroUsd),
            L10n.trFormat("metric.requests_count", default: "%@ 次请求", TokenVaneFormatters.formatExactInt(cell.requests))
        ]
        if let model = cell.topModel, !model.isEmpty { parts.append(model) }
        return parts.joined(separator: " · ")
    }
}

/// "12月21日 星期一" for a `yyyy-MM-dd` key, with the year once it is not the current one.
enum DayLabel {
    private static let gregorianCalendar = Calendar(identifier: .gregorian)

    static func text(_ key: String) -> String {
        let parts = key.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3,
              let date = gregorianCalendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2])) else { return key }
        let style = Date.FormatStyle.dateTime.month().day().weekday(.wide)
        return date.formatted(parts[0] == gregorianCalendar.component(.year, from: Date()) ? style : style.year())
    }
}
