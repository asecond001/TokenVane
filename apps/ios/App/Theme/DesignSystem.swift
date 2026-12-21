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

    /// Preserve the chosen color on the canvas and filled buttons. Keep small controls visible
    /// when the user picks a color close to the current background.
    public static func controlTint(forHex hex: String) -> Color {
        let rgb = parseRGB(hex: hex)
        let luma = 0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b
        return Color(uiColor: UIColor { traits in
            let dark = traits.userInterfaceStyle == .dark
            let factor = dark ? max(0, (0.46 - luma) / max(0.001, 1 - luma))
                              : max(0, (luma - 0.5) / max(0.001, luma))
            let base = dark ? factor : 0
            return UIColor(red: base + rgb.r * (1 - factor), green: base + rgb.g * (1 - factor),
                           blue: base + rgb.b * (1 - factor), alpha: 1)
        })
    }

    /// White wherever it is legible once the fill is adjusted by `fill`; dark text on pale accents.
    public static func contrastingForeground(forHex hex: String) -> Color {
        prefersWhiteForeground(parseRGB(hex: hex))
            ? .white
            : Color(red: 0.067, green: 0.075, blue: 0.094)
    }

    /// The accent behind button text, darkened just enough for white text to reach 4.5:1.
    public static func fill(forHex hex: String) -> Color {
        let rgb = parseRGB(hex: hex)
        guard prefersWhiteForeground(rgb) else { return color(fromHex: hex) }
        let result = shifted(rgb, toward: 0, against: 1)
        return Color(red: result.r, green: result.g, blue: result.b)
    }

    /// The accent as text: moved toward black or white until it reaches 4.5:1 on the tinted canvas.
    public static func text(forHex hex: String) -> Color {
        let rgb = parseRGB(hex: hex)
        // Canvas and cards, including the strongest accent glow behind them.
        let onLight = shifted(rgb, toward: 0, against: 0.72)
        let onDark = shifted(rgb, toward: 1, against: 0.035)
        return Color(uiColor: UIColor { traits in
            let c = traits.userInterfaceStyle == .dark ? onDark : onLight
            return UIColor(red: c.r, green: c.g, blue: c.b, alpha: 1)
        })
    }

    static func contrast(_ a: Double, _ b: Double) -> Double {
        (max(a, b) + 0.05) / (min(a, b) + 0.05)
    }

    static func luminance(_ rgb: (r: Double, g: Double, b: Double)) -> Double {
        func linear(_ v: Double) -> Double { v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
        return 0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
    }

    private static func prefersWhiteForeground(_ rgb: (r: Double, g: Double, b: Double)) -> Bool {
        contrast(luminance(rgb), 1) >= 3
    }

    private static func shifted(
        _ rgb: (r: Double, g: Double, b: Double),
        toward end: Double,
        against background: Double
    ) -> (r: Double, g: Double, b: Double) {
        var result = rgb
        for step in 0...50 {
            let t = Double(step) / 50
            result = (rgb.r + (end - rgb.r) * t, rgb.g + (end - rgb.g) * t, rgb.b + (end - rgb.b) * t)
            if contrast(luminance(result), background) >= 4.5 { break }
        }
        return result
    }
}

private struct VaneAccentColorKey: EnvironmentKey {
    static let defaultValue: Color = ThemeColorCodec.color(fromHex: ThemeColorCodec.defaultHex)
}

private struct VaneAccentFillKey: EnvironmentKey {
    static let defaultValue: Color = ThemeColorCodec.fill(forHex: ThemeColorCodec.defaultHex)
}

private struct VaneAccentTextKey: EnvironmentKey {
    static let defaultValue: Color = ThemeColorCodec.text(forHex: ThemeColorCodec.defaultHex)
}

private struct VaneAccentForegroundKey: EnvironmentKey {
    static let defaultValue: Color = .white
}

public extension EnvironmentValues {
    var vaneAccentColor: Color {
        get { self[VaneAccentColorKey.self] }
        set { self[VaneAccentColorKey.self] = newValue }
    }

    /// Background of filled buttons and selected segments.
    var vaneAccentFill: Color {
        get { self[VaneAccentFillKey.self] }
        set { self[VaneAccentFillKey.self] = newValue }
    }

    /// Links and other small accent-colored text.
    var vaneAccentText: Color {
        get { self[VaneAccentTextKey.self] }
        set { self[VaneAccentTextKey.self] = newValue }
    }

    var vaneAccentForeground: Color {
        get { self[VaneAccentForegroundKey.self] }
        set { self[VaneAccentForegroundKey.self] = newValue }
    }
}

public enum VaneTypography {
    public enum Tracking {
        public static let body: CGFloat = 0.15
        public static let title: CGFloat = -0.2
        public static let label: CGFloat = 0.25
        public static let kpi: CGFloat = -0.3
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

    private static func dynamic(light: UInt32, dark: UInt32) -> Color {
        Color(uiColor: UIColor { trait in
            let hex = trait.userInterfaceStyle == .dark ? dark : light
            return UIColor(
                red: CGFloat((hex >> 16) & 0xFF) / 255,
                green: CGFloat((hex >> 8) & 0xFF) / 255,
                blue: CGFloat(hex & 0xFF) / 255,
                alpha: 1
            )
        })
    }

    // Text colors keep at least 4.5:1 on cards and on the tinted canvas, unlike the status fills below.
    public static let textSecondary = dynamic(light: 0x4F5765, dark: 0xA8AFBC)
    public static let textWarning = dynamic(light: 0x874C0B, dark: 0xE9AE6E)
    public static let textDanger = dynamic(light: 0xAB2F2F, dark: 0xEE8C8C)
    public static let textLive = dynamic(light: 0x1A6A49, dark: 0x5CCB9E)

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

    public static let glassStroke = Color(uiColor: UIColor { trait in
        trait.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.16)
            : UIColor.white.withAlphaComponent(0.65)
    })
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

struct WorkspaceRowBackground: View {
    @Environment(\.workspaceOpacity) private var opacity
    var body: some View { SemanticColors.surfaceCard.opacity(opacity) }
}

public struct SurfaceCardModifier: ViewModifier {
    @Environment(\.workspaceOpacity) private var opacity
    @Environment(\.colorSchemeContrast) private var contrast
    public let padding: EdgeInsets

    public init(padding: EdgeInsets) {
        self.padding = padding
    }

    public func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: 24, style: .continuous)
        content
            .padding(padding)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(SemanticColors.surfaceCard.opacity(opacity), in: shape)
            .overlay {
                if contrast == .increased {
                    shape.strokeBorder(SemanticColors.hairline).allowsHitTesting(false)
                }
            }
    }
}

public extension View {
    func surfaceCard(padding: CGFloat = 18) -> some View {
        modifier(SurfaceCardModifier(padding: EdgeInsets(top: padding, leading: padding, bottom: padding, trailing: padding)))
    }
}

public struct LiquidPressButtonStyle: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    public let pressedScale: CGFloat

    public init(pressedScale: CGFloat = 0.96) {
        self.pressedScale = pressedScale
    }

    public func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed && !reduceMotion ? pressedScale : 1.0)
            .opacity(configuration.isPressed ? 0.84 : 1.0)
            .animation(.spring(response: 0.22, dampingFraction: 0.72), value: configuration.isPressed)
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
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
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
                    .frame(height: 8)
                Capsule(style: .continuous)
                    .fill(tint)
                    .frame(width: max(fraction > 0 ? 8 : 0, proxy.size.width * fraction), height: 8)
                    .animation(reduceMotion ? nil : .smooth(duration: 0.36), value: fraction)
            }
        }
        .frame(height: 8)
    }
}
