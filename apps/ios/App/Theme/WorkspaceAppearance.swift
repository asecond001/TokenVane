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

@MainActor @Observable
final class WorkspaceAppearance {
    private let defaults: UserDefaults
    private let file: URL
    private static let key = "tokenvane.theme.translucent"
    private(set) var wallpaper: Wallpaper?
    private(set) var saving = false
    private var revision = 0
    var translucent: Bool {
        didSet { defaults.set(translucent, forKey: Self.key) }
    }
    var viewport: CGSize = CGSize(width: 390, height: 844)

    init(defaults: UserDefaults, file: URL = URL.applicationSupportDirectory.appending(path: "workspace.jpg")) {
        self.defaults = defaults
        self.file = file
        translucent = defaults.object(forKey: Self.key) as? Bool ?? true
    }

    func load() async {
        let start = revision
        guard wallpaper == nil, !saving else { return }
        let result = await Task.detached(priority: .userInitiated) { [file] in
            try? Wallpaper(data: Data(contentsOf: file))
        }.value
        if start == revision { wallpaper = result }
    }

    func save(_ source: Wallpaper, crop: WallpaperCrop, aspect: CGFloat) async throws {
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
    }

    func remove() throws {
        guard !saving else { return }
        do { try FileManager.default.removeItem(at: file) }
        catch CocoaError.fileNoSuchFile { }
        revision += 1
        wallpaper = nil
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
            ZStack {
                SemanticColors.surfaceCanvas
                if let picture = appearance.wallpaper {
                    let mismatch = scheme == .dark ? picture.brightness : 1 - picture.brightness
                    Image(uiImage: picture.image).resizable().scaledToFill()
                        .frame(width: size.width, height: size.height)
                        .clipped()
                        .opacity(contrast == .increased || reduceTransparency ? 0.1 : 0.64 - mismatch * 0.32)
                    // Keep the title readable even if just the top of a dark photo is bright.
                    LinearGradient(colors: [SemanticColors.surfaceCanvas.opacity(0.52), .clear],
                                   startPoint: .top, endPoint: UnitPoint(x: 0.5, y: 0.24))
                } else if !reduceTransparency && contrast != .increased {
                    let radius = max(size.width, size.height) * 0.64
                    RadialGradient(colors: [accent.opacity(0.24), .clear], center: focus,
                                   startRadius: 0, endRadius: radius)
                    RadialGradient(colors: [accent.opacity(0.13), .clear],
                                   center: UnitPoint(x: 1 - focus.x, y: 1 - focus.y),
                                   startRadius: 0, endRadius: radius)
                }
            }
            .animation(reduceMotion ? nil : .easeInOut(duration: 0.48), value: tab)
            .onChange(of: size, initial: true) { _, new in
                if new.width > 0 && new.height > 0 { appearance.viewport = new }
            }
        }
        .ignoresSafeArea()
        .accessibilityHidden(true)
        .allowsHitTesting(false)
    }
}

struct WorkspaceSheet: ViewModifier {
    @Environment(\.workspaceOpacity) private var opacity
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast
    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: 26, style: .continuous)
        content
            .background(SemanticColors.surfaceCanvas.opacity(reduceTransparency || contrast == .increased ? 1 : opacity < 1 ? 0.38 : 0.78))
            .clipShape(shape)
            .overlay(shape.strokeBorder(SemanticColors.hairline, lineWidth: 0.75).allowsHitTesting(false))
            .padding(.horizontal, 5)
    }
}
