import SwiftUI
import UIKit

public struct ThemeAccentPreset: Equatable, Identifiable, Sendable {
    public let id: String
    public let hex: String
    public let titleKey: String
    public let defaultTitle: String

    public init(id: String, hex: String, titleKey: String, defaultTitle: String) {
        self.id = id
        self.hex = hex
        self.titleKey = titleKey
        self.defaultTitle = defaultTitle
    }
}

public enum ThemeColorCodec {
    public static let defaultHex = "#2B7BF4"

    public static let presets: [ThemeAccentPreset] = [
        ThemeAccentPreset(id: "blue", hex: "#2B7BF4", titleKey: "theme.color.blue", defaultTitle: "经典蓝"),
        ThemeAccentPreset(id: "green", hex: "#1DA678", titleKey: "theme.color.green", defaultTitle: "翡翠绿"),
        ThemeAccentPreset(id: "orange", hex: "#E8683C", titleKey: "theme.color.orange", defaultTitle: "珊瑚橙"),
        ThemeAccentPreset(id: "purple", hex: "#7C5CFA", titleKey: "theme.color.purple", defaultTitle: "靛紫"),
        ThemeAccentPreset(id: "pink", hex: "#E0487A", titleKey: "theme.color.pink", defaultTitle: "玫红"),
        ThemeAccentPreset(id: "teal", hex: "#169CB8", titleKey: "theme.color.teal", defaultTitle: "湖青"),
        ThemeAccentPreset(id: "amber", hex: "#D98C1F", titleKey: "theme.color.amber", defaultTitle: "琥珀金"),
        ThemeAccentPreset(id: "slate", hex: "#526075", titleKey: "theme.color.slate", defaultTitle: "石墨灰")
    ]

    public static func normalizeHex(_ raw: String?) -> String {
        guard let raw else { return defaultHex }
        let cleaned = raw
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "#"))
            .uppercased()
        guard cleaned.count == 6,
              cleaned.unicodeScalars.allSatisfy({
                  ("0"..."9").contains($0) || ("A"..."F").contains($0)
              }) else {
            return defaultHex
        }
        return "#\(cleaned)"
    }

    public static func parseRGB(hex: String) -> (r: Double, g: Double, b: Double) {
        let normalized = normalizeHex(hex)
        let body = String(normalized.dropFirst())
        guard let value = UInt32(body, radix: 16) else {
            return (0.169, 0.482, 0.957)
        }
        let r = Double((value >> 16) & 0xFF) / 255.0
        let g = Double((value >> 8) & 0xFF) / 255.0
        let b = Double(value & 0xFF) / 255.0
        return (r, g, b)
    }

    public static func color(fromHex hex: String) -> Color {
        let rgb = parseRGB(hex: hex)
        return Color(red: rgb.r, green: rgb.g, blue: rgb.b)
    }

    public static func hex(from color: Color) -> String {
        let resolved = UIColor(color).resolvedColor(with: UITraitCollection(userInterfaceStyle: .light))
        var r: CGFloat = 0
        var g: CGFloat = 0
        var b: CGFloat = 0
        var a: CGFloat = 0
        if resolved.getRed(&r, green: &g, blue: &b, alpha: &a) {
            let ri = Int((min(1.0, max(0.0, r)) * 255.0).rounded())
            let gi = Int((min(1.0, max(0.0, g)) * 255.0).rounded())
            let bi = Int((min(1.0, max(0.0, b)) * 255.0).rounded())
            return String(format: "#%02X%02X%02X", ri, gi, bi)
        }
        if let components = resolved.cgColor.components {
            if components.count >= 3 {
                let ri = Int((min(1.0, max(0.0, components[0])) * 255.0).rounded())
                let gi = Int((min(1.0, max(0.0, components[1])) * 255.0).rounded())
                let bi = Int((min(1.0, max(0.0, components[2])) * 255.0).rounded())
                return String(format: "#%02X%02X%02X", ri, gi, bi)
            } else if components.count >= 1 {
                let gray = Int((min(1.0, max(0.0, components[0])) * 255.0).rounded())
                return String(format: "#%02X%02X%02X", gray, gray, gray)
            }
        }
        return defaultHex
    }

    public static func contrastingForeground(forHex hex: String) -> Color {
        let rgb = parseRGB(hex: hex)
        let luminance = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b
        return luminance > 0.68
            ? Color(red: 0.067, green: 0.075, blue: 0.094)
            : .white
    }
}

private struct VaneAccentColorKey: EnvironmentKey {
    static let defaultValue: Color = ThemeColorCodec.color(fromHex: ThemeColorCodec.defaultHex)
}

private struct VaneAccentForegroundKey: EnvironmentKey {
    static let defaultValue: Color = .white
}

public extension EnvironmentValues {
    var vaneAccentColor: Color {
        get { self[VaneAccentColorKey.self] }
        set { self[VaneAccentColorKey.self] = newValue }
    }

    var vaneAccentForeground: Color {
        get { self[VaneAccentForegroundKey.self] }
        set { self[VaneAccentForegroundKey.self] = newValue }
    }
}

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
            ? UIColor(red: 0.298, green: 0.761, blue: 0.573, alpha: 1.0) // #4CC292
            : UIColor(red: 0.141, green: 0.541, blue: 0.384, alpha: 1.0) // #248A62
    })

    public static let statusLiveSoft = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.298, green: 0.761, blue: 0.573, alpha: 0.18)
            : UIColor(red: 0.918, green: 0.969, blue: 0.945, alpha: 1.0) // #EAF7F1
    })

    public static let statusWarning = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.886, green: 0.620, blue: 0.337, alpha: 1.0) // #E29E56
            : UIColor(red: 0.788, green: 0.478, blue: 0.169, alpha: 1.0) // #C97A2B
    })

    public static let statusWarningSoft = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.886, green: 0.620, blue: 0.337, alpha: 0.18)
            : UIColor(red: 0.988, green: 0.953, blue: 0.910, alpha: 1.0) // #FCF3E8
    })

    public static let statusDanger = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.898, green: 0.451, blue: 0.451, alpha: 1.0) // #E57373
            : UIColor(red: 0.788, green: 0.275, blue: 0.275, alpha: 1.0) // #C94646
    })

    public static let statusDangerSoft = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor(red: 0.898, green: 0.451, blue: 0.451, alpha: 0.20)
            : UIColor(red: 0.992, green: 0.933, blue: 0.933, alpha: 1.0) // #FDEEEE
    })

    public static let glassStroke = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.16)
            : UIColor.white.withAlphaComponent(0.65)
    })
}

public struct LiquidGlassContainer<Content: View>: View {
    private let spacing: CGFloat?
    private let content: Content

    public init(spacing: CGFloat? = nil, @ViewBuilder content: () -> Content) {
        self.spacing = spacing
        self.content = content()
    }

    public var body: some View {
        if #available(iOS 26.0, *) {
            GlassEffectContainer(spacing: spacing) {
                content
            }
        } else {
            content
        }
    }
}

public struct LiquidGlassControlModifier<S: InsettableShape>: ViewModifier {
    private let shape: S
    private let isInteractive: Bool
    private let tintColor: Color?
    private let isEnabled: Bool

    public init(shape: S, isInteractive: Bool = true, tintColor: Color? = nil, isEnabled: Bool = true) {
        self.shape = shape
        self.isInteractive = isInteractive
        self.tintColor = tintColor
        self.isEnabled = isEnabled
    }

    @ViewBuilder
    public func body(content: Content) -> some View {
        if #available(iOS 26.0, *) {
            if isEnabled {
                let base = tintColor.map { Glass.regular.tint($0) } ?? Glass.regular
                let configured = isInteractive ? base.interactive() : base
                content.glassEffect(configured, in: shape)
            } else {
                content
            }
        } else if isEnabled {
            content
                .background(.ultraThinMaterial, in: shape)
                .overlay(
                    shape.strokeBorder(SemanticColors.glassStroke, lineWidth: 0.75)
                )
                .shadow(color: SemanticColors.cardShadow, radius: 6, x: 0, y: 2)
        } else {
            content
        }
    }
}

public extension View {
    func liquidGlassControl<S: InsettableShape>(
        in shape: S,
        interactive: Bool = true,
        tint: Color? = nil,
        isEnabled: Bool = true
    ) -> some View {
        modifier(
            LiquidGlassControlModifier(
                shape: shape,
                isInteractive: interactive,
                tintColor: tint,
                isEnabled: isEnabled
            )
        )
    }

    func liquidGlassControl(
        interactive: Bool = true,
        tint: Color? = nil,
        isEnabled: Bool = true
    ) -> some View {
        modifier(
            LiquidGlassControlModifier(
                shape: Capsule(style: .continuous),
                isInteractive: interactive,
                tintColor: tint,
                isEnabled: isEnabled
            )
        )
    }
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

public struct LiquidPressButtonStyle: ButtonStyle {
    public let pressedScale: CGFloat

    public init(pressedScale: CGFloat = 0.96) {
        self.pressedScale = pressedScale
    }

    public func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? pressedScale : 1.0)
            .opacity(configuration.isPressed ? 0.84 : 1.0)
            .animation(.spring(response: 0.22, dampingFraction: 0.72), value: configuration.isPressed)
    }
}

public enum CapsuleSegmentedStyle {
    case contained
    case floating
}

public struct CapsuleSegmentedControl<Option: Hashable & Identifiable>: View {
    @Environment(\.colorScheme) private var colorScheme
    @Namespace private var indicatorNamespace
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
        let isFloating = (style == .floating)
        let trackPadding: CGFloat = isFloating ? 4 : 3
        let itemMinHeight: CGFloat = isFloating ? 36 : 26
        let activeFill = colorScheme == .dark
            ? Color.white.opacity(0.18)
            : Color.primary.opacity(0.085)

        LiquidGlassContainer(spacing: 0) {
            HStack(spacing: isFloating ? 2 : 1) {
                ForEach(options) { option in
                    let active = selection == option
                    Button {
                        guard selection != option else { return }
                        withAnimation(.spring(response: 0.34, dampingFraction: 0.78)) {
                            selection = option
                        }
                    } label: {
                        Text(title(option))
                            .font(isFloating ? .subheadline.weight(active ? .semibold : .medium) : .caption.weight(active ? .semibold : .medium))
                            .tracking(VaneTypography.Tracking.label)
                            .lineLimit(1)
                            .minimumScaleFactor(0.85)
                            .foregroundStyle(active ? Color.primary : Color.secondary)
                            .padding(.horizontal, isFloating ? 12 : 10)
                            .frame(minHeight: itemMinHeight)
                            .frame(maxWidth: isFloating ? .infinity : nil)
                            .background {
                                if active {
                                    Capsule(style: .continuous)
                                        .fill(activeFill)
                                        .matchedGeometryEffect(id: "activeSegment", in: indicatorNamespace)
                                }
                            }
                            .contentShape(Capsule(style: .continuous))
                    }
                    .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                }
            }
            .padding(trackPadding)
            .liquidGlassControl(in: Capsule(style: .continuous), interactive: true, isEnabled: true)
        }
        .sensoryFeedback(.selection, trigger: selection)
    }
}

public struct UnderlineTabBar<Option: Hashable & Identifiable>: View {
    @Environment(\.vaneAccentColor) private var accentColor
    @Namespace private var underlineNamespace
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
                    guard selection != option else { return }
                    withAnimation(.spring(response: 0.32, dampingFraction: 0.80)) {
                        selection = option
                    }
                } label: {
                    VStack(spacing: 6) {
                        Text(title(option))
                            .font(.caption.weight(active ? .semibold : .medium))
                            .tracking(VaneTypography.Tracking.label)
                            .foregroundStyle(active ? Color.primary : Color.secondary)
                            .lineLimit(1)
                        ZStack {
                            Capsule(style: .continuous)
                                .fill(Color.clear)
                                .frame(height: 2)
                            if active {
                                Capsule(style: .continuous)
                                    .fill(accentColor)
                                    .frame(height: 2)
                                    .matchedGeometryEffect(id: "activeUnderline", in: underlineNamespace)
                            }
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
            }
            Spacer(minLength: 0)
        }
        .sensoryFeedback(.selection, trigger: selection)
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

/// Digits that roll to their new value when `value` changes.
public struct RollingMetricsModifier<Value: Equatable>: ViewModifier {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let value: Value

    public func body(content: Content) -> some View {
        content
            .monospacedDigit()
            .contentTransition(reduceMotion ? .identity : .numericText())
            .animation(reduceMotion ? nil : .snappy(duration: 0.45), value: value)
    }
}

public extension View {
    func tabularMetrics() -> some View {
        modifier(TabularMetricsModifier())
    }

    func rollingMetrics<Value: Equatable>(_ value: Value) -> some View {
        modifier(RollingMetricsModifier(value: value))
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
