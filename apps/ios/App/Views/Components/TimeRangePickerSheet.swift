import SwiftUI

public enum ScrubberWindowSpan: String, CaseIterable, Identifiable, Sendable {
    case day24h = "24h"
    case days7 = "7d"
    case days30 = "30d"

    public var id: String { rawValue }

    public var spanMs: Int64 {
        switch self {
        case .day24h: return 86_400_000
        case .days7: return 7 * 86_400_000
        case .days30: return 30 * 86_400_000
        }
    }

    public var stepMs: Int64 {
        switch self {
        case .day24h: return 5 * 60_000
        case .days7: return 15 * 60_000
        case .days30: return 3_600_000
        }
    }

    public var label: String {
        switch self {
        case .day24h: return L10n.tr("range.scrubber.24h", default: "24小时")
        case .days7: return L10n.tr("range.scrubber.7d", default: "7天")
        case .days30: return L10n.tr("range.scrubber.30d", default: "30天")
        }
    }
}

public struct ScrubberTick: Equatable, Identifiable, Sendable {
    public let ms: Int64
    public let label: String

    public var id: Int64 { ms }
}

public enum TimeRangeScrubberMath {
    private static let hourMs: Int64 = 3_600_000
    private static let dayMs: Int64 = 24 * 3_600_000
    private static let posixLocale = Locale(identifier: "en_US_POSIX")

    public static func pickWindow(startMs: Int64, nowMs: Int64) -> ScrubberWindowSpan {
        let span = nowMs - startMs
        if span <= ScrubberWindowSpan.day24h.spanMs {
            return .day24h
        }
        if span <= ScrubberWindowSpan.days7.spanMs {
            return .days7
        }
        return .days30
    }

    public static func snapToStep(_ ms: Int64, stepMs: Int64) -> Int64 {
        guard stepMs > 0 else { return ms }
        return Int64((Double(ms) / Double(stepMs)).rounded()) * stepMs
    }

    public static func buildTicks(
        windowStartMs: Int64,
        windowEndMs: Int64,
        calendar: Calendar = .current
    ) -> [ScrubberTick] {
        let span = windowEndMs - windowStartMs
        guard span > 0 else { return [] }
        let startDate = Date(timeIntervalSince1970: Double(windowStartMs) / 1000.0)
        var ticks: [ScrubberTick] = []

        if span <= dayMs + 1 {
            var comps = calendar.dateComponents([.year, .month, .day, .hour], from: startDate)
            comps.minute = 0
            comps.second = 0
            var cursor = calendar.date(from: comps) ?? startDate
            if Int64(cursor.timeIntervalSince1970 * 1000) < windowStartMs {
                cursor = calendar.date(byAdding: .hour, value: 1, to: cursor) ?? cursor.addingTimeInterval(3600)
            }
            while (calendar.component(.hour, from: cursor) % 6) != 0 {
                cursor = calendar.date(byAdding: .hour, value: 1, to: cursor) ?? cursor.addingTimeInterval(3600)
            }
            var tMs = Int64(cursor.timeIntervalSince1970 * 1000)
            while tMs < windowEndMs {
                let hr = calendar.component(.hour, from: Date(timeIntervalSince1970: Double(tMs) / 1000.0))
                ticks.append(ScrubberTick(ms: tMs, label: String(format: "%02d:00", locale: posixLocale, hr)))
                tMs += 6 * hourMs
            }
            return ticks
        }

        let stepDays = span <= 7 * dayMs + 1 ? 1 : 5
        var cursor = calendar.startOfDay(for: startDate)
        if Int64(cursor.timeIntervalSince1970 * 1000) < windowStartMs {
            cursor = calendar.date(byAdding: .day, value: 1, to: cursor) ?? cursor.addingTimeInterval(86_400)
        }
        while Int64(cursor.timeIntervalSince1970 * 1000) < windowEndMs {
            let c = calendar.dateComponents([.month, .day], from: cursor)
            let label = String(format: "%02d-%02d", locale: posixLocale, c.month ?? 1, c.day ?? 1)
            ticks.append(ScrubberTick(ms: Int64(cursor.timeIntervalSince1970 * 1000), label: label))
            cursor = calendar.date(byAdding: .day, value: stepDays, to: cursor) ?? cursor.addingTimeInterval(Double(stepDays) * 86_400)
        }
        return ticks
    }
}

public struct TimeRangeControlBar: View {
    @Namespace private var activeNamespace
    @Bindable var store: AppStore
    @State private var visualPreset: TimeRangePreset
    @State private var showingCustomSheet = false
    @State private var showingScrubber = false
    @State private var windowSpan: ScrubberWindowSpan = .day24h
    @State private var windowEndMs: Int64 = 0
    @State private var scrubStartMs: Int64 = 0
    @State private var scrubEndMs: Int64 = 0
    @State private var lastLiveCommitTime: TimeInterval = 0
    @State private var pendingThrottleTask: Task<Void, Never>?

    public init(store: AppStore) {
        self.store = store
        self._visualPreset = State(initialValue: store.timeRange)
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            LiquidGlassContainer(spacing: 0) {
                HStack(spacing: 1) {
                    ForEach(TimeRangePreset.allCases) { preset in
                        let active = visualPreset == preset
                        Button {
                            if preset == .custom {
                                if showingScrubber {
                                    withAnimation(.snappy(duration: 0.22)) {
                                        showingScrubber = false
                                    }
                                } else {
                                    openScrubber()
                                }
                            } else {
                                if showingScrubber {
                                    withAnimation(.snappy(duration: 0.22)) {
                                        showingScrubber = false
                                    }
                                }
                                guard store.timeRange != preset else { return }
                                withAnimation(.spring(response: 0.28, dampingFraction: 0.82)) {
                                    visualPreset = preset
                                }
                                Task { await store.selectTimeRange(preset) }
                            }
                        } label: {
                            Text(preset.title)
                                .font(.caption.weight(active ? .semibold : .medium))
                                .tracking(VaneTypography.Tracking.compact)
                                .lineLimit(1)
                                .minimumScaleFactor(0.78)
                                .foregroundStyle(active ? store.themeAccentForeground : Color.secondary)
                                .padding(.horizontal, 6)
                                .frame(minHeight: 32)
                                .frame(maxWidth: .infinity)
                                .background {
                                    if active {
                                        Capsule(style: .continuous)
                                            .fill(store.themeAccentColor)
                                            .matchedGeometryEffect(id: "activeRange", in: activeNamespace)
                                    }
                                }
                                .contentShape(Capsule(style: .continuous))
                        }
                        .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                        .accessibilityIdentifier("rangeBar.\(preset.rawValue)")
                    }
                }
                .padding(3)
                .liquidGlassControl(in: Capsule(style: .continuous), interactive: true, isEnabled: true)
            }
            .accessibilityIdentifier("global.timeRangeBar")
            .sensoryFeedback(.selection, trigger: visualPreset)

            if showingScrubber {
                scrubberPanel
                    .transition(.opacity.combined(with: .move(edge: .top)))
            }
        }
        .onChange(of: store.timeRange) { _, next in
            if visualPreset != next {
                withAnimation(.spring(response: 0.28, dampingFraction: 0.82)) {
                    visualPreset = next
                }
            }
        }
        .onDisappear {
            pendingThrottleTask?.cancel()
            pendingThrottleTask = nil
        }
        .sheet(isPresented: $showingCustomSheet) {
            TimeRangePickerSheet(store: store)
        }
    }

    private var scrubberPanel: some View {
        let windowStartMs = windowEndMs - windowSpan.spanMs
        let isLiveEnd = (windowEndMs - scrubEndMs) < windowSpan.stepMs
        let startLabel = TokenVaneFormatters.formatBucketTimestamp(scrubStartMs, isDateOnly: false)
        let endLabel = isLiveEnd
            ? L10n.tr("range.span.now", default: "现在")
            : TokenVaneFormatters.formatBucketTimestamp(scrubEndMs, isDateOnly: false)

        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                HStack(spacing: 2) {
                    ForEach(ScrubberWindowSpan.allCases) { span in
                        let selected = windowSpan == span
                        Button {
                            switchWindowSpan(span)
                        } label: {
                            Text(span.label)
                                .font(.caption2.weight(selected ? .semibold : .medium))
                                .foregroundStyle(selected ? store.themeAccentForeground : Color.secondary)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 4)
                                .background(
                                    selected ? store.themeAccentColor : Color.clear,
                                    in: Capsule(style: .continuous)
                                )
                        }
                        .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.95))
                    }
                }
                .padding(2)
                .background(SemanticColors.surfaceSubtle, in: Capsule(style: .continuous))

                Spacer(minLength: 4)

                Button {
                    showingCustomSheet = true
                } label: {
                    Image(systemName: "calendar")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.primary)
                        .frame(width: 28, height: 28)
                        .liquidGlassControl(in: Circle(), interactive: true)
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.94))
                .accessibilityIdentifier("rangeBar.calendarButton")

                Button {
                    withAnimation(.snappy(duration: 0.22)) {
                        showingScrubber = false
                    }
                } label: {
                    Text(L10n.tr("range.scrubber.done", default: "完成"))
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(store.themeAccentColor)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                }
                .buttonStyle(.plain)
            }

            Text("\(startLabel) ~ \(endLabel)")
                .font(.caption.weight(.medium))
                .tracking(VaneTypography.Tracking.compact)
                .tabularMetrics()
                .foregroundStyle(.primary)
                .lineLimit(1)

            TimeRangeScrubberTrack(
                windowStartMs: windowStartMs,
                windowEndMs: windowEndMs,
                stepMs: windowSpan.stepMs,
                startMs: scrubStartMs,
                endMs: scrubEndMs,
                accentColor: store.themeAccentColor,
                onChange: { s, e in handleScrubChange(start: s, end: e) },
                onCommit: { s, e in handleScrubCommit(start: s, end: e) }
            )
        }
        .surfaceCard()
        .accessibilityIdentifier("rangeBar.scrubberPanel")
    }

    private func openScrubber() {
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let filter = store.currentFilter
        let rawStart = filter.allTime ? (nowMs - ScrubberWindowSpan.days7.spanMs) : filter.startMs
        let picked = TimeRangeScrubberMath.pickWindow(startMs: rawStart, nowMs: nowMs)
        let winStart = nowMs - picked.spanMs
        windowSpan = picked
        windowEndMs = nowMs
        scrubStartMs = max(winStart, min(rawStart, nowMs - picked.stepMs))
        scrubEndMs = max(scrubStartMs + picked.stepMs, min(filter.endMs, nowMs))
        withAnimation(.snappy(duration: 0.24)) {
            showingScrubber = true
        }
    }

    private func switchWindowSpan(_ next: ScrubberWindowSpan) {
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let winStart = nowMs - next.spanMs
        windowSpan = next
        windowEndMs = nowMs
        let clampedStart = max(winStart, TimeRangeScrubberMath.snapToStep(scrubStartMs, stepMs: next.stepMs))
        let clampedEnd = max(clampedStart + next.stepMs, min(nowMs, scrubEndMs))
        scrubStartMs = min(clampedStart, nowMs - next.stepMs)
        scrubEndMs = max(scrubStartMs + next.stepMs, clampedEnd)
        commitScrubToStore(start: scrubStartMs, end: scrubEndMs)
    }

    private func handleScrubChange(start: Int64, end: Int64) {
        scrubStartMs = start
        scrubEndMs = end
        let nowRef = Date.timeIntervalSinceReferenceDate
        let elapsed = nowRef - lastLiveCommitTime
        if elapsed >= 0.12 {
            pendingThrottleTask?.cancel()
            pendingThrottleTask = nil
            commitScrubToStore(start: start, end: end)
        } else if pendingThrottleTask == nil {
            let delaySec = max(0.02, 0.12 - elapsed)
            pendingThrottleTask = Task {
                try? await Task.sleep(for: .seconds(delaySec))
                guard !Task.isCancelled else { return }
                pendingThrottleTask = nil
                commitScrubToStore(start: scrubStartMs, end: scrubEndMs)
            }
        }
    }

    private func handleScrubCommit(start: Int64, end: Int64) {
        pendingThrottleTask?.cancel()
        pendingThrottleTask = nil
        scrubStartMs = start
        scrubEndMs = end
        commitScrubToStore(start: start, end: end)
    }

    private func commitScrubToStore(start: Int64, end: Int64) {
        let isLive = (windowEndMs - end) < windowSpan.stepMs
        lastLiveCommitTime = Date.timeIntervalSinceReferenceDate
        Task {
            await store.applyPreciseTimeRange(startMs: start, endMs: isLive ? nil : end)
        }
    }
}

private enum ScrubberDragKind {
    case start
    case end
    case move
    case create
}

private struct ScrubberDragState {
    let kind: ScrubberDragKind
    let originMs: Int64
    let originStart: Int64
    let originEnd: Int64
}

private struct TimeRangeScrubberTrack: View {
    let windowStartMs: Int64
    let windowEndMs: Int64
    let stepMs: Int64
    let startMs: Int64
    let endMs: Int64
    let accentColor: Color
    let onChange: (Int64, Int64) -> Void
    let onCommit: (Int64, Int64) -> Void

    @State private var dragState: ScrubberDragState?
    @State private var lastEmitted: (start: Int64, end: Int64)?
    @State private var scrubStepTick = 0

    var body: some View {
        let span = max(Int64(1), windowEndMs - windowStartMs)
        let s = min(max(startMs, windowStartMs), windowEndMs)
        let e = min(max(endMs, s + stepMs), windowEndMs)
        let ticks = TimeRangeScrubberMath.buildTicks(windowStartMs: windowStartMs, windowEndMs: windowEndMs)

        VStack(spacing: 4) {
            GeometryReader { geo in
                let width = max(1, geo.size.width)
                let leftRatio = CGFloat(s - windowStartMs) / CGFloat(span)
                let rightRatio = CGFloat(e - windowStartMs) / CGFloat(span)
                let leftX = leftRatio * width
                let rightX = rightRatio * width
                let bandWidth = max(4, rightX - leftX)

                ZStack(alignment: .leading) {
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .fill(SemanticColors.surfaceSubtle)
                        .overlay(
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .strokeBorder(SemanticColors.hairline, lineWidth: 1)
                        )

                    ForEach(ticks) { tick in
                        let tickX = CGFloat(tick.ms - windowStartMs) / CGFloat(span) * width
                        Rectangle()
                            .fill(SemanticColors.hairline)
                            .frame(width: 1)
                            .frame(maxHeight: .infinity)
                            .offset(x: tickX)
                    }

                    Rectangle()
                        .fill(accentColor.opacity(0.18))
                        .overlay(alignment: .top) {
                            Rectangle()
                                .fill(accentColor)
                                .frame(height: 1.5)
                        }
                        .overlay(alignment: .bottom) {
                            Rectangle()
                                .fill(accentColor)
                                .frame(height: 1.5)
                        }
                        .frame(width: bandWidth)
                        .offset(x: leftX)

                    handleThumb
                        .offset(x: leftX - 4)

                    handleThumb
                        .offset(x: rightX - 4)
                }
                .contentShape(Rectangle())
                .simultaneousGesture(
                    DragGesture(minimumDistance: 0)
                        .onChanged { value in
                            if dragState == nil {
                                let originX = value.startLocation.x
                                let originMs = msFromX(originX, width: width, span: span)
                                let distL = abs(originX - leftX)
                                let distR = abs(originX - rightX)
                                let kind: ScrubberDragKind
                                if distL <= 24 && distL <= distR {
                                    kind = .start
                                } else if distR <= 24 {
                                    kind = .end
                                } else if originX > leftX && originX < rightX {
                                    let bandFillsTrack = Double(e - s) >= Double(span) * 0.90
                                    kind = bandFillsTrack ? .create : .move
                                } else {
                                    kind = .create
                                }
                                dragState = ScrubberDragState(
                                    kind: kind,
                                    originMs: originMs,
                                    originStart: s,
                                    originEnd: e
                                )
                                if kind == .create {
                                    emitClamped(originMs, min(windowEndMs, originMs + stepMs))
                                }
                            }

                            guard let active = dragState else { return }
                            let currentMs = msFromX(value.location.x, width: width, span: span)
                            switch active.kind {
                            case .start:
                                emitClamped(min(currentMs, active.originEnd - stepMs), active.originEnd)
                            case .end:
                                emitClamped(active.originStart, max(currentMs, active.originStart + stepMs))
                            case .move:
                                let bandSpan = active.originEnd - active.originStart
                                let delta = currentMs - active.originMs
                                let nextStart = min(max(active.originStart + delta, windowStartMs), windowEndMs - bandSpan)
                                emitClamped(nextStart, nextStart + bandSpan)
                            case .create:
                                emitClamped(active.originMs, currentMs)
                            }
                        }
                        .onEnded { _ in
                            let finalPair = lastEmitted ?? (s, e)
                            dragState = nil
                            lastEmitted = nil
                            onCommit(finalPair.start, finalPair.end)
                        }
                )
                .sensoryFeedback(.selection, trigger: scrubStepTick)
            }
            .frame(height: 36)

            GeometryReader { geo in
                let width = max(1, geo.size.width)
                ZStack(alignment: .topLeading) {
                    ForEach(ticks) { tick in
                        let tickX = CGFloat(tick.ms - windowStartMs) / CGFloat(span) * width
                        Text(tick.label)
                            .font(.system(size: 10))
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                            .fixedSize()
                            .position(x: min(max(18, tickX), width - 18), y: 7)
                    }
                }
            }
            .frame(height: 14)
        }
    }

    private var handleThumb: some View {
        Capsule(style: .continuous)
            .fill(accentColor)
            .frame(width: 8, height: 28)
            .overlay(
                Capsule(style: .continuous)
                    .fill(Color.white.opacity(0.65))
                    .frame(width: 2, height: 14)
            )
            .shadow(color: Color.black.opacity(0.14), radius: 2, y: 1)
    }

    private func msFromX(_ x: CGFloat, width: CGFloat, span: Int64) -> Int64 {
        let ratio = min(max(Double(x / width), 0.0), 1.0)
        let raw = windowStartMs + Int64((ratio * Double(span)).rounded())
        let snapped = TimeRangeScrubberMath.snapToStep(raw, stepMs: stepMs)
        return min(max(snapped, windowStartMs), windowEndMs)
    }

    private func emitClamped(_ rawA: Int64, _ rawB: Int64) {
        let lo = min(rawA, rawB)
        var hi = max(rawA, rawB)
        if hi - lo < stepMs {
            hi = min(windowEndMs, lo + stepMs)
        }
        let finalLo = max(windowStartMs, min(lo, hi - stepMs))
        let finalHi = min(windowEndMs, max(finalLo + stepMs, hi))
        if let prev = lastEmitted, prev.start == finalLo && prev.end == finalHi {
            return
        }
        lastEmitted = (finalLo, finalHi)
        scrubStepTick &+= 1
        onChange(finalLo, finalHi)
    }
}

public struct TimeRangePickerSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Bindable var store: AppStore

    @State private var mode = 0 // 0 = date range, 1 = precise window
    @State private var startDate: Date
    @State private var endDate: Date
    @State private var preciseStart: Date
    @State private var preciseEnd: Date
    @State private var followNow: Bool

    private let quickWindows: [(label: String, seconds: TimeInterval)] = [
        ("15m", 15 * 60),
        ("1h", 3600),
        ("3h", 3 * 3600),
        ("6h", 6 * 3600),
        ("12h", 12 * 3600),
        ("24h", 24 * 3600),
        ("48h", 48 * 3600)
    ]

    public init(store: AppStore) {
        self.store = store
        let now = Date()
        let cal = Calendar.current
        let today = cal.startOfDay(for: now)
        let initialStart = store.timeRange == .custom
            ? store.customStartDate
            : (cal.date(byAdding: .day, value: -6, to: today) ?? today)
        let initialEnd = store.timeRange == .custom ? store.customEndDate : today
        _startDate = State(initialValue: initialStart)
        _endDate = State(initialValue: initialEnd)

        let pStart = store.customStartMs.map { Date(timeIntervalSince1970: Double($0) / 1000.0) }
            ?? now.addingTimeInterval(-6 * 3600)
        let pEnd = store.customEndMs.map { Date(timeIntervalSince1970: Double($0) / 1000.0) }
            ?? now
        _preciseStart = State(initialValue: pStart)
        _preciseEnd = State(initialValue: pEnd)
        _followNow = State(initialValue: store.customEndMs == nil)
        _mode = State(initialValue: store.customPrecise ? 1 : 0)
    }

    public var body: some View {
        NavigationStack {
            Form {
                Section(L10n.tr("range.sheet.quick_precise", default: "最近时段")) {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 68), spacing: 8)], spacing: 8) {
                        ForEach(quickWindows, id: \.label) { win in
                            Button {
                                let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
                                let startMs = nowMs - Int64(win.seconds * 1000)
                                Task {
                                    await store.applyPreciseTimeRange(startMs: startMs, endMs: nil)
                                    dismiss()
                                }
                            } label: {
                                Text(win.label)
                                    .font(.caption.weight(.medium))
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 7)
                                    .background(SemanticColors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                            }
                            .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                        }
                    }
                    .padding(.vertical, 4)
                }

                Picker(L10n.tr("range.sheet.mode", default: "选择方式"), selection: $mode) {
                    Text(L10n.tr("range.sheet.mode.date", default: "按日期")).tag(0)
                    Text(L10n.tr("range.sheet.mode.precise", default: "精确时刻")).tag(1)
                }
                .pickerStyle(.segmented)

                if mode == 0 {
                    Section(L10n.tr("range.sheet.date_bounds", default: "日期范围")) {
                        DatePicker(
                            L10n.tr("range.sheet.start", default: "开始日期"),
                            selection: $startDate,
                            displayedComponents: .date
                        )
                        DatePicker(
                            L10n.tr("range.sheet.end", default: "结束日期"),
                            selection: $endDate,
                            displayedComponents: .date
                        )
                    }
                } else {
                    Section(L10n.tr("range.sheet.precise_bounds", default: "精确起止时刻")) {
                        DatePicker(
                            L10n.tr("range.sheet.start_time", default: "开始时刻"),
                            selection: $preciseStart,
                            displayedComponents: [.date, .hourAndMinute]
                        )
                        Toggle(L10n.tr("range.sheet.follow_now", default: "跟随当前时间"), isOn: $followNow)
                        if !followNow {
                            DatePicker(
                                L10n.tr("range.sheet.end_time", default: "结束时刻"),
                                selection: $preciseEnd,
                                displayedComponents: [.date, .hourAndMinute]
                            )
                        }
                    }
                }
            }
            .navigationTitle(L10n.tr("range.sheet.title", default: "自定义时间范围"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L10n.tr("pairing.alert.cancel", default: "取消")) {
                        dismiss()
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("range.sheet.apply", default: "应用")) {
                        Task {
                            if mode == 0 {
                                await store.applyCustomDateRange(start: startDate, end: endDate)
                            } else {
                                let startMs = Int64(preciseStart.timeIntervalSince1970 * 1000)
                                let endMs: Int64? = followNow ? nil : Int64(preciseEnd.timeIntervalSince1970 * 1000)
                                await store.applyPreciseTimeRange(startMs: startMs, endMs: endMs)
                            }
                            dismiss()
                        }
                    }
                }
            }
        }
    }
}
