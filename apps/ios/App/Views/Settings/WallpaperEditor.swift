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

private enum WallpaperEditorTarget: Identifiable {
    case photo(Wallpaper, isNew: Bool)
    case preset(WallpaperPreset)

    var id: String {
        switch self {
        case .photo(let wallpaper, let isNew): return "photo-\(wallpaper.id.uuidString)-\(isNew)"
        case .preset(let preset): return "preset-\(preset.rawValue)"
        }
    }
}

private enum WallpaperEditorPanel: String, CaseIterable, Identifiable {
    case crop
    case effects

    var id: String { rawValue }

    var title: String {
        switch self {
        case .crop: return L10n.tr("wallpaper.tab.crop", default: "裁剪")
        case .effects: return L10n.tr("wallpaper.tab.effects", default: "透明度与效果")
        }
    }
}

struct WallpaperSettings: View {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Bindable var appearance: WorkspaceAppearance
    @State private var selection: PhotosPickerItem?
    @State private var editorTarget: WallpaperEditorTarget?
    @State private var failed = false
    @State private var confirmRemoval = false

    var body: some View {
        Toggle(L10n.tr("appearance.translucent", default: "半透明卡片"), isOn: $appearance.translucent)
            .accessibilityIdentifier("settings.translucent")

        VStack(alignment: .leading, spacing: 14) {
            // Telegram-style live interactive workspace preview
            WallpaperMiniPreviewCard(appearance: appearance, isDark: scheme == .dark)
                .onTapGesture { openCurrentEditor() }
                .accessibilityAddTraits(appearance.hasCustomBackground ? .isButton : [])
                .accessibilityLabel(L10n.tr("wallpaper.preview_open", default: "背景实时预览"))

            // Quick actions
            HStack(spacing: 12) {
                PhotosPicker(selection: $selection, matching: .images, preferredItemEncoding: .current) {
                    Label(
                        appearance.wallpaper != nil
                            ? L10n.tr("wallpaper.replace", default: "更换照片")
                            : L10n.tr("wallpaper.choose", default: "选择照片"),
                        systemImage: "photo.on.rectangle.angled"
                    )
                    .font(.subheadline.weight(.medium))
                }
                .accessibilityIdentifier("settings.chooseWallpaper")

                if selection != nil {
                    ProgressView().controlSize(.small)
                }

                Spacer()

                if appearance.hasCustomBackground {
                    Button {
                        openCurrentEditor()
                    } label: {
                        Text(L10n.tr("wallpaper.edit_preview", default: "调整与预览"))
                            .font(.subheadline.weight(.medium))
                    }
                    .accessibilityIdentifier("settings.editWallpaper")

                    Button(L10n.tr("wallpaper.remove", default: "移除"), role: .destructive) {
                        confirmRemoval = true
                    }
                    .font(.subheadline)
                    .confirmationDialog(
                        L10n.tr("wallpaper.confirm", default: "移除自定义背景？"),
                        isPresented: $confirmRemoval,
                        titleVisibility: .visible
                    ) {
                        Button(L10n.tr("wallpaper.remove", default: "移除"), role: .destructive) {
                            do { try appearance.remove() } catch { failed = true }
                        }
                    }
                }
            }
            .buttonStyle(.borderless)

            // Curated Telegram-style mesh wallpaper presets
            VStack(alignment: .leading, spacing: 8) {
                Text(L10n.tr("wallpaper.presets", default: "预设壁纸"))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 10) {
                        presetChip(preset: nil, title: L10n.tr("wallpaper.preset.default", default: "默认"))
                        ForEach(WallpaperPreset.allCases) { preset in
                            presetChip(preset: preset, title: preset.title)
                        }
                    }
                    .padding(.vertical, 2)
                }
            }
        }
        .padding(.vertical, 6)
        .disabled(selection != nil || appearance.saving)
        .task(id: selection) {
            guard let item = selection else { return }
            defer { if !Task.isCancelled { selection = nil } }
            do {
                guard let bytes = try await item.loadTransferable(type: Data.self) else {
                    throw CocoaError(.fileReadCorruptFile)
                }
                let decoded = try await Task.detached(priority: .userInitiated) { try Wallpaper(data: bytes) }.value
                if !Task.isCancelled { editorTarget = .photo(decoded, isNew: true) }
            } catch {
                if !Task.isCancelled { failed = true }
            }
        }
        .sheet(item: $editorTarget) { target in
            WallpaperEditor(appearance: appearance, target: target)
        }
        .alert(L10n.tr("wallpaper.error", default: "无法更新背景，请重试"), isPresented: $failed) {}

        if appearance.hasCustomBackground {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text(L10n.tr("wallpaper.opacity", default: "背景可见度"))
                    Spacer()
                    Text("\(Int((appearance.wallpaperOpacity * 100).rounded()))%")
                        .font(.footnote.monospacedDigit())
                        .foregroundStyle(SemanticColors.textSecondary)
                }
                Slider(value: $appearance.wallpaperOpacity, in: WallpaperStyle.opacityRange, step: 0.01)
                    .accessibilityLabel(L10n.tr("wallpaper.opacity", default: "背景可见度"))
            }
            .padding(.vertical, 4)

            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text(L10n.tr("wallpaper.blur", default: "背景模糊"))
                    Spacer()
                    Text(appearance.wallpaperBlur < 0.5
                         ? L10n.tr("wallpaper.blur.off", default: "关闭")
                         : "\(Int(appearance.wallpaperBlur.rounded()))")
                        .font(.footnote.monospacedDigit())
                        .foregroundStyle(SemanticColors.textSecondary)
                }
                Slider(value: $appearance.wallpaperBlur, in: WallpaperStyle.blurRange, step: 1)
                    .accessibilityLabel(L10n.tr("wallpaper.blur", default: "背景模糊"))
            }
            .padding(.vertical, 4)

            if appearance.translucent && !reduceTransparency && contrast != .increased {
                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        Text(L10n.tr("wallpaper.card_opacity", default: "卡片不透明度"))
                        Spacer()
                        Text("\(Int((appearance.cardOpacity * 100).rounded()))%")
                            .font(.footnote.monospacedDigit())
                            .foregroundStyle(SemanticColors.textSecondary)
                    }
                    Slider(value: $appearance.cardOpacity, in: WallpaperStyle.cardOpacityRange, step: 0.01)
                        .accessibilityLabel(L10n.tr("wallpaper.card_opacity", default: "卡片不透明度"))
                }
                .padding(.vertical, 4)
            }

            Toggle(L10n.tr("wallpaper.dim_dark", default: "深色模式调暗"), isOn: $appearance.dimInDark)
                .accessibilityIdentifier("settings.dimWallpaperDark")

            if !appearance.style.isDefault {
                Button(L10n.tr("wallpaper.reset_effects", default: "重置背景效果")) {
                    withAnimation(.snappy(duration: 0.2)) {
                        appearance.resetEffects()
                    }
                }
                .font(.subheadline)
            }
        }
    }

    private func openCurrentEditor() {
        if let current = appearance.wallpaper {
            editorTarget = .photo(current, isNew: false)
        } else if let preset = appearance.preset {
            editorTarget = .preset(preset)
        }
    }

    private func presetChip(preset: WallpaperPreset?, title: String) -> some View {
        let selected = (preset == nil && !appearance.hasCustomBackground)
            || (preset != nil && appearance.wallpaper == nil && appearance.preset == preset)
        return Button {
            do {
                try appearance.selectPreset(preset)
            } catch {
                failed = true
            }
        } label: {
            VStack(spacing: 5) {
                ZStack {
                    if let preset {
                        WallpaperPresetLayer(preset: preset, isDark: scheme == .dark)
                    } else {
                        SemanticColors.surfaceSubtle
                        Image(systemName: "slash.circle")
                            .font(.caption)
                            .foregroundStyle(SemanticColors.textSecondary)
                    }
                    if selected {
                        Image(systemName: "checkmark.circle.fill")
                            .font(.caption.weight(.bold))
                            .foregroundStyle(.white)
                            .shadow(radius: 2)
                    }
                }
                .frame(width: 52, height: 38)
                .clipShape(.rect(cornerRadius: 10, style: .continuous))
                .overlay {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(selected ? Color.accentColor : SemanticColors.hairline, lineWidth: selected ? 2 : 1)
                }
                Text(title)
                    .font(.caption2)
                    .foregroundStyle(selected ? .primary : SemanticColors.textSecondary)
            }
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// Miniature TokenVane Overview overlay used inside Settings and the full-screen editor
/// so users immediately verify contrast, blur, and card translucency (Telegram-style).
struct WallpaperMockScreenOverlay: View {
    @Environment(\.vaneAccentColor) private var accent
    let isDark: Bool
    let cardOpacity: Double
    var compact = false

    private var primaryText: Color { isDark ? Color(red: 0.95, green: 0.96, blue: 0.98) : Color(red: 0.08, green: 0.10, blue: 0.14) }
    private var secondaryText: Color { isDark ? Color.white.opacity(0.62) : Color.black.opacity(0.55) }
    private var cardFill: Color {
        (isDark ? Color(red: 0.082, green: 0.094, blue: 0.118) : Color.white).opacity(cardOpacity)
    }
    private var trackFill: Color { isDark ? Color.white.opacity(0.12) : Color.black.opacity(0.09) }

    var body: some View {
        VStack(alignment: .leading, spacing: compact ? 8 : 14) {
            VStack(alignment: .leading, spacing: 2) {
                Text(L10n.tr("overview.hero.today_tokens", default: "今日 Token"))
                    .font(compact ? .caption2 : .caption)
                    .foregroundStyle(secondaryText)
                Text("128.4K")
                    .font(.system(size: compact ? 22 : 34, weight: .bold))
                    .monospacedDigit()
                    .foregroundStyle(primaryText)
                Text("↑ 14.2% · $3.85")
                    .font(compact ? .caption2 : .caption)
                    .monospacedDigit()
                    .foregroundStyle(secondaryText)
            }

            VStack(alignment: .leading, spacing: compact ? 8 : 11) {
                mockQuotaRow(
                    title: "Codex · 5h",
                    remaining: "76%",
                    fraction: 0.76,
                    color: accent
                )
                Divider().overlay(isDark ? Color.white.opacity(0.08) : Color.black.opacity(0.06))
                mockQuotaRow(
                    title: "Claude · 5h",
                    remaining: "24%",
                    fraction: 0.24,
                    color: SemanticColors.statusWarning
                )
            }
            .padding(compact ? 10 : 14)
            .background(cardFill, in: RoundedRectangle(cornerRadius: compact ? 14 : 18, style: .continuous))
        }
        .padding(compact ? 14 : 20)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .allowsHitTesting(false)
        .accessibilityHidden(true)
    }

    private func mockQuotaRow(title: String, remaining: String, fraction: Double, color: Color) -> some View {
        VStack(alignment: .leading, spacing: compact ? 4 : 6) {
            HStack {
                Text(title)
                    .font(compact ? .caption2.weight(.medium) : .footnote.weight(.medium))
                    .foregroundStyle(primaryText)
                Spacer()
                Text(remaining)
                    .font(compact ? .caption2.weight(.semibold) : .footnote.weight(.semibold))
                    .monospacedDigit()
                    .foregroundStyle(color)
            }
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule(style: .continuous).fill(trackFill)
                    Capsule(style: .continuous).fill(color)
                        .frame(width: max(6, geo.size.width * fraction))
                }
            }
            .frame(height: compact ? 5 : 7)
        }
    }
}

private struct WallpaperMiniPreviewCard: View {
    @Environment(\.vaneAccentColor) private var accent
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    let appearance: WorkspaceAppearance
    let isDark: Bool

    private var canvasColor: Color {
        isDark ? Color(red: 0.043, green: 0.047, blue: 0.055) : Color(red: 0.957, green: 0.961, blue: 0.969)
    }

    var body: some View {
        let previewBlur = appearance.wallpaperBlur * 0.55
        let blurScale = previewBlur > 0 ? 1.0 + previewBlur * 0.008 : 1.0
        ZStack {
            canvasColor
            if let picture = appearance.wallpaper {
                let effectiveOpacity = WorkspaceAppearance.effectiveImageOpacity(
                    style: appearance.style,
                    brightness: picture.brightness,
                    isDark: isDark,
                    reduceTransparency: reduceTransparency,
                    increasedContrast: contrast == .increased
                )
                GeometryReader { geo in
                    if previewBlur < 0.25 {
                        Image(uiImage: picture.image).resizable().scaledToFill()
                            .frame(width: geo.size.width, height: geo.size.height)
                            .clipped()
                            .opacity(effectiveOpacity)
                    } else if let preblurred = appearance.cachedBlurredImage(for: picture) {
                        Image(uiImage: preblurred).resizable().scaledToFill()
                            .frame(width: geo.size.width, height: geo.size.height)
                            .clipped()
                            .opacity(effectiveOpacity)
                    } else {
                        Image(uiImage: picture.image).resizable().scaledToFill()
                            .frame(width: geo.size.width, height: geo.size.height)
                            .scaleEffect(blurScale)
                            .blur(radius: previewBlur)
                            .clipped()
                            .opacity(effectiveOpacity)
                    }
                }
            } else if let preset = appearance.preset {
                let effectiveOpacity = WorkspaceAppearance.effectiveImageOpacity(
                    style: appearance.style,
                    brightness: preset.estimatedBrightness,
                    isDark: isDark,
                    reduceTransparency: reduceTransparency,
                    increasedContrast: contrast == .increased
                )
                if previewBlur < 0.25 {
                    WallpaperPresetLayer(preset: preset, isDark: isDark)
                        .opacity(effectiveOpacity)
                } else {
                    WallpaperPresetLayer(preset: preset, isDark: isDark)
                        .scaleEffect(blurScale)
                        .blur(radius: previewBlur)
                        .opacity(effectiveOpacity)
                }
            } else {
                RadialGradient(colors: [accent.opacity(0.24), .clear], center: .topLeading, startRadius: 0, endRadius: 240)
            }

            let effectiveCardOpacity = (reduceTransparency || contrast == .increased || !appearance.translucent)
                ? 1.0
                : (appearance.hasCustomBackground ? appearance.cardOpacity : 0.85)
            WallpaperMockScreenOverlay(
                isDark: isDark,
                cardOpacity: effectiveCardOpacity,
                compact: true
            )
        }
        .frame(height: 176)
        .clipShape(.rect(cornerRadius: 18, style: .continuous))
        .overlay {
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .strokeBorder(SemanticColors.hairline, lineWidth: 1)
        }
    }
}

private struct WallpaperEditor: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var systemScheme
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    let appearance: WorkspaceAppearance
    let target: WallpaperEditorTarget

    @State private var crop = WallpaperCrop()
    @State private var cropModified = false
    @GestureState private var gestureCrop: WallpaperCrop?
    @State private var draftStyle: WallpaperStyle
    @State private var activePanel: WallpaperEditorPanel
    @State private var showUiPreview = true
    @State private var previewDark: Bool
    @State private var initializedTheme = false
    @State private var failed = false

    init(appearance: WorkspaceAppearance, target: WallpaperEditorTarget) {
        self.appearance = appearance
        self.target = target
        _draftStyle = State(initialValue: appearance.style)
        switch target {
        case .photo:
            _activePanel = State(initialValue: .crop)
        case .preset:
            _activePanel = State(initialValue: .effects)
        }
        _previewDark = State(initialValue: true)
    }

    private var aspect: CGFloat {
        max(0.35, min(2.2, appearance.viewport.width / max(1, appearance.viewport.height)))
    }

    private var isPhoto: Bool {
        if case .photo = target { return true }
        return false
    }

    private var previewCanvas: Color {
        previewDark ? Color(red: 0.043, green: 0.047, blue: 0.055) : Color(red: 0.957, green: 0.961, blue: 0.969)
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 12) {
                // Telegram-style preview controls bar
                HStack(spacing: 8) {
                    Button {
                        withAnimation(.snappy(duration: 0.2)) { showUiPreview.toggle() }
                    } label: {
                        Label(
                            L10n.tr("wallpaper.ui_preview", default: "界面预览"),
                            systemImage: showUiPreview ? "eye.fill" : "eye.slash"
                        )
                        .font(.caption.weight(.medium))
                    }
                    .buttonStyle(.bordered)
                    .tint(showUiPreview ? .accentColor : .secondary)

                    Spacer()

                    Picker(L10n.tr("wallpaper.preview_theme", default: "预览外观"), selection: $previewDark) {
                        Label(L10n.tr("settings.prefs.theme.dark", default: "深色"), systemImage: "moon.fill").tag(true)
                        Label(L10n.tr("settings.prefs.theme.light", default: "浅色"), systemImage: "sun.max.fill").tag(false)
                    }
                    .pickerStyle(.segmented)
                    .frame(maxWidth: 160)
                }

                GeometryReader { geo in
                    let availableW = max(1, geo.size.width)
                    let availableH = max(1, geo.size.height)
                    let width = min(availableW, availableH * aspect)
                    let size = CGSize(width: width, height: width / aspect)
                    preview(size)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                .frame(minHeight: 150)

                if isPhoto {
                    Picker("", selection: $activePanel) {
                        ForEach(WallpaperEditorPanel.allCases) { panel in
                            Text(panel.title).tag(panel)
                        }
                    }
                    .pickerStyle(.segmented)
                }

                ScrollView {
                    if isPhoto && activePanel == .crop {
                        cropControls
                    } else {
                        effectControls
                    }
                }
                .scrollBounceBehavior(.basedOnSize)
                .frame(maxHeight: 230)
            }
            .padding()
            .navigationTitle(L10n.tr("wallpaper.studio_title", default: "自定义背景"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L10n.tr("wallpaper.cancel", default: "取消")) { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("wallpaper.apply", default: "使用")) {
                        Task { await applyChanges() }
                    }
                }
            }
            .alert(L10n.tr("wallpaper.error", default: "无法更新背景，请重试"), isPresented: $failed) {}
            .onAppear {
                if !initializedTheme {
                    previewDark = systemScheme == .dark
                    initializedTheme = true
                }
            }
        }
        .disabled(appearance.saving)
        .interactiveDismissDisabled(appearance.saving)
        .overlay { if appearance.saving { ProgressView() } }
    }

    private var cropControls: some View {
        VStack(spacing: 12) {
            HStack {
                Image(systemName: "minus.magnifyingglass")
                Slider(value: Binding(
                    get: { crop.zoom },
                    set: {
                        cropModified = true
                        crop.zoom = $0
                    }
                ), in: 1...5)
                    .accessibilityLabel(L10n.tr("wallpaper.zoom", default: "缩放"))
                Image(systemName: "plus.magnifyingglass")
            }
            HStack(spacing: 24) {
                Button {
                    cropModified = true
                    crop.turns = (crop.turns + (crop.flipped ? 3 : 1)) % 4
                    crop.pan = CGSize(width: -crop.pan.height, height: crop.pan.width)
                } label: {
                    Label(L10n.tr("wallpaper.rotate", default: "旋转"), systemImage: "rotate.right")
                }
                Button {
                    cropModified = true
                    crop.flipped.toggle()
                    crop.pan.width.negate()
                } label: {
                    Label(L10n.tr("wallpaper.flip", default: "翻转"), systemImage: "arrow.left.and.right.righttriangle.left.righttriangle.right")
                }
                Button {
                    cropModified = true
                    crop = WallpaperCrop()
                } label: {
                    Label(L10n.tr("wallpaper.reset", default: "还原"), systemImage: "arrow.counterclockwise")
                }
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.bordered)
            .controlSize(.large)
        }
    }

    private var effectControls: some View {
        VStack(spacing: 10) {
            sliderRow(
                title: L10n.tr("wallpaper.opacity", default: "背景可见度"),
                valueText: "\(Int((draftStyle.opacity * 100).rounded()))%",
                value: $draftStyle.opacity,
                range: WallpaperStyle.opacityRange,
                step: 0.01
            )
            sliderRow(
                title: L10n.tr("wallpaper.blur", default: "背景模糊"),
                valueText: draftStyle.blur < 0.5
                    ? L10n.tr("wallpaper.blur.off", default: "关闭")
                    : "\(Int(draftStyle.blur.rounded()))",
                value: $draftStyle.blur,
                range: WallpaperStyle.blurRange,
                step: 1
            )
            if appearance.translucent && !reduceTransparency && contrast != .increased {
                sliderRow(
                    title: L10n.tr("wallpaper.card_opacity", default: "卡片不透明度"),
                    valueText: "\(Int((draftStyle.cardOpacity * 100).rounded()))%",
                    value: $draftStyle.cardOpacity,
                    range: WallpaperStyle.cardOpacityRange,
                    step: 0.01
                )
            }
            HStack {
                Toggle(L10n.tr("wallpaper.dim_dark", default: "深色模式调暗"), isOn: $draftStyle.dimInDark)
                    .font(.subheadline)
                if !draftStyle.isDefault {
                    Button(L10n.tr("wallpaper.reset", default: "还原")) {
                        draftStyle = .default
                    }
                    .font(.footnote)
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
        }
    }

    private func sliderRow(
        title: String,
        valueText: String,
        value: Binding<Double>,
        range: ClosedRange<Double>,
        step: Double
    ) -> some View {
        VStack(spacing: 4) {
            HStack {
                Text(title).font(.caption).foregroundStyle(SemanticColors.textSecondary)
                Spacer()
                Text(valueText).font(.caption.monospacedDigit()).foregroundStyle(.primary)
            }
            Slider(value: value, in: range, step: step)
                .accessibilityLabel(title)
        }
    }

    private func applyChanges() async {
        do {
            switch target {
            case .photo(let source, let isNew):
                if isNew || cropModified {
                    try await appearance.save(source, crop: crop, aspect: aspect, style: draftStyle)
                } else {
                    appearance.style = draftStyle
                }
            case .preset(let preset):
                try appearance.selectPreset(preset, style: draftStyle)
            }
            dismiss()
        } catch {
            failed = true
        }
    }

    private func adjusted(_ image: UIImage, size: CGSize, translation: CGSize, scale: CGFloat) -> WallpaperCrop {
        var next = crop
        next.zoom = min(5, max(1, crop.zoom * scale))
        let travel = next.placement(image: image.size, frame: size).travel
        func move(_ start: CGFloat, _ delta: CGFloat, _ distance: CGFloat) -> CGFloat {
            distance > 0.01 ? min(1, max(-1, start + delta / distance)) : 0
        }
        next.pan = CGSize(width: move(crop.pan.width, translation.width, travel.width),
                          height: move(crop.pan.height, translation.height, travel.height))
        return next
    }

    @ViewBuilder
    private func preview(_ size: CGSize) -> some View {
        let blur = draftStyle.blur
        let blurScale = blur > 0 ? 1.0 + blur * 0.005 : 1.0

        ZStack {
            previewCanvas
            switch target {
            case .photo(let source, _):
                let current = gestureCrop ?? crop
                let layout = current.placement(image: source.image.size, frame: size)
                let effectiveOpacity = WorkspaceAppearance.effectiveImageOpacity(
                    style: draftStyle,
                    brightness: source.brightness,
                    isDark: previewDark,
                    reduceTransparency: reduceTransparency,
                    increasedContrast: contrast == .increased
                )
                Image(uiImage: source.image)
                    .resizable()
                    .frame(width: layout.size.width, height: layout.size.height)
                    .rotationEffect(.degrees(Double(crop.turns) * 90))
                    .scaleEffect(x: crop.flipped ? -1 : 1, y: 1)
                    .offset(layout.offset)
                    .scaleEffect(blurScale)
                    .blur(radius: blur)
                    .frame(width: size.width, height: size.height)
                    .opacity(effectiveOpacity)
                    .contentShape(Rectangle())
                    .gesture(DragGesture().simultaneously(with: MagnifyGesture())
                        .updating($gestureCrop) { value, state, _ in
                            state = adjusted(source.image, size: size,
                                             translation: value.first?.translation ?? .zero,
                                             scale: value.second?.magnification ?? 1)
                        }
                        .onEnded { value in
                            cropModified = true
                            crop = adjusted(source.image, size: size,
                                            translation: value.first?.translation ?? .zero,
                                            scale: value.second?.magnification ?? 1)
                        })
                    .accessibilityElement()
                    .accessibilityLabel(L10n.tr("wallpaper.preview", default: "拖动和缩放照片以裁剪"))
                    .accessibilityAction(named: Text(L10n.tr("wallpaper.left", default: "向左移动照片"))) {
                        cropModified = true
                        crop.pan.width = max(-1, crop.pan.width - 0.2)
                    }
                    .accessibilityAction(named: Text(L10n.tr("wallpaper.right", default: "向右移动照片"))) {
                        cropModified = true
                        crop.pan.width = min(1, crop.pan.width + 0.2)
                    }
                    .accessibilityAction(named: Text(L10n.tr("wallpaper.up", default: "向上移动照片"))) {
                        cropModified = true
                        crop.pan.height = max(-1, crop.pan.height - 0.2)
                    }
                    .accessibilityAction(named: Text(L10n.tr("wallpaper.down", default: "向下移动照片"))) {
                        cropModified = true
                        crop.pan.height = min(1, crop.pan.height + 0.2)
                    }
            case .preset(let preset):
                let effectiveOpacity = WorkspaceAppearance.effectiveImageOpacity(
                    style: draftStyle,
                    brightness: preset.estimatedBrightness,
                    isDark: previewDark,
                    reduceTransparency: reduceTransparency,
                    increasedContrast: contrast == .increased
                )
                WallpaperPresetLayer(preset: preset, isDark: previewDark)
                    .scaleEffect(blurScale)
                    .blur(radius: blur)
                    .frame(width: size.width, height: size.height)
                    .opacity(effectiveOpacity)
            }

            if showUiPreview {
                let effectiveCardOpacity = (reduceTransparency || contrast == .increased || !appearance.translucent)
                    ? 1.0
                    : draftStyle.cardOpacity
                WallpaperMockScreenOverlay(
                    isDark: previewDark,
                    cardOpacity: effectiveCardOpacity
                )
            }
        }
        .frame(width: size.width, height: size.height)
        .clipShape(.rect(cornerRadius: 20, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(.white.opacity(0.28)))
    }
}
