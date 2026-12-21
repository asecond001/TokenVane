import SwiftUI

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
        var cal = Calendar(identifier: .gregorian)
        cal.locale = .current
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

/// One year of days. Cells keep a readable size and scroll sideways, starting at the most recent week.
struct HeatmapCard: View {
    @Environment(\.vaneAccentColor) private var accent
    let store: AppStore
    @State private var grid = HeatmapGridModel.empty
    @State private var selectedDate: String?

    private static let cell: CGFloat = 14
    private static let step: CGFloat = 17
    private static let top: CGFloat = 22

    private var key: HeatmapRenderKey {
        HeatmapRenderKey(
            cells: store.monthly?.heatmap365d ?? [],
            year: store.monthly?.year ?? store.selectedYear,
            month: store.monthly?.month ?? store.selectedMonth
        )
    }

    var body: some View {
        let selected = selectedDate.flatMap { grid.slot(forDateKey: $0) }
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
                }
                .defaultScrollAnchor(.trailing)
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
                Text(L10n.tr("analytics.heatmap.hint", default: "点一天查看用量，颜色越深用量越多"))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            }
        }
        .surfaceCard()
        .onChange(of: key, initial: true) { _, next in
            grid = HeatmapGridModel.build(cells: next.cells, year: Int(next.year), month: Int(next.month))
            if let selectedDate, grid.slot(forDateKey: selectedDate) == nil { self.selectedDate = nil }
        }
        .sensoryFeedback(.selection, trigger: selectedDate)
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
            for slot in grid.slots.compactMap({ $0 }) {
                context.fill(Path(roundedRect: rect(slot), cornerRadius: 3), with: .color(color(slot.level)))
            }
            if let selected {
                context.stroke(
                    Path(roundedRect: rect(selected).insetBy(dx: -0.5, dy: -0.5), cornerRadius: 3.5),
                    with: .color(.primary),
                    lineWidth: 2
                )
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
            let keys = grid.slots.compactMap { $0?.dateKey }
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
    static func text(_ key: String) -> String {
        let parts = key.split(separator: "-").compactMap { Int($0) }
        let calendar = Calendar(identifier: .gregorian)
        guard parts.count == 3,
              let date = calendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2])) else { return key }
        let style = Date.FormatStyle.dateTime.month().day().weekday(.wide)
        return date.formatted(parts[0] == calendar.component(.year, from: Date()) ? style : style.year())
    }
}
