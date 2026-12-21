import PhotosUI
import SwiftUI

/// Pan is a fraction of the available overhang on each side. Preview and export
/// use the same coordinates even when the device or the editor changes size.
struct WallpaperCrop: Equatable, Sendable {
    var turns = 0
    var flipped = false
    var zoom: CGFloat = 1
    var pan: CGSize = .zero

    func placement(image: CGSize, frame: CGSize) -> (size: CGSize, travel: CGSize, offset: CGSize) {
        let rotated = !turns.isMultiple(of: 2)
        let w = rotated ? image.height : image.width
        let h = rotated ? image.width : image.height
        let scale = max(frame.width / w, frame.height / h) * max(1, zoom)
        let travel = CGSize(width: max(0, (w * scale - frame.width) / 2),
                            height: max(0, (h * scale - frame.height) / 2))
        return (CGSize(width: image.width * scale, height: image.height * scale), travel,
                CGSize(width: travel.width * max(-1, min(1, pan.width)),
                       height: travel.height * max(-1, min(1, pan.height))))
    }

    func render(_ image: UIImage, aspect: CGFloat) throws -> Data {
        guard aspect > 0, aspect.isFinite else { throw CocoaError(.fileWriteUnknown) }
        let size = CGSize(width: max(1, (2400 * min(1, aspect)).rounded()),
                          height: max(1, (2400 / max(1, aspect)).rounded()))
        let layout = placement(image: image.size, frame: size)
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        format.opaque = true
        return UIGraphicsImageRenderer(size: size, format: format).jpegData(withCompressionQuality: 0.9) { renderer in
            let context = renderer.cgContext
            context.setFillColor(UIColor.black.cgColor)
            context.fill(CGRect(origin: .zero, size: size))
            context.translateBy(x: size.width / 2 + layout.offset.width, y: size.height / 2 + layout.offset.height)
            context.scaleBy(x: flipped ? -1 : 1, y: 1)
            context.rotate(by: CGFloat(turns) * .pi / 2)
            image.draw(in: CGRect(x: -layout.size.width / 2, y: -layout.size.height / 2,
                                  width: layout.size.width, height: layout.size.height))
        }
    }
}

struct WallpaperSettings: View {
    @Bindable var appearance: WorkspaceAppearance
    @State private var selection: PhotosPickerItem?
    @State private var editing: Wallpaper?
    @State private var failed = false
    @State private var confirmRemoval = false

    var body: some View {
        Toggle(L10n.tr("appearance.translucent", default: "半透明"), isOn: $appearance.translucent)
            .font(.subheadline)
            .accessibilityIdentifier("settings.translucent")
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label(L10n.tr("appearance.wallpaper", default: "自定义背景"), systemImage: "photo")
                    .foregroundStyle(.primary)
                Spacer()
                if selection != nil { ProgressView() }
                PhotosPicker(selection: $selection, matching: .images, preferredItemEncoding: .current) {
                    Text(L10n.tr("wallpaper.choose", default: "选择照片"))
                }
                .accessibilityIdentifier("settings.chooseWallpaper")
            }
            if let current = appearance.wallpaper {
                HStack(spacing: 18) {
                    Image(uiImage: current.image).resizable().scaledToFill()
                        .frame(width: 48, height: 60).clipShape(.rect(cornerRadius: 9))
                    Button(L10n.tr("wallpaper.edit", default: "编辑")) { editing = current }
                    Spacer()
                    Button(L10n.tr("wallpaper.remove", default: "移除"), role: .destructive) { confirmRemoval = true }
                        .confirmationDialog(L10n.tr("wallpaper.confirm", default: "移除自定义背景？"),
                                            isPresented: $confirmRemoval, titleVisibility: .visible) {
                            Button(L10n.tr("wallpaper.remove", default: "移除"), role: .destructive) {
                                do { try appearance.remove() } catch { failed = true }
                            }
                        }
                }
            }
        }
        .font(.subheadline)
        .buttonStyle(.borderless)
        .disabled(selection != nil || appearance.saving)
        .task(id: selection) {
            guard let item = selection else { return }
            defer { if !Task.isCancelled { selection = nil } }
            do {
                guard let bytes = try await item.loadTransferable(type: Data.self) else {
                    throw CocoaError(.fileReadCorruptFile)
                }
                let decoded = try await Task.detached(priority: .userInitiated) { try Wallpaper(data: bytes) }.value
                if !Task.isCancelled { editing = decoded }
            } catch {
                if !Task.isCancelled { failed = true }
            }
        }
        .sheet(item: $editing) { source in
            WallpaperEditor(appearance: appearance, source: source)
        }
        .alert(L10n.tr("wallpaper.error", default: "无法更新背景，请重试"), isPresented: $failed) {}
    }
}

struct WallpaperEditor: View {
    @Environment(\.dismiss) private var dismiss
    let appearance: WorkspaceAppearance
    let source: Wallpaper
    @State private var crop = WallpaperCrop()
    @GestureState private var gestureCrop: WallpaperCrop?
    @State private var failed = false

    private var aspect: CGFloat { appearance.viewport.width / appearance.viewport.height }

    var body: some View {
        NavigationStack {
            VStack(spacing: 12) {
                GeometryReader { geo in
                    let width = min(geo.size.width, geo.size.height * aspect)
                    let size = CGSize(width: width, height: width / aspect)
                    preview(size)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                HStack {
                    Image(systemName: "minus.magnifyingglass")
                    Slider(value: $crop.zoom, in: 1...5)
                        .accessibilityLabel(L10n.tr("wallpaper.zoom", default: "缩放"))
                    Image(systemName: "plus.magnifyingglass")
                }
                HStack(spacing: 24) {
                    Button {
                        crop.turns = (crop.turns + (crop.flipped ? 3 : 1)) % 4
                        crop.pan = CGSize(width: -crop.pan.height, height: crop.pan.width)
                    } label: {
                        Label(L10n.tr("wallpaper.rotate", default: "旋转"), systemImage: "rotate.right")
                    }
                    Button {
                        crop.flipped.toggle()
                        crop.pan.width.negate()
                    } label: {
                        Label(L10n.tr("wallpaper.flip", default: "翻转"), systemImage: "arrow.left.and.right.righttriangle.left.righttriangle.right")
                    }
                    Button { crop = WallpaperCrop() } label: {
                        Label(L10n.tr("wallpaper.reset", default: "还原"), systemImage: "arrow.counterclockwise")
                    }
                }
                .labelStyle(.iconOnly)
                .buttonStyle(.bordered)
                .controlSize(.large)
            }
            .padding()
            .navigationTitle(L10n.tr("wallpaper.crop", default: "裁剪背景"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L10n.tr("wallpaper.cancel", default: "取消")) { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("wallpaper.apply", default: "使用")) {
                        Task {
                            do {
                                try await appearance.save(source, crop: crop, aspect: aspect)
                                dismiss()
                            } catch { failed = true }
                        }
                    }
                }
            }
            .alert(L10n.tr("wallpaper.error", default: "无法更新背景，请重试"), isPresented: $failed) {}
        }
        .disabled(appearance.saving)
        .interactiveDismissDisabled(appearance.saving)
        .overlay { if appearance.saving { ProgressView() } }
    }

    private func adjusted(_ size: CGSize, translation: CGSize, scale: CGFloat) -> WallpaperCrop {
        var next = crop
        next.zoom = min(5, max(1, crop.zoom * scale))
        let travel = next.placement(image: source.image.size, frame: size).travel
        func move(_ start: CGFloat, _ delta: CGFloat, _ distance: CGFloat) -> CGFloat {
            distance > 0.01 ? min(1, max(-1, start + delta / distance)) : 0
        }
        next.pan = CGSize(width: move(crop.pan.width, translation.width, travel.width),
                          height: move(crop.pan.height, translation.height, travel.height))
        return next
    }

    private func preview(_ size: CGSize) -> some View {
        let current = gestureCrop ?? crop
        let layout = current.placement(image: source.image.size, frame: size)
        return Image(uiImage: source.image)
            .resizable()
            .frame(width: layout.size.width, height: layout.size.height)
            .rotationEffect(.degrees(Double(crop.turns) * 90))
            .scaleEffect(x: crop.flipped ? -1 : 1, y: 1)
            .offset(layout.offset)
            .frame(width: size.width, height: size.height)
            .background(.black)
            .clipShape(.rect(cornerRadius: 18))
            .overlay(RoundedRectangle(cornerRadius: 18).strokeBorder(.white.opacity(0.3)))
            .contentShape(Rectangle())
            .gesture(DragGesture().simultaneously(with: MagnifyGesture())
                .updating($gestureCrop) { value, state, _ in
                    state = adjusted(size, translation: value.first?.translation ?? .zero,
                                     scale: value.second?.magnification ?? 1)
                }
                .onEnded { value in
                    crop = adjusted(size, translation: value.first?.translation ?? .zero,
                                    scale: value.second?.magnification ?? 1)
                })
            .accessibilityElement()
            .accessibilityLabel(L10n.tr("wallpaper.preview", default: "拖动和缩放照片以裁剪"))
            .accessibilityAction(named: Text(L10n.tr("wallpaper.left", default: "向左移动照片"))) {
                crop.pan.width = max(-1, crop.pan.width - 0.2)
            }
            .accessibilityAction(named: Text(L10n.tr("wallpaper.right", default: "向右移动照片"))) {
                crop.pan.width = min(1, crop.pan.width + 0.2)
            }
            .accessibilityAction(named: Text(L10n.tr("wallpaper.up", default: "向上移动照片"))) {
                crop.pan.height = max(-1, crop.pan.height - 0.2)
            }
            .accessibilityAction(named: Text(L10n.tr("wallpaper.down", default: "向下移动照片"))) {
                crop.pan.height = min(1, crop.pan.height + 0.2)
            }
    }
}
