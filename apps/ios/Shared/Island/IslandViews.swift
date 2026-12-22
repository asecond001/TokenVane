import SwiftUI

/// Offers its content at most this much width. `ViewThatFits` inside then picks a wording that stays whole on every
/// model: iOS clips what is wider, and the island grows over the status bar clock before it does.
struct IslandLimit: Layout {
    /// Room beside the camera on the narrowest models.
    static let compact: CGFloat = 52
    static let minimal: CGFloat = 36
    /// Room beside the camera in the expanded island.
    static let expandedSide: CGFloat = 100
    /// Room below the camera. The island stops growing at 160 points, and what is lower meets its round corners.
    static let expandedHeight: CGFloat = 88

    var width: CGFloat = .infinity
    var height: CGFloat = .infinity

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        subviews.first?.sizeThatFits(limited(proposal)) ?? .zero
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        subviews.first?.place(at: CGPoint(x: bounds.midX, y: bounds.midY), anchor: .center, proposal: limited(proposal))
    }

    private func limited(_ proposal: ProposedViewSize) -> ProposedViewSize {
        // The height iOS offers varies between passes, even where the island could still grow; the limit does not.
        ProposedViewSize(
            width: width.isFinite ? min(proposal.width ?? width, width) : proposal.width,
            height: height.isFinite ? height : proposal.height
        )
    }
}

/// The first wording that fits; never an ellipsis. `ViewThatFits` traps on repeated ids, so wordings that can be
/// equal are told apart by position, here and below.
struct FittingText: View {
    let candidates: [String]

    init(_ candidates: [String]) { self.candidates = candidates }

    var body: some View {
        ViewThatFits(in: .horizontal) {
            ForEach(Array(candidates.enumerated()), id: \.offset) { _, text in
                Text(text).lineLimit(1).fixedSize()
            }
        }
    }
}

struct IslandResetText: View {
    let reset: IslandReset

    init(_ reading: IslandReading, now: Date) {
        reset = IslandReset(resetsAt: reading.resetsAt, now: now)
    }

    var body: some View {
        switch reset {
        case .countdown(let range):
            // A running timer asks for all the width there is. Its longest text reserves just enough.
            let hours = range.upperBound.timeIntervalSince(range.lowerBound) / 3600
            Text(hours >= 10 ? "00:00:00" : hours >= 1 ? "0:00:00" : "00:00")
                .fixedSize()
                .hidden()
                .overlay(alignment: .trailing) {
                    Text(timerInterval: range, countsDown: true)
                        .multilineTextAlignment(.trailing)
                        .fixedSize(horizontal: false, vertical: true)
                }
        case .moment(let text): Text(text).fixedSize()
        case .resetting: Text(L10n.tr("quota.resetting_soon", default: "即将重置")).fixedSize()
        case .newCycle: Text(L10n.tr("quota.new_cycle", default: "新周期")).fixedSize()
        }
    }

    var needsLabel: Bool {
        switch reset {
        case .countdown, .moment: true
        case .resetting, .newCycle: false
        }
    }
}

// MARK: - Compact

public struct IslandCompactLeading: View {
    let content: IslandContent

    public init(_ content: IslandContent) { self.content = content }

    public var body: some View {
        IslandLimit(width: IslandLimit.compact) {
            // A telling name in small type goes before a shorter one in large type.
            ViewThatFits(in: .horizontal) {
                ForEach(Array(names.enumerated()), id: \.offset) { _, name in
                    label(name, font: .caption.weight(.semibold))
                    label(name, font: .system(size: 11, weight: .semibold))
                }
            }
        }
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .foregroundStyle(.white)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(content.accessibilityText)
    }

    private var names: [String] {
        let window = content.tracked.window
        let duration = window.duration ?? L10n.tr("live.window.quota", default: "额度")
        switch content.style {
        case .claude: return [window.model, duration].compactMap { $0 }
        // Its windows are all five hours long; the model tells them apart.
        case .minimax:
            let family = window.model?.split(separator: "-").first.map(String.init)
            return [window.model, family == window.model ? nil : family, duration].compactMap { $0 }
        case .antigravity:
            switch window.pool {
            case .gemini: return ["Gemini"]
            case .thirdParty: return ["Cl/GPT"]
            case nil: return [duration]
            }
        case .codex, .kimi: return [duration]
        case .generic:
            let code = TokenVaneFormatters.providerShortCode(content.providerId)
            return [window.duration.map { "\(code) \($0)" }, code].compactMap { $0 }
        }
    }

    @ViewBuilder private func label(_ name: String, font: Font) -> some View {
        let text = Text(name).font(font).lineLimit(1).fixedSize()
        switch content.style {
        case .antigravity where content.tracked.window.pool != nil: arched(text)
        case .generic: text.foregroundStyle(TokenVaneFormatters.providerColor(content.providerId))
        default:
            HStack(spacing: 4) {
                mark
                text.fontDesign(content.style == .codex ? .monospaced : .default)
            }
        }
    }

    @ViewBuilder private var mark: some View {
        switch content.style {
        case .claude:
            ZStack {
                Circle().stroke(.white.opacity(0.2), lineWidth: 2.5)
                Circle().trim(from: 0, to: content.tracked.fraction)
                    .stroke(islandGaugeColor(content.tracked, .claude), style: StrokeStyle(lineWidth: 2.5, lineCap: .round))
                    .rotationEffect(.degrees(-90))
                BurstMark().fill(IslandStyle.claude.tint).padding(5)
            }
            .padding(1.25)
            .frame(width: 21, height: 21)
        case .kimi: MoonGauge(reading: content.tracked, size: 18)
        case .minimax: WaveGauge(reading: content.tracked, bars: 5).frame(height: 16)
        default: BrandMark(style: content.style, size: 16)
        }
    }

    /// The pool's name under an arch that holds what is left of it.
    private func arched(_ name: some View) -> some View {
        name
            .padding(.top, 7)
            .background(alignment: .top) { ArchGauge(reading: content.tracked).frame(height: 7) }
    }
}

public struct IslandCompactTrailing: View {
    let content: IslandContent

    public init(_ content: IslandContent) { self.content = content }

    public var body: some View {
        IslandLimit(width: IslandLimit.compact) {
            ViewThatFits(in: .horizontal) { options }
        }
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .foregroundStyle(islandValueColor(content.tracked))
        .accessibilityHidden(true)
    }

    @ViewBuilder private var options: some View {
        if content.tracked.isStale {
            let stale = L10n.tr("live.stale", default: "待刷新")
            Text(stale).font(.caption.weight(.semibold)).fixedSize()
            Text(stale).font(.system(size: 11, weight: .semibold)).fixedSize()
        } else {
            switch content.style {
            case .codex:
                HStack(spacing: 5) {
                    pairedBars
                    percent(.footnote.weight(.bold)).monospaced()
                }
                percent(.footnote.weight(.bold)).monospaced()
            case .antigravity where content.tracked.window.pool != nil:
                // The leading side is taken by the pool's name.
                timed(.caption2, .footnote.weight(.bold))
                timed(.system(size: 11), .system(size: 12, weight: .bold))
                timed(.system(size: 11), .system(size: 11, weight: .bold))
            case .claude, .kimi: percent(.footnote.weight(.bold)).fontDesign(.rounded)
            default: percent(.footnote.weight(.bold))
            }
            percent(.system(size: 13, weight: .bold))
        }
    }

    private func timed(_ font: Font, _ percentFont: Font) -> some View {
        HStack(spacing: 3) {
            Text(content.tracked.window.duration ?? "").font(font).foregroundStyle(.white.opacity(0.75)).fixedSize()
            percent(percentFont)
        }
    }

    private func percent(_ font: Font) -> some View {
        Text(content.tracked.shortPercent).font(font).monospacedDigit().lineLimit(1).fixedSize()
    }

    /// Two upright bars: the tracked window and the plan's other one.
    @ViewBuilder private var pairedBars: some View {
        let shown = content.readings(limit: 2)
        if shown.count > 1 {
            HStack(spacing: 2) {
                ForEach(shown) { item in
                    ZStack(alignment: .bottom) {
                        Capsule().fill(.white.opacity(0.2))
                        Capsule().fill(islandGaugeColor(item, .codex)).frame(height: 15 * item.fraction)
                    }
                    .frame(width: 3, height: 15)
                    .opacity(item.id == content.tracked.id ? 1 : 0.55)
                }
            }
        }
    }
}

// MARK: - Minimal

/// The brand's gauge above the figure. A ring would leave no room for "100%".
public struct IslandMinimal: View {
    let content: IslandContent

    public init(_ content: IslandContent) { self.content = content }

    public var body: some View {
        IslandLimit(width: IslandLimit.minimal) {
            VStack(spacing: 1) {
                gauge
                if content.tracked.isStale {
                    Image(systemName: "arrow.clockwise").font(.system(size: 10, weight: .bold))
                } else {
                    Text(content.tracked.shortPercent)
                        .font(.system(size: 11, weight: .bold, design: content.style == .codex ? .monospaced : .rounded))
                        .monospacedDigit()
                        .fixedSize()
                }
            }
        }
        .foregroundStyle(islandValueColor(content.tracked))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(content.accessibilityText)
    }

    @ViewBuilder private var gauge: some View {
        switch content.style {
        case .claude: BrandMark(style: .claude, size: 12)
        case .codex: PromptMark().fill(IslandStyle.codex.tint).frame(width: 11, height: 11)
        case .antigravity: ArchGauge(reading: content.tracked, lineWidth: 2.5).frame(width: 24, height: 9)
        case .kimi: MoonGauge(reading: content.tracked, size: 12)
        case .minimax: WaveGauge(reading: content.tracked, bars: 6).frame(height: 11)
        case .generic:
            Text(TokenVaneFormatters.providerShortCode(content.providerId).prefix(2))
                .font(.system(size: 10, weight: .bold))
                .foregroundStyle(TokenVaneFormatters.providerColor(content.providerId))
        }
    }
}

// MARK: - Expanded

public struct IslandExpandedLeading: View {
    let content: IslandContent

    public init(_ content: IslandContent) { self.content = content }

    public var body: some View {
        IslandLimit(width: IslandLimit.expandedSide) {
            ViewThatFits(in: .horizontal) {
                ForEach(Array(names.enumerated()), id: \.offset) { _, name in
                    label(name, font: .subheadline.weight(.semibold))
                    label(name, font: .system(size: 13, weight: .semibold))
                }
            }
        }
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .foregroundStyle(.white)
        .padding(.leading, 4)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(content.accessibilityText)
    }

    private var names: [String] {
        content.style == .generic
            ? [content.providerName, TokenVaneFormatters.providerShortCode(content.providerId)]
            : [content.style.brandName]
    }

    private func label(_ name: String, font: Font) -> some View {
        HStack(spacing: 6) {
            if content.style != .generic { BrandMark(style: content.style, size: 18) }
            Text(name).font(font).fontDesign(content.style == .codex ? .monospaced : .default).lineLimit(1).fixedSize()
        }
    }
}

/// When the tracked window starts over.
public struct IslandExpandedTrailing: View {
    let content: IslandContent

    public init(_ content: IslandContent) { self.content = content }

    public var body: some View {
        let reset = IslandResetText(content.tracked, now: content.now)
        VStack(alignment: .trailing, spacing: 0) {
            if reset.needsLabel {
                Text(L10n.tr("live.reset_label", default: "重置")).font(.caption2).foregroundStyle(.white.opacity(0.65))
            }
            reset
                .font(.footnote.weight(.semibold))
                .monospacedDigit()
                .fontDesign(content.style == .codex ? .monospaced : .default)
        }
        .lineLimit(1)
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .foregroundStyle(.white)
        .padding(.trailing, 4)
    }
}

public struct IslandExpandedBottom: View {
    let content: IslandContent

    public init(_ content: IslandContent) { self.content = content }

    public var body: some View {
        IslandLimit(height: IslandLimit.expandedHeight) {
            // With larger text the figures keep the room, and today's total stays in the app.
            ViewThatFits(in: .vertical) {
                VStack(alignment: .leading, spacing: 5) {
                    quota
                    FittingText(content.footers)
                        .font(.caption2)
                        .monospacedDigit()
                        .foregroundStyle(.white.opacity(0.7))
                        // Clear of the island's round lower corners.
                        .padding(.horizontal, 14)
                        .frame(maxWidth: .infinity)
                }
                quota.padding(.bottom, 6)
            }
        }
        .foregroundStyle(.white)
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .padding(.horizontal, 4)
    }

    @ViewBuilder private var quota: some View {
        switch content.style {
        case .claude: ClaudeSession(content: content)
        case .codex: CodexTerminal(content: content)
        case .antigravity: AntigravityPools(content: content)
        case .kimi: KimiPhases(content: content)
        case .minimax: MiniMaxModels(content: content)
        case .generic: GenericQuota(content: content)
        }
    }
}

private struct RemainingFigure: View {
    let reading: IslandReading
    var font: Font = .title2.weight(.bold)

    var body: some View {
        Text(reading.isStale ? L10n.tr("live.stale", default: "待刷新") : reading.exactPercent)
            .font(font)
            .monospacedDigit()
            .foregroundStyle(islandValueColor(reading))
            .lineLimit(1)
            .fixedSize()
    }
}

/// "剩余 · 5 小时"; a stale figure is not labelled as what is left.
private func remainingNames(_ window: IslandWindow, stale: Bool) -> [String] {
    [window.fullName, window.durationName].map { stale ? $0 : L10n.trFormat("live.left_of", default: "剩余 · %@", $0) }
}

/// Claude: one session, with the time that is left right under the quota that is left.
private struct ClaudeSession: View {
    let content: IslandContent

    var body: some View {
        let tracked = content.tracked
        VStack(alignment: .leading, spacing: 4) {
            headline
            Grid(alignment: .leading, horizontalSpacing: 8, verticalSpacing: 3) {
                GridRow {
                    caption(L10n.tr("live.window.quota", default: "额度"))
                    BarGauge(reading: tracked, style: .claude)
                }
                if !tracked.isStale, let cycle = tracked.cycle(now: content.now) {
                    GridRow {
                        caption(L10n.tr("live.time", default: "时间"))
                        ProgressView(timerInterval: cycle, countsDown: true) { EmptyView() } currentValueLabel: { EmptyView() }
                            .tint(.white.opacity(0.6))
                            .frame(height: 6)
                    }
                }
            }
        }
    }

    /// The tracked window in full first, then as many of the others as fit beside it.
    private var headline: some View {
        let names = remainingNames(content.tracked.window, stale: content.tracked.isStale)
        let most = min(3, content.companions.count)
        return ViewThatFits(in: .horizontal) {
            ForEach((0...most).reversed(), id: \.self) { count in
                headline(names[0], others: content.companions.prefix(count))
            }
            headline(names[1], others: [])
        }
    }

    private func headline(_ name: String, others: ArraySlice<IslandReading>) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 7) {
            RemainingFigure(reading: content.tracked).fontDesign(.rounded)
            Text(name).font(.caption).foregroundStyle(.white.opacity(0.75)).lineLimit(1).fixedSize()
            Spacer(minLength: 7)
            row(others)
        }
    }

    private func caption(_ text: String) -> some View {
        Text(text).font(.caption2).foregroundStyle(.white.opacity(0.65)).fixedSize()
    }

    private func row(_ items: ArraySlice<IslandReading>) -> some View {
        HStack(spacing: 12) {
            ForEach(items) { item in
                HStack(spacing: 4) {
                    Text(item.window.model ?? item.window.durationName).foregroundStyle(.white.opacity(0.75))
                    Text(item.exactPercent).fontWeight(.semibold).monospacedDigit().foregroundStyle(islandValueColor(item))
                }
                .fixedSize()
            }
        }
        .font(.caption)
    }
}

/// Codex: its windows as lines of terminal output, the tracked one behind the prompt.
private struct CodexTerminal: View {
    let content: IslandContent

    var body: some View {
        Grid(alignment: .leading, horizontalSpacing: 8, verticalSpacing: 5) {
            ForEach(content.readings(limit: 3)) { item in
                let isTracked = item.id == content.tracked.id
                GridRow {
                    Text(verbatim: isTracked ? "›" : " ").foregroundStyle(IslandStyle.codex.tint)
                    Text(item.window.duration ?? item.window.durationName).fixedSize()
                    CellGauge(reading: item)
                    Text(isTracked && item.isStale ? L10n.tr("live.stale", default: "待刷新") : item.exactPercent)
                        .foregroundStyle(islandValueColor(item))
                        .fixedSize()
                        .gridColumnAlignment(.trailing)
                }
                .font(isTracked ? .subheadline.weight(.bold) : .footnote)
                .opacity(isTracked ? 1 : 0.75)
            }
        }
        .monospaced()
        .lineLimit(1)
    }
}

/// Antigravity: its own models beside Claude and GPT, which are metered apart.
private struct AntigravityPools: View {
    let content: IslandContent

    var body: some View {
        let all = content.readings(limit: 7)
        let pools: [IslandWindow.Pool] = [.gemini, .thirdParty].filter { pool in all.contains { $0.window.pool == pool } }
        HStack(alignment: .top, spacing: 14) {
            if content.tracked.window.pool == nil {
                // An estimate from the plan alone knows no pools.
                ForEach(content.readings(limit: 2)) { item in
                    column(nil, [item])
                }
            } else {
                ForEach(pools, id: \.self) { pool in
                    column(pool, all.filter { $0.window.pool == pool }.prefix(2).map { $0 })
                }
            }
        }
    }

    private func column(_ pool: IslandWindow.Pool?, _ items: [IslandReading]) -> some View {
        let isTracked = items.contains { $0.id == content.tracked.id }
        return VStack(alignment: .leading, spacing: 4) {
            if let name = items.first?.window.poolName {
                Text(name)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(isTracked ? IslandStyle.antigravity.tint : .white.opacity(0.7))
                    .fixedSize()
            }
            ForEach(items) { item in
                let isTrackedItem = item.id == content.tracked.id
                VStack(spacing: 3) {
                    HStack(alignment: .firstTextBaseline, spacing: 4) {
                        Text(item.window.durationName).font(.caption2).foregroundStyle(.white.opacity(0.75))
                        Spacer(minLength: 4)
                        Text(isTrackedItem && item.isStale ? L10n.tr("live.stale", default: "待刷新") : item.exactPercent)
                            .font(isTrackedItem ? .footnote.weight(.bold) : .caption.weight(.semibold))
                            .monospacedDigit()
                            .foregroundStyle(islandValueColor(item))
                    }
                    .fixedSize(horizontal: false, vertical: true)
                    BarGauge(reading: item, style: .antigravity, height: 4)
                }
                .opacity(isTrackedItem ? 1 : 0.75)
            }
        }
        .lineLimit(1)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Kimi: a moon for each of its three tiers.
private struct KimiPhases: View {
    let content: IslandContent

    var body: some View {
        HStack(alignment: .center, spacing: 6) {
            ForEach(content.readings(limit: 3)) { item in
                let isTracked = item.id == content.tracked.id
                HStack(spacing: 7) {
                    MoonGauge(reading: item, size: isTracked ? 34 : 24)
                    VStack(alignment: .leading, spacing: 0) {
                        Text(isTracked && item.isStale ? L10n.tr("live.stale", default: "待刷新") : item.exactPercent)
                            .font(isTracked ? .headline.weight(.bold) : .footnote.weight(.semibold))
                            .fontDesign(.rounded)
                            .monospacedDigit()
                            .foregroundStyle(islandValueColor(item))
                        Text(item.window.durationName).font(.caption2).foregroundStyle(.white.opacity(0.75))
                    }
                    .lineLimit(1)
                    .fixedSize()
                }
                .frame(maxWidth: .infinity)
            }
        }
        .frame(minHeight: 44)
    }
}

/// MiniMax: every model has a five-hour window of its own.
private struct MiniMaxModels: View {
    let content: IslandContent

    var body: some View {
        let tracked = content.tracked
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                FittingText([tracked.window.model, tracked.window.durationName].compactMap { $0 })
                    .font(.footnote.weight(.semibold))
                Spacer(minLength: 0)
                RemainingFigure(reading: tracked, font: .title3.weight(.bold))
            }
            GeometryReader { proxy in
                let step: CGFloat = 6
                WaveGauge(reading: tracked, bars: max(1, Int(proxy.size.width / step)), barWidth: 3, spacing: 3)
            }
            .frame(height: 15)
            HStack(spacing: 14) {
                if tracked.window.model != nil {
                    Text(tracked.window.durationName).foregroundStyle(.white.opacity(0.75)).fixedSize()
                }
                if let other = content.companions.first {
                    HStack(spacing: 4) {
                        FittingText([other.window.model, other.window.durationName].compactMap { $0 })
                            .foregroundStyle(.white.opacity(0.75))
                        Text(other.exactPercent).fontWeight(.semibold).monospacedDigit()
                            .foregroundStyle(islandValueColor(other)).fixedSize()
                    }
                }
            }
            .font(.caption)
        }
    }
}

private struct GenericQuota: View {
    let content: IslandContent

    var body: some View {
        let tracked = content.tracked
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 7) {
                RemainingFigure(reading: tracked, font: .headline.weight(.bold))
                FittingText(remainingNames(tracked.window, stale: tracked.isStale))
                    .font(.caption).foregroundStyle(.white.opacity(0.75))
                Spacer(minLength: 0)
            }
            ProgressView(value: tracked.fraction)
                .tint(tracked.isStale ? .secondary : TokenVaneFormatters.quotaSeverityColor(usedPercent: tracked.usedPercent))
        }
    }
}
