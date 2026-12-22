import SwiftUI

extension IslandStyle {
    var tint: Color {
        switch self {
        case .claude: Color(red: 0.90, green: 0.50, blue: 0.35)
        case .codex: Color(red: 0.24, green: 0.76, blue: 0.58)
        case .antigravity: Color(red: 0.45, green: 0.58, blue: 1.0)
        case .kimi: Color(red: 0.36, green: 0.80, blue: 0.91)
        case .minimax: Color(red: 0.95, green: 0.42, blue: 0.62)
        case .generic: Color(red: 0.55, green: 0.62, blue: 0.72)
        }
    }

    /// Short enough to stand beside the camera.
    var brandName: String {
        switch self {
        case .claude: "Claude"
        case .codex: "Codex"
        case .antigravity: "Antigravity"
        case .kimi: "Kimi"
        case .minimax: "MiniMax"
        case .generic: ""
        }
    }
}

/// White until the quota runs low; the brand colour stays with the graphics.
func islandValueColor(_ reading: IslandReading) -> Color {
    if reading.isStale { return .white.opacity(0.6) }
    if reading.usedPercent >= 95 { return Color(red: 1.0, green: 0.42, blue: 0.40) }
    if reading.usedPercent >= 80 { return Color(red: 1.0, green: 0.72, blue: 0.30) }
    return .white
}

func islandGaugeColor(_ reading: IslandReading, _ style: IslandStyle) -> Color {
    reading.usedPercent >= 80 || reading.isStale ? islandValueColor(reading) : style.tint
}

/// Claude: rays from a centre.
struct BurstMark: Shape {
    func path(in rect: CGRect) -> Path {
        let radius = min(rect.width, rect.height) / 2
        let center = CGPoint(x: rect.midX, y: rect.midY)
        var path = Path()
        for index in 0..<10 {
            let angle = Double(index) / 10 * 2 * .pi - .pi / 2
            let reach = radius * (index.isMultiple(of: 2) ? 1 : 0.82)
            path.move(to: center)
            path.addLine(to: CGPoint(x: center.x + cos(angle) * reach, y: center.y + sin(angle) * reach))
        }
        return path.strokedPath(StrokeStyle(lineWidth: radius * 0.24, lineCap: .round))
    }
}

/// Codex: a terminal prompt.
struct PromptMark: Shape {
    func path(in rect: CGRect) -> Path {
        let side = min(rect.width, rect.height)
        let origin = CGPoint(x: rect.midX - side / 2, y: rect.midY - side / 2)
        func point(_ x: CGFloat, _ y: CGFloat) -> CGPoint { CGPoint(x: origin.x + x * side, y: origin.y + y * side) }
        var path = Path()
        path.move(to: point(0.10, 0.20))
        path.addLine(to: point(0.44, 0.50))
        path.addLine(to: point(0.10, 0.80))
        path.move(to: point(0.54, 0.82))
        path.addLine(to: point(0.92, 0.82))
        return path.strokedPath(StrokeStyle(lineWidth: side * 0.15, lineCap: .round, lineJoin: .round))
    }
}

/// Antigravity: an arch, also used as a gauge that fills from the left foot.
struct ArchMark: Shape {
    func path(in rect: CGRect) -> Path {
        var path = Path()
        path.move(to: CGPoint(x: rect.minX, y: rect.maxY))
        path.addCurve(
            to: CGPoint(x: rect.maxX, y: rect.maxY),
            control1: CGPoint(x: rect.minX + rect.width * 0.30, y: rect.minY - rect.height / 3),
            control2: CGPoint(x: rect.maxX - rect.width * 0.30, y: rect.minY - rect.height / 3)
        )
        return path
    }
}

/// Kimi, by Moonshot: a moon that wanes with the quota.
struct MoonPhase: Shape {
    var fraction: Double

    func path(in rect: CGRect) -> Path {
        let lit = min(1, max(0, fraction))
        guard lit > 0 else { return Path() }
        let radius = min(rect.width, rect.height) / 2
        let center = CGPoint(x: rect.midX, y: rect.midY)
        var path = Path()
        let steps = 40
        for step in 0...steps {
            let angle = -Double.pi / 2 + Double(step) / Double(steps) * .pi
            let point = CGPoint(x: center.x + cos(angle) * radius, y: center.y + sin(angle) * radius)
            if step == 0 { path.move(to: point) } else { path.addLine(to: point) }
        }
        for step in 0...steps {
            let angle = Double.pi / 2 - Double(step) / Double(steps) * .pi
            path.addLine(to: CGPoint(
                x: center.x + cos(angle) * radius * (1 - 2 * lit),
                y: center.y + sin(angle) * radius
            ))
        }
        path.closeSubpath()
        return path
    }
}

struct MoonGauge: View {
    let reading: IslandReading
    let size: CGFloat

    var body: some View {
        ZStack {
            Circle().fill(.white.opacity(0.16))
            MoonPhase(fraction: reading.fraction).fill(islandGaugeColor(reading, .kimi))
        }
        .frame(width: size, height: size)
    }
}

/// MiniMax: a sound wave whose bars light up to the level that is left.
struct WaveGauge: View {
    let reading: IslandReading
    let bars: Int
    var barWidth: CGFloat = 2
    var spacing: CGFloat = 1.5

    var body: some View {
        let lit = reading.fraction == 0 ? 0 : max(1, Int((reading.fraction * Double(bars)).rounded()))
        HStack(spacing: spacing) {
            ForEach(0..<bars, id: \.self) { index in
                GeometryReader { proxy in
                    Capsule()
                        .fill(index < lit ? islandGaugeColor(reading, .minimax) : .white.opacity(0.2))
                        .frame(height: proxy.size.height * Self.height(index))
                        .frame(maxHeight: .infinity)
                }
                .frame(width: barWidth)
            }
        }
    }

    private static func height(_ index: Int) -> CGFloat {
        [0.42, 0.74, 1.0, 0.60, 0.86, 0.50][index % 6]
    }
}

struct ArchGauge: View {
    let reading: IslandReading
    var lineWidth: CGFloat = 2.5

    var body: some View {
        ZStack {
            ArchMark().stroke(.white.opacity(0.2), style: StrokeStyle(lineWidth: lineWidth, lineCap: .round))
            if reading.fraction > 0 {
                ArchMark().trim(from: 0, to: reading.fraction)
                    .stroke(islandGaugeColor(reading, .antigravity), style: StrokeStyle(lineWidth: lineWidth, lineCap: .round))
            }
        }
        .padding(.horizontal, lineWidth / 2)
        .padding(.top, lineWidth / 2)
    }
}

struct BarGauge: View {
    let reading: IslandReading
    let style: IslandStyle
    var height: CGFloat = 6

    var body: some View {
        GeometryReader { proxy in
            ZStack(alignment: .leading) {
                Capsule().fill(.white.opacity(0.18))
                Capsule()
                    .fill(islandGaugeColor(reading, style))
                    .frame(width: reading.fraction == 0 ? 0 : max(height, proxy.size.width * reading.fraction))
            }
        }
        .frame(height: height)
    }
}

/// Codex: character cells of a terminal.
struct CellGauge: View {
    let reading: IslandReading
    var cells = 16

    var body: some View {
        let lit = reading.fraction == 0 ? 0 : max(1, Int((reading.fraction * Double(cells)).rounded()))
        HStack(spacing: 1.5) {
            ForEach(0..<cells, id: \.self) { index in
                RoundedRectangle(cornerRadius: 1)
                    .fill(index < lit ? islandGaugeColor(reading, .codex) : .white.opacity(0.18))
            }
        }
        .frame(height: 9)
    }
}

struct BrandMark: View {
    let style: IslandStyle
    let size: CGFloat

    var body: some View {
        Group {
            switch style {
            case .claude: BurstMark().fill(style.tint)
            case .codex: PromptMark().fill(style.tint)
            case .antigravity:
                ArchMark()
                    .stroke(style.tint, style: StrokeStyle(lineWidth: size * 0.17, lineCap: .round))
                    .padding(size * 0.12)
            case .kimi: MoonPhase(fraction: 0.36).fill(style.tint).rotationEffect(.degrees(-28))
            case .minimax:
                WaveGauge(reading: .init(windowId: "", usedPercent: 0, resetsAt: nil, isStale: false),
                          bars: 5, barWidth: size * 0.12, spacing: size * 0.09)
            case .generic: Circle().fill(style.tint).padding(size * 0.2)
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}
