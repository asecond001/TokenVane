import CoreImage
import CoreImage.CIFilterBuiltins
import ImageIO
import SwiftUI
import UIKit

struct Wallpaper: Identifiable, Sendable {
    let id = UUID()
    let image: UIImage
    let brightness: Double

    init(data: Data) throws {
        // Decode only the first frame, applying EXIF orientation before the user crops.
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 3072,
            kCGImageSourceShouldCacheImmediately: true
        ]
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let pixels = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
        else { throw CocoaError(.fileReadCorruptFile) }
        image = UIImage(cgImage: pixels)
        var gray: UInt8 = 0
        withUnsafeMutableBytes(of: &gray) { buffer in
            let context = CGContext(data: buffer.baseAddress, width: 1, height: 1, bitsPerComponent: 8,
                                    bytesPerRow: 1, space: CGColorSpaceCreateDeviceGray(), bitmapInfo: 0)
            context?.interpolationQuality = .high
            context?.draw(pixels, in: CGRect(x: 0, y: 0, width: 1, height: 1))
        }
        brightness = Double(gray) / 255
    }
}

/// Curated Telegram-inspired adaptive mesh wallpapers.
enum WallpaperPreset: String, CaseIterable, Identifiable, Sendable {
    case aurora
    case dusk
    case ocean
    case forest
    case sakura
    case graphite

    var id: String { rawValue }

    var title: String {
        switch self {
        case .aurora: return L10n.tr("wallpaper.preset.aurora", default: "极光")
        case .dusk: return L10n.tr("wallpaper.preset.dusk", default: "暮光")
        case .ocean: return L10n.tr("wallpaper.preset.ocean", default: "深海")
        case .forest: return L10n.tr("wallpaper.preset.forest", default: "松林")
        case .sakura: return L10n.tr("wallpaper.preset.sakura", default: "樱霞")
        case .graphite: return L10n.tr("wallpaper.preset.graphite", default: "石墨")
        }
    }

    var estimatedBrightness: Double { 0.38 }

    func palette(dark: Bool) -> (base: [Color], orbs: [(Color, UnitPoint)]) {
        switch self {
        case .aurora:
            return dark
                ? ([Color(red: 0.05, green: 0.07, blue: 0.14), Color(red: 0.04, green: 0.09, blue: 0.13), Color(red: 0.06, green: 0.06, blue: 0.13)],
                   [(Color(red: 0.39, green: 0.40, blue: 0.95).opacity(0.86), UnitPoint(x: 0.14, y: 0.12)),
                    (Color(red: 0.06, green: 0.73, blue: 0.51).opacity(0.70), UnitPoint(x: 0.86, y: 0.18)),
                    (Color(red: 0.22, green: 0.74, blue: 0.97).opacity(0.54), UnitPoint(x: 0.52, y: 0.94))])
                : ([Color(red: 0.93, green: 0.95, blue: 1.00), Color(red: 0.93, green: 0.99, blue: 0.96), Color(red: 0.94, green: 0.98, blue: 1.00)],
                   [(Color(red: 0.39, green: 0.40, blue: 0.95).opacity(0.42), UnitPoint(x: 0.14, y: 0.12)),
                    (Color(red: 0.06, green: 0.73, blue: 0.51).opacity(0.36), UnitPoint(x: 0.86, y: 0.18)),
                    (Color(red: 0.22, green: 0.74, blue: 0.97).opacity(0.32), UnitPoint(x: 0.52, y: 0.94))])
        case .dusk:
            return dark
                ? ([Color(red: 0.11, green: 0.07, blue: 0.09), Color(red: 0.11, green: 0.06, blue: 0.13), Color(red: 0.07, green: 0.06, blue: 0.14)],
                   [(Color(red: 0.96, green: 0.62, blue: 0.04).opacity(0.76), UnitPoint(x: 0.18, y: 0.14)),
                    (Color(red: 0.93, green: 0.28, blue: 0.60).opacity(0.66), UnitPoint(x: 0.86, y: 0.24)),
                    (Color(red: 0.49, green: 0.23, blue: 0.93).opacity(0.58), UnitPoint(x: 0.46, y: 0.92))])
                : ([Color(red: 1.00, green: 0.98, blue: 0.92), Color(red: 0.99, green: 0.95, blue: 0.97), Color(red: 0.96, green: 0.95, blue: 1.00)],
                   [(Color(red: 0.96, green: 0.62, blue: 0.04).opacity(0.38), UnitPoint(x: 0.18, y: 0.14)),
                    (Color(red: 0.93, green: 0.28, blue: 0.60).opacity(0.30), UnitPoint(x: 0.86, y: 0.24)),
                    (Color(red: 0.55, green: 0.36, blue: 0.96).opacity(0.28), UnitPoint(x: 0.46, y: 0.92))])
        case .ocean:
            return dark
                ? ([Color(red: 0.04, green: 0.08, blue: 0.15), Color(red: 0.04, green: 0.11, blue: 0.18), Color(red: 0.04, green: 0.07, blue: 0.13)],
                   [(Color(red: 0.05, green: 0.65, blue: 0.91).opacity(0.78), UnitPoint(x: 0.16, y: 0.16)),
                    (Color(red: 0.15, green: 0.39, blue: 0.92).opacity(0.76), UnitPoint(x: 0.84, y: 0.20)),
                    (Color(red: 0.08, green: 0.72, blue: 0.65).opacity(0.52), UnitPoint(x: 0.50, y: 0.94))])
                : ([Color(red: 0.88, green: 0.95, blue: 1.00), Color(red: 0.94, green: 0.96, blue: 1.00), Color(red: 0.94, green: 0.99, blue: 0.98)],
                   [(Color(red: 0.05, green: 0.65, blue: 0.91).opacity(0.40), UnitPoint(x: 0.16, y: 0.16)),
                    (Color(red: 0.23, green: 0.51, blue: 0.96).opacity(0.34), UnitPoint(x: 0.84, y: 0.20)),
                    (Color(red: 0.08, green: 0.72, blue: 0.65).opacity(0.28), UnitPoint(x: 0.50, y: 0.94))])
        case .forest:
            return dark
                ? ([Color(red: 0.04, green: 0.10, blue: 0.08), Color(red: 0.04, green: 0.12, blue: 0.11), Color(red: 0.06, green: 0.11, blue: 0.08)],
                   [(Color(red: 0.06, green: 0.73, blue: 0.51).opacity(0.76), UnitPoint(x: 0.20, y: 0.14)),
                    (Color(red: 0.08, green: 0.72, blue: 0.65).opacity(0.66), UnitPoint(x: 0.82, y: 0.28)),
                    (Color(red: 0.52, green: 0.80, blue: 0.09).opacity(0.40), UnitPoint(x: 0.44, y: 0.92))])
                : ([Color(red: 0.93, green: 0.99, blue: 0.96), Color(red: 0.94, green: 0.99, blue: 0.98), Color(red: 0.97, green: 1.00, blue: 0.91)],
                   [(Color(red: 0.06, green: 0.73, blue: 0.51).opacity(0.36), UnitPoint(x: 0.20, y: 0.14)),
                    (Color(red: 0.08, green: 0.72, blue: 0.65).opacity(0.32), UnitPoint(x: 0.82, y: 0.28)),
                    (Color(red: 0.52, green: 0.80, blue: 0.09).opacity(0.24), UnitPoint(x: 0.44, y: 0.92))])
        case .sakura:
            return dark
                ? ([Color(red: 0.11, green: 0.06, blue: 0.09), Color(red: 0.10, green: 0.06, blue: 0.13), Color(red: 0.11, green: 0.08, blue: 0.07)],
                   [(Color(red: 0.96, green: 0.25, blue: 0.37).opacity(0.72), UnitPoint(x: 0.18, y: 0.16)),
                    (Color(red: 0.66, green: 0.33, blue: 0.97).opacity(0.66), UnitPoint(x: 0.84, y: 0.20)),
                    (Color(red: 0.98, green: 0.57, blue: 0.24).opacity(0.46), UnitPoint(x: 0.50, y: 0.94))])
                : ([Color(red: 1.00, green: 0.95, blue: 0.95), Color(red: 0.98, green: 0.96, blue: 1.00), Color(red: 1.00, green: 0.97, blue: 0.93)],
                   [(Color(red: 0.96, green: 0.25, blue: 0.37).opacity(0.32), UnitPoint(x: 0.18, y: 0.16)),
                    (Color(red: 0.66, green: 0.33, blue: 0.97).opacity(0.28), UnitPoint(x: 0.84, y: 0.20)),
                    (Color(red: 0.98, green: 0.57, blue: 0.24).opacity(0.26), UnitPoint(x: 0.50, y: 0.94))])
        case .graphite:
            return dark
                ? ([Color(red: 0.07, green: 0.08, blue: 0.11), Color(red: 0.08, green: 0.09, blue: 0.14), Color(red: 0.05, green: 0.07, blue: 0.09)],
                   [(Color(red: 0.58, green: 0.64, blue: 0.72).opacity(0.54), UnitPoint(x: 0.22, y: 0.14)),
                    (Color(red: 0.39, green: 0.40, blue: 0.95).opacity(0.48), UnitPoint(x: 0.80, y: 0.24)),
                    (Color(red: 0.28, green: 0.33, blue: 0.41).opacity(0.60), UnitPoint(x: 0.48, y: 0.92))])
                : ([Color(red: 0.95, green: 0.96, blue: 0.98), Color(red: 0.93, green: 0.95, blue: 1.00), Color(red: 0.97, green: 0.98, blue: 0.99)],
                   [(Color(red: 0.39, green: 0.45, blue: 0.55).opacity(0.32), UnitPoint(x: 0.22, y: 0.14)),
                    (Color(red: 0.39, green: 0.40, blue: 0.95).opacity(0.24), UnitPoint(x: 0.80, y: 0.24)),
                    (Color(red: 0.58, green: 0.64, blue: 0.72).opacity(0.36), UnitPoint(x: 0.48, y: 0.92))])
        }
    }
}

struct WallpaperPresetLayer: View {
    let preset: WallpaperPreset
    let isDark: Bool

    var body: some View {
        let palette = preset.palette(dark: isDark)
        GeometryReader { geo in
            let radius = max(geo.size.width, geo.size.height) * 0.75
            ZStack {
                LinearGradient(colors: palette.base, startPoint: .topLeading, endPoint: .bottomTrailing)
                ForEach(Array(palette.orbs.enumerated()), id: \.offset) { _, orb in
                    RadialGradient(colors: [orb.0, .clear], center: orb.1, startRadius: 0, endRadius: radius)
                }
            }
        }
    }
}

struct WallpaperStyle: Equatable, Sendable {
    static let opacityRange: ClosedRange<Double> = 0.15...1.0
    static let blurRange: ClosedRange<Double> = 0...24
    static let cardOpacityRange: ClosedRange<Double> = 0.45...1.0

    static let `default` = WallpaperStyle(
        opacity: 0.72,
        blur: 0,
        cardOpacity: 0.76,
        dimInDark: true
    )

    var opacity: Double
    var blur: Double
    var cardOpacity: Double
    var dimInDark: Bool

    func clamped() -> WallpaperStyle {
        WallpaperStyle(
            opacity: min(Self.opacityRange.upperBound, max(Self.opacityRange.lowerBound, opacity.isFinite ? opacity : Self.default.opacity)),
            blur: min(Self.blurRange.upperBound, max(Self.blurRange.lowerBound, blur.isFinite ? blur : Self.default.blur)).rounded(),
            cardOpacity: min(Self.cardOpacityRange.upperBound, max(Self.cardOpacityRange.lowerBound, cardOpacity.isFinite ? cardOpacity : Self.default.cardOpacity)),
            dimInDark: dimInDark
        )
    }

    var isDefault: Bool {
        abs(opacity - Self.default.opacity) < 0.005
            && abs(blur - Self.default.blur) < 0.5
            && abs(cardOpacity - Self.default.cardOpacity) < 0.005
            && dimInDark == Self.default.dimInDark
    }
}

private struct PreblurredWallpaper {
    let wallpaperId: UUID
    let radius: Double
    let image: UIImage
}

private final class WallpaperBlurRenderer: @unchecked Sendable {
    static let shared = WallpaperBlurRenderer()
    private let context = CIContext(options: [.cacheIntermediates: false])

    func renderBlurred(_ source: UIImage, pointRadius: Double, viewportMaxPoints: CGFloat) -> UIImage? {
        guard pointRadius > 0.1, let cgImage = source.cgImage else { return nil }
        let srcW = CGFloat(cgImage.width)
        let srcH = CGFloat(cgImage.height)
        guard srcW > 0, srcH > 0 else { return nil }

        // Downscale blurred backdrops to save VRAM/GPU while matching the visual Gaussian kernel.
        let targetMax: CGFloat = 1024
        let downscale = min(1.0, targetMax / max(srcW, srcH))
        var ci = CIImage(cgImage: cgImage)
        if downscale < 0.999 {
            ci = ci.transformed(by: CGAffineTransform(scaleX: downscale, y: downscale))
        }
        let extent = ci.extent
        let pxPerPoint = max(extent.width, extent.height) / max(1, viewportMaxPoints)
        let filter = CIFilter.gaussianBlur()
        filter.inputImage = ci.clampedToExtent()
        filter.radius = Float(max(0.5, pointRadius * Double(pxPerPoint)))
        guard let output = filter.outputImage?.cropped(to: extent),
              let rendered = context.createCGImage(output, from: extent) else {
            return nil
        }
        return UIImage(cgImage: rendered)
    }
}

@MainActor @Observable
final class WorkspaceAppearance {
    private let defaults: UserDefaults
    private let file: URL
    private static let key = "tokenvane.theme.translucent"
    private static let presetKey = "tokenvane.wallpaper.preset_id"
    private static let opacityKey = "tokenvane.wallpaper.opacity"
    private static let blurKey = "tokenvane.wallpaper.blur"
    private static let cardOpacityKey = "tokenvane.wallpaper.card_opacity"
    private static let dimInDarkKey = "tokenvane.wallpaper.dim_in_dark"

    private(set) var wallpaper: Wallpaper?
    private var preblurredWallpaper: PreblurredWallpaper?
    private(set) var saving = false
    private var revision = 0
    @ObservationIgnored private var blurTask: Task<Void, Never>?

    var translucent: Bool {
        didSet {
            guard translucent != oldValue else { return }
            defaults.set(translucent, forKey: Self.key)
        }
    }
    var presetId: String? {
        didSet {
            guard presetId != oldValue else { return }
            defaults.set(presetId, forKey: Self.presetKey)
        }
    }
    var wallpaperOpacity: Double {
        didSet {
            let clamped = min(WallpaperStyle.opacityRange.upperBound, max(WallpaperStyle.opacityRange.lowerBound, wallpaperOpacity))
            if clamped != wallpaperOpacity { wallpaperOpacity = clamped; return }
            guard clamped != oldValue else { return }
            defaults.set(clamped, forKey: Self.opacityKey)
        }
    }
    var wallpaperBlur: Double {
        didSet {
            let clamped = min(WallpaperStyle.blurRange.upperBound, max(WallpaperStyle.blurRange.lowerBound, wallpaperBlur)).rounded()
            if clamped != wallpaperBlur { wallpaperBlur = clamped; return }
            guard clamped != oldValue else { return }
            defaults.set(clamped, forKey: Self.blurKey)
            scheduleBlurUpdate(debounce: true)
        }
    }
    var cardOpacity: Double {
        didSet {
            let clamped = min(WallpaperStyle.cardOpacityRange.upperBound, max(WallpaperStyle.cardOpacityRange.lowerBound, cardOpacity))
            if clamped != cardOpacity { cardOpacity = clamped; return }
            guard clamped != oldValue else { return }
            defaults.set(clamped, forKey: Self.cardOpacityKey)
        }
    }
    var dimInDark: Bool {
        didSet {
            guard dimInDark != oldValue else { return }
            defaults.set(dimInDark, forKey: Self.dimInDarkKey)
        }
    }

    @ObservationIgnored var viewport: CGSize = CGSize(width: 390, height: 844)

    var preset: WallpaperPreset? {
        presetId.flatMap(WallpaperPreset.init(rawValue:))
    }

    var hasCustomBackground: Bool {
        wallpaper != nil || preset != nil
    }

    var style: WallpaperStyle {
        get {
            WallpaperStyle(
                opacity: wallpaperOpacity,
                blur: wallpaperBlur,
                cardOpacity: cardOpacity,
                dimInDark: dimInDark
            )
        }
        set {
            let normalized = newValue.clamped()
            wallpaperOpacity = normalized.opacity
            wallpaperBlur = normalized.blur
            cardOpacity = normalized.cardOpacity
            dimInDark = normalized.dimInDark
        }
    }

    init(defaults: UserDefaults, file: URL = URL.applicationSupportDirectory.appending(path: "workspace.jpg")) {
        self.defaults = defaults
        self.file = file
        translucent = defaults.object(forKey: Self.key) as? Bool ?? true
        presetId = defaults.string(forKey: Self.presetKey)
        let savedOpacity = defaults.object(forKey: Self.opacityKey) as? Double ?? WallpaperStyle.default.opacity
        let savedBlur = defaults.object(forKey: Self.blurKey) as? Double ?? WallpaperStyle.default.blur
        let savedCard = defaults.object(forKey: Self.cardOpacityKey) as? Double ?? WallpaperStyle.default.cardOpacity
        let savedDim = defaults.object(forKey: Self.dimInDarkKey) as? Bool ?? WallpaperStyle.default.dimInDark
        let normalized = WallpaperStyle(opacity: savedOpacity, blur: savedBlur, cardOpacity: savedCard, dimInDark: savedDim).clamped()
        wallpaperOpacity = normalized.opacity
        wallpaperBlur = normalized.blur
        cardOpacity = normalized.cardOpacity
        dimInDark = normalized.dimInDark
    }

    func load() async {
        let start = revision
        guard wallpaper == nil, !saving else { return }
        let result = await Task.detached(priority: .userInitiated) { [file] in
            try? Wallpaper(data: Data(contentsOf: file))
        }.value
        if start == revision {
            wallpaper = result
            scheduleBlurUpdate(debounce: false)
        }
    }

    func save(_ source: Wallpaper, crop: WallpaperCrop, aspect: CGFloat, style newStyle: WallpaperStyle? = nil) async throws {
        guard !saving else { return }
        saving = true
        defer { saving = false }
        let result = try await Task.detached(priority: .userInitiated) { [file] in
            let data = try crop.render(source.image, aspect: aspect)
            let saved = try Wallpaper(data: data)
            try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: file, options: [.atomic, .completeFileProtection])
            return saved
        }.value
        revision += 1
        wallpaper = result
        presetId = nil
        if let newStyle {
            style = newStyle
        }
        scheduleBlurUpdate(debounce: false)
    }

    func selectPreset(_ next: WallpaperPreset?, style newStyle: WallpaperStyle? = nil) throws {
        guard !saving else { return }
        // Always bump revision and remove any stored photo so an in-flight `load()` or restart
        // cannot resurrect an older wallpaper over the newly selected preset.
        do { try FileManager.default.removeItem(at: file) }
        catch CocoaError.fileNoSuchFile { }
        revision += 1
        wallpaper = nil
        presetId = next?.rawValue
        if let newStyle {
            style = newStyle
        }
        scheduleBlurUpdate(debounce: false)
    }

    func resetEffects() {
        style = .default
    }

    func remove() throws {
        guard !saving else { return }
        do { try FileManager.default.removeItem(at: file) }
        catch CocoaError.fileNoSuchFile { }
        revision += 1
        wallpaper = nil
        presetId = nil
        scheduleBlurUpdate(debounce: false)
    }

    func cachedBlurredImage(for picture: Wallpaper) -> UIImage? {
        guard wallpaperBlur > 0.5,
              let cached = preblurredWallpaper,
              cached.wallpaperId == picture.id,
              abs(cached.radius - wallpaperBlur) < 0.5 else {
            return nil
        }
        return cached.image
    }

    private func scheduleBlurUpdate(debounce: Bool) {
        blurTask?.cancel()
        blurTask = nil
        guard let picture = wallpaper, wallpaperBlur > 0.5 else {
            if preblurredWallpaper != nil { preblurredWallpaper = nil }
            return
        }
        if let cached = preblurredWallpaper,
           cached.wallpaperId == picture.id,
           abs(cached.radius - wallpaperBlur) < 0.5 {
            return
        }
        let targetId = picture.id
        let targetRadius = wallpaperBlur
        let sourceImage = picture.image
        let viewportMax = max(viewport.width, viewport.height)
        blurTask = Task { [weak self] in
            if debounce {
                try? await Task.sleep(for: .milliseconds(120))
            }
            guard !Task.isCancelled else { return }
            let renderTask = Task.detached(priority: .userInitiated) {
                guard !Task.isCancelled else { return Optional<UIImage>.none }
                return WallpaperBlurRenderer.shared.renderBlurred(
                    sourceImage,
                    pointRadius: targetRadius,
                    viewportMaxPoints: viewportMax
                )
            }
            let rendered = await withTaskCancellationHandler {
                await renderTask.value
            } onCancel: {
                renderTask.cancel()
            }
            guard !Task.isCancelled, let self else { return }
            guard self.wallpaper?.id == targetId, abs(self.wallpaperBlur - targetRadius) < 0.5 else { return }
            if let rendered {
                self.preblurredWallpaper = PreblurredWallpaper(
                    wallpaperId: targetId,
                    radius: targetRadius,
                    image: rendered
                )
            }
        }
    }

    /// Maps user opacity + optional dark-mode dimming to effective wallpaper opacity over the canvas.
    static func effectiveImageOpacity(
        style: WallpaperStyle,
        brightness: Double,
        isDark: Bool,
        reduceTransparency: Bool,
        increasedContrast: Bool
    ) -> Double {
        if increasedContrast || reduceTransparency { return 0.1 }
        let normalized = style.clamped()
        let luma = min(1, max(0, brightness))
        let dimPenalty = (normalized.dimInDark && isDark) ? (0.18 + luma * 0.38) : 0
        return min(1.0, max(0.08, normalized.opacity * (1.0 - dimPenalty)))
    }
}

extension EnvironmentValues {
    @Entry var workspaceOpacity: Double = 1
}

struct WorkspaceBackdrop: View {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    let appearance: WorkspaceAppearance
    let tab: MainTab
    let accent: Color

    private var focus: UnitPoint {
        switch tab {
        case .overview: .init(x: 0.1, y: 0.06)
        case .analytics: .init(x: 0.55, y: 0.02)
        case .models: .init(x: 0.94, y: 0.22)
        case .quotas: .init(x: 0.18, y: 0.38)
        case .settings: .init(x: 0.68, y: 0.16)
        }
    }

    var body: some View {
        GeometryReader { geo in
            let size = geo.size
            let isDark = scheme == .dark
            let blur = appearance.wallpaperBlur
            let blurScale = blur > 0 ? 1.0 + blur * 0.005 : 1.0

            ZStack {
                SemanticColors.surfaceCanvas
                if let picture = appearance.wallpaper {
                    let effectiveOpacity = WorkspaceAppearance.effectiveImageOpacity(
                        style: appearance.style,
                        brightness: picture.brightness,
                        isDark: isDark,
                        reduceTransparency: reduceTransparency,
                        increasedContrast: contrast == .increased
                    )
                    if blur < 0.5 {
                        Image(uiImage: picture.image).resizable().scaledToFill()
                            .frame(width: size.width, height: size.height)
                            .clipped()
                            .opacity(effectiveOpacity)
                    } else if let preblurred = appearance.cachedBlurredImage(for: picture) {
                        Image(uiImage: preblurred).resizable().scaledToFill()
                            .frame(width: size.width, height: size.height)
                            .clipped()
                            .opacity(effectiveOpacity)
                    } else {
                        Image(uiImage: picture.image).resizable().scaledToFill()
                            .frame(width: size.width, height: size.height)
                            .scaleEffect(blurScale)
                            .blur(radius: blur)
                            .clipped()
                            .opacity(effectiveOpacity)
                    }
                    if effectiveOpacity > 0.45 {
                        LinearGradient(
                            colors: [SemanticColors.surfaceCanvas.opacity(0.42 * effectiveOpacity), .clear],
                            startPoint: .top,
                            endPoint: UnitPoint(x: 0.5, y: 0.22)
                        )
                    }
                } else if let preset = appearance.preset {
                    let effectiveOpacity = WorkspaceAppearance.effectiveImageOpacity(
                        style: appearance.style,
                        brightness: preset.estimatedBrightness,
                        isDark: isDark,
                        reduceTransparency: reduceTransparency,
                        increasedContrast: contrast == .increased
                    )
                    if blur < 0.5 {
                        WallpaperPresetLayer(preset: preset, isDark: isDark)
                            .frame(width: size.width, height: size.height)
                            .clipped()
                            .opacity(effectiveOpacity)
                    } else {
                        WallpaperPresetLayer(preset: preset, isDark: isDark)
                            .frame(width: size.width, height: size.height)
                            .scaleEffect(blurScale)
                            .blur(radius: blur)
                            .clipped()
                            .opacity(effectiveOpacity)
                    }
                } else if !reduceTransparency && contrast != .increased {
                    let radius = max(size.width, size.height) * 0.64
                    RadialGradient(colors: [accent.opacity(0.24), .clear], center: focus,
                                   startRadius: 0, endRadius: radius)
                    RadialGradient(colors: [accent.opacity(0.13), .clear],
                                   center: UnitPoint(x: 1 - focus.x, y: 1 - focus.y),
                                   startRadius: 0, endRadius: radius)
                }
            }
            .animation(reduceMotion || appearance.hasCustomBackground ? nil : .easeInOut(duration: 0.48), value: tab)
            .onChange(of: size, initial: true) { _, new in
                if new.width > 0 && new.height > 0 { appearance.viewport = new }
            }
        }
        .ignoresSafeArea()
        .accessibilityHidden(true)
        .allowsHitTesting(false)
    }
}
