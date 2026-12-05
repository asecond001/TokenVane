import SwiftUI

public enum VaneTypography {
    public enum Tracking {
        public static let body: CGFloat = 0.6
        public static let title: CGFloat = 1.0
        public static let label: CGFloat = 0.75
        public static let kpi: CGFloat = 0.45
        public static let compact: CGFloat = 0.3
    }
}

public enum SemanticColors {
    public static let surfaceCanvas = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.043, green: 0.047, blue: 0.055, alpha: 1.0) // #0B0C0E
            : UIColor(red: 0.957, green: 0.961, blue: 0.969, alpha: 1.0) // #F4F5F7
    })

    public static let surfaceCard = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.082, green: 0.094, blue: 0.118, alpha: 1.0) // #15181E
            : UIColor(red: 1.000, green: 1.000, blue: 1.000, alpha: 1.0) // #FFFFFF
    })

    public static let surfacePrimary = surfaceCanvas

    public static let surfaceSubtle = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.118, green: 0.133, blue: 0.169, alpha: 1.0) // #1E222B
            : UIColor(red: 0.925, green: 0.937, blue: 0.953, alpha: 1.0) // #ECEFF3
    })

    public static let hairline = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.08)
            : UIColor.black.withAlphaComponent(0.06)
    })

    public static let cardShadow = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor.black.withAlphaComponent(0.28)
            : UIColor.black.withAlphaComponent(0.045)
    })

    public static let accentPrimary = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.894, green: 0.902, blue: 0.925, alpha: 1.0) // #E4E6EC
            : UIColor(red: 0.094, green: 0.094, blue: 0.106, alpha: 1.0) // #18181B
    })

    public static let accentButtonForeground = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.067, green: 0.075, blue: 0.094, alpha: 1.0) // #111318
            : UIColor.white
    })

    public static let accentSlate = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.580, green: 0.639, blue: 0.722, alpha: 1.0) // #94A3B8
            : UIColor(red: 0.278, green: 0.333, blue: 0.412, alpha: 1.0) // #475569
    })

    public static let accentIndigo = accentSlate

    public static let statusLive = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.447, green: 0.659, blue: 0.533, alpha: 1.0) // #72A888
            : UIColor(red: 0.302, green: 0.486, blue: 0.373, alpha: 1.0) // #4D7C5F
    })

    public static let statusLiveSoft = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.447, green: 0.659, blue: 0.533, alpha: 0.18)
            : UIColor(red: 0.937, green: 0.965, blue: 0.945, alpha: 1.0) // #EFF6F1
    })

    public static let statusWarning = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.800, green: 0.627, blue: 0.522, alpha: 1.0) // #CCA085
            : UIColor(red: 0.690, green: 0.490, blue: 0.384, alpha: 1.0) // #B07D62
    })

    public static let statusWarningSoft = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.800, green: 0.627, blue: 0.522, alpha: 0.18)
            : UIColor(red: 0.976, green: 0.949, blue: 0.933, alpha: 1.0) // #F9F2EE
    })

    public static let statusDanger = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.839, green: 0.502, blue: 0.502, alpha: 1.0) // #D68080
            : UIColor(red: 0.725, green: 0.361, blue: 0.361, alpha: 1.0) // #B95C5C
    })

    public static let statusDangerSoft = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.839, green: 0.502, blue: 0.502, alpha: 0.20)
            : UIColor(red: 0.992, green: 0.949, blue: 0.949, alpha: 1.0) // #FDF2F2
    })
}

public struct SurfaceCardModifier: ViewModifier {
    public let padding: CGFloat
    public let cornerRadius: CGFloat

    public init(padding: CGFloat = 16, cornerRadius: CGFloat = 16) {
        self.padding = padding
        self.cornerRadius = cornerRadius
    }

    public func body(content: Content) -> some View {
        content
            .padding(padding)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                SemanticColors.surfaceCard,
                in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
            )
            .shadow(color: SemanticColors.cardShadow, radius: 10, x: 0, y: 2)
    }
}

public extension View {
    func surfaceCard(padding: CGFloat = 16, cornerRadius: CGFloat = 16) -> some View {
        modifier(SurfaceCardModifier(padding: padding, cornerRadius: cornerRadius))
    }
}

public enum CapsuleSegmentedStyle {
    case contained
    case floating
}

public struct CapsuleSegmentedControl<Option: Hashable & Identifiable>: View {
    public let options: [Option]
    @Binding public var selection: Option
    public let style: CapsuleSegmentedStyle
    public let title: (Option) -> String

    public init(
        options: [Option],
        selection: Binding<Option>,
        style: CapsuleSegmentedStyle = .contained,
        title: @escaping (Option) -> String
    ) {
        self.options = options
        self._selection = selection
        self.style = style
        self.title = title
    }

    public var body: some View {
        HStack(spacing: style == .floating ? 6 : 2) {
            ForEach(options) { option in
                let active = selection == option
                Button {
                    withAnimation(.easeInOut(duration: 0.16)) {
                        selection = option
                    }
                } label: {
                    Text(title(option))
                        .font(.caption.weight(active ? .semibold : .medium))
                        .tracking(VaneTypography.Tracking.label)
                        .lineLimit(1)
                        .minimumScaleFactor(0.85)
                        .foregroundStyle(active ? Color.primary : Color.secondary)
                        .padding(.horizontal, style == .floating ? 13 : 11)
                        .padding(.vertical, style == .floating ? 7 : 5)
                        .frame(maxWidth: style == .floating ? .infinity : nil)
                        .background(
                            Group {
                                if active {
                                    Capsule(style: .continuous)
                                        .fill(SemanticColors.surfaceCard)
                                        .shadow(color: SemanticColors.cardShadow, radius: 5, x: 0, y: 1)
                                } else {
                                    Color.clear
                                }
                            }
                        )
                }
                .buttonStyle(.plain)
            }
        }
        .padding(style == .contained ? 3 : 0)
        .background(
            Group {
                if style == .contained {
                    Capsule(style: .continuous)
                        .fill(SemanticColors.surfaceSubtle)
                } else {
                    Color.clear
                }
            }
        )
    }
}

public struct UnderlineTabBar<Option: Hashable & Identifiable>: View {
    public let options: [Option]
    @Binding public var selection: Option
    public let title: (Option) -> String

    public init(
        options: [Option],
        selection: Binding<Option>,
        title: @escaping (Option) -> String
    ) {
        self.options = options
        self._selection = selection
        self.title = title
    }

    public var body: some View {
        HStack(spacing: 18) {
            ForEach(options) { option in
                let active = selection == option
                Button {
                    withAnimation(.easeInOut(duration: 0.16)) {
                        selection = option
                    }
                } label: {
                    VStack(spacing: 6) {
                        Text(title(option))
                            .font(.caption.weight(active ? .semibold : .medium))
                            .tracking(VaneTypography.Tracking.label)
                            .foregroundStyle(active ? Color.primary : Color.secondary)
                            .lineLimit(1)
                        Rectangle()
                            .fill(active ? SemanticColors.accentPrimary : Color.clear)
                            .frame(height: 2)
                            .clipShape(Capsule())
                    }
                }
                .buttonStyle(.plain)
            }
            Spacer(minLength: 0)
        }
    }
}

public struct HairlineDivider: View {
    @Environment(\.displayScale) private var displayScale
    private let insetLeading: CGFloat

    public init(insetLeading: CGFloat = 0) {
        self.insetLeading = insetLeading
    }

    public var body: some View {
        Rectangle()
            .fill(SemanticColors.hairline)
            .frame(height: 1.0 / max(1.0, displayScale))
            .padding(.leading, insetLeading)
    }
}

public struct TabularMetricsModifier: ViewModifier {
    public func body(content: Content) -> some View {
        content.monospacedDigit()
    }
}

public extension View {
    func tabularMetrics() -> some View {
        modifier(TabularMetricsModifier())
    }
}

public struct ShareBarSegment: Identifiable, Equatable, Sendable {
    public let id: String
    public let label: String
    public let sharePercent: Double
    public let color: Color

    public init(id: String, label: String, sharePercent: Double, color: Color) {
        self.id = id
        self.label = label
        self.sharePercent = max(0, sharePercent)
        self.color = color
    }
}

public struct InlineShareBar: View {
    public let segments: [ShareBarSegment]
    public let height: CGFloat

    public init(segments: [ShareBarSegment], height: CGFloat = 7) {
        self.segments = segments
        self.height = height
    }

    private var totalWeight: Double {
        let sum = segments.reduce(0.0) { $0 + $1.sharePercent }
        return sum > 0 ? sum : 1.0
    }

    public var body: some View {
        GeometryReader { proxy in
            if segments.isEmpty {
                Capsule()
                    .fill(SemanticColors.surfaceSubtle)
                    .frame(width: proxy.size.width, height: height)
            } else {
                HStack(spacing: 2) {
                    ForEach(segments) { segment in
                        let ratio = segment.sharePercent / totalWeight
                        Rectangle()
                            .fill(segment.color)
                            .frame(width: max(4, (proxy.size.width - CGFloat(max(0, segments.count - 1)) * 2) * ratio))
                    }
                }
                .clipShape(Capsule(style: .continuous))
            }
        }
        .frame(height: height)
    }
}

public struct LinearProgressStrip: View {
    public let progressPercent: Double
    public let tint: Color

    public init(progressPercent: Double, tint: Color) {
        self.progressPercent = progressPercent
        self.tint = tint
    }

    public var body: some View {
        GeometryReader { proxy in
            let fraction = min(1.0, max(0.0, progressPercent / 100.0))
            ZStack(alignment: .leading) {
                Capsule(style: .continuous)
                    .fill(SemanticColors.surfaceSubtle)
                    .frame(height: 6)
                Capsule(style: .continuous)
                    .fill(tint)
                    .frame(width: max(fraction > 0 ? 6 : 0, proxy.size.width * fraction), height: 6)
            }
        }
        .frame(height: 6)
    }
}

public enum DeltaBadgeStyle {
    case inline
    case pill
}

public struct DeltaBadge: View {
    public let percent: Double?
    public let prefix: String
    public let style: DeltaBadgeStyle

    public init(
        percent: Double?,
        prefix: String = L10n.tr("delta.vs_yesterday", default: "较昨日"),
        style: DeltaBadgeStyle = .inline
    ) {
        self.percent = percent
        self.prefix = prefix
        self.style = style
    }

    public var body: some View {
        if let percent, percent.isFinite {
            let positive = percent >= 0
            let sign = positive ? "+" : ""
            let formatted = String(format: "%@%.1f%%", locale: Locale(identifier: "en_US_POSIX"), sign, percent)
            let label = prefix.isEmpty ? formatted : "\(prefix) \(formatted)"
            let fg = positive ? SemanticColors.statusLive : SemanticColors.statusDanger
            let bg = positive ? SemanticColors.statusLiveSoft : SemanticColors.statusDangerSoft

            switch style {
            case .inline:
                Text(label)
                    .font(.caption2.weight(.medium))
                    .tracking(VaneTypography.Tracking.compact)
                    .tabularMetrics()
                    .foregroundStyle(fg)
                    .lineLimit(1)
            case .pill:
                Text(label)
                    .font(.caption2.weight(.semibold))
                    .tracking(VaneTypography.Tracking.compact)
                    .tabularMetrics()
                    .foregroundStyle(fg)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(bg, in: Capsule(style: .continuous))
                    .lineLimit(1)
            }
        } else {
            let emptyLabel = prefix.isEmpty ? "—" : "\(prefix) —"
            Text(emptyLabel)
                .font(.caption2)
                .tracking(VaneTypography.Tracking.compact)
                .tabularMetrics()
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
    }
}

public struct BackdropPresetOption: Equatable, Identifiable, Sendable {
    public let id: String
    public let title: String
    public let subtitle: String
    public let darkStops: [Color]
    public let lightStops: [Color]

    public static let allPresets: [BackdropPresetOption] = [
        BackdropPresetOption(
            id: "aurora_slate",
            title: L10n.tr("backdrop.aurora_slate.title", default: "极光石板"),
            subtitle: L10n.tr("backdrop.aurora_slate.subtitle", default: "石板蓝 / 鼠尾草柔和微光"),
            darkStops: [
                Color(red: 0.392, green: 0.455, blue: 0.545, opacity: 0.72),
                Color(red: 0.420, green: 0.557, blue: 0.471, opacity: 0.54),
                Color(red: 0.369, green: 0.541, blue: 0.604, opacity: 0.40)
            ],
            lightStops: [
                Color(red: 0.392, green: 0.455, blue: 0.545, opacity: 0.24),
                Color(red: 0.420, green: 0.557, blue: 0.471, opacity: 0.20),
                Color(red: 0.549, green: 0.616, blue: 0.710, opacity: 0.18)
            ]
        ),
        BackdropPresetOption(
            id: "obsidian_mist",
            title: L10n.tr("backdrop.obsidian_mist.title", default: "黑曜薄雾"),
            subtitle: L10n.tr("backdrop.obsidian_mist.subtitle", default: "灰紫 / 岩灰低饱和雾光"),
            darkStops: [
                Color(red: 0.494, green: 0.467, blue: 0.604, opacity: 0.62),
                Color(red: 0.392, green: 0.455, blue: 0.545, opacity: 0.72),
                Color(red: 0.278, green: 0.333, blue: 0.412, opacity: 0.56)
            ],
            lightStops: [
                Color(red: 0.494, green: 0.467, blue: 0.604, opacity: 0.22),
                Color(red: 0.392, green: 0.455, blue: 0.545, opacity: 0.26),
                Color(red: 0.580, green: 0.639, blue: 0.722, opacity: 0.28)
            ]
        ),
        BackdropPresetOption(
            id: "nordic_frost",
            title: L10n.tr("backdrop.nordic_frost.title", default: "北欧霜蓝"),
            subtitle: L10n.tr("backdrop.nordic_frost.subtitle", default: "雾青 / 石板浅冽视域"),
            darkStops: [
                Color(red: 0.369, green: 0.541, blue: 0.604, opacity: 0.68),
                Color(red: 0.420, green: 0.482, blue: 0.639, opacity: 0.58),
                Color(red: 0.580, green: 0.639, blue: 0.722, opacity: 0.36)
            ],
            lightStops: [
                Color(red: 0.369, green: 0.541, blue: 0.604, opacity: 0.22),
                Color(red: 0.420, green: 0.482, blue: 0.639, opacity: 0.20),
                Color(red: 0.549, green: 0.616, blue: 0.710, opacity: 0.16)
            ]
        ),
        BackdropPresetOption(
            id: "amber_dusk",
            title: L10n.tr("backdrop.amber_dusk.title", default: "琥珀暮光"),
            subtitle: L10n.tr("backdrop.amber_dusk.subtitle", default: "陶土 / 暖沙低饱和氛围"),
            darkStops: [
                Color(red: 0.690, green: 0.490, blue: 0.384, opacity: 0.64),
                Color(red: 0.631, green: 0.455, blue: 0.525, opacity: 0.46),
                Color(red: 0.392, green: 0.455, blue: 0.545, opacity: 0.38)
            ],
            lightStops: [
                Color(red: 0.690, green: 0.490, blue: 0.384, opacity: 0.22),
                Color(red: 0.631, green: 0.455, blue: 0.525, opacity: 0.18),
                Color(red: 0.549, green: 0.616, blue: 0.710, opacity: 0.16)
            ]
        )
    ]

    public static func resolve(_ id: String?) -> BackdropPresetOption {
        allPresets.first(where: { $0.id == id }) ?? allPresets[0]
    }
}

public struct WorkspaceBackdropView: View {
    @Environment(\.colorScheme) private var colorScheme
    public let mode: String
    public let presetId: String
    public let opacity: Double

    public init(mode: String, presetId: String, opacity: Double) {
        self.mode = mode
        self.presetId = presetId
        self.opacity = opacity
    }

    public var body: some View {
        let clampedOpacity = min(0.55, max(0.0, opacity.isFinite ? opacity : 0.14))
        let preset = BackdropPresetOption.resolve(presetId)
        let stops = colorScheme == .dark ? preset.darkStops : preset.lightStops

        ZStack {
            SemanticColors.surfaceCanvas
            if mode == "gradient" && clampedOpacity > 0.005 {
                GeometryReader { geo in
                    ZStack {
                        RadialGradient(
                            colors: [stops[0], stops[0].opacity(0)],
                            center: UnitPoint(x: 0.14, y: 0.08),
                            startRadius: 0,
                            endRadius: max(geo.size.width, geo.size.height) * 0.65
                        )
                        RadialGradient(
                            colors: [stops[1], stops[1].opacity(0)],
                            center: UnitPoint(x: 0.86, y: 0.14),
                            startRadius: 0,
                            endRadius: max(geo.size.width, geo.size.height) * 0.58
                        )
                        RadialGradient(
                            colors: [stops[2], stops[2].opacity(0)],
                            center: UnitPoint(x: 0.52, y: 0.94),
                            startRadius: 0,
                            endRadius: max(geo.size.width, geo.size.height) * 0.68
                        )
                    }
                    .opacity(clampedOpacity)
                }
            }
        }
        .ignoresSafeArea()
        .allowsHitTesting(false)
    }
}
