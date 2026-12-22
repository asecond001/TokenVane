import CoreImage
import CoreImage.CIFilterBuiltins
import SwiftUI
import UIKit

/// The shared look of a settings form: roomy rows over the workspace background.
private struct SettingsForm<Content: View>: View {
    let store: AppStore
    let destination: SettingsDestination
    @ViewBuilder let content: Content

    var body: some View {
        Form {
            Group { content }
                .listRowBackground(WorkspaceRowBackground())
                .listRowSeparatorTint(SemanticColors.hairline)
        }
        .scrollContentBackground(.hidden)
        .listColumn()
        .environment(\.defaultMinListRowHeight, 56)
        .pageBackdrop(store)
        .navigationTitle(destination.title)
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// A full-width primary button that replaces its row background.
private struct FilledRowButton: View {
    let title: String
    var icon: String?
    let action: () -> Void

    var body: some View {
        Button(action: action) { FilledButtonLabel(title: title, icon: icon, wide: true) }
            .buttonStyle(LiquidPressButtonStyle())
            .listRowInsets(EdgeInsets())
            .listRowBackground(Color.clear)
            .listRowSeparator(.hidden)
    }
}

/// The outcome of the last action on a page.
private struct StatusSection: View {
    let message: String?

    var body: some View {
        if let message {
            Section {
                Text(message)
                    .foregroundStyle(SemanticColors.textSecondary)
                    .textSelection(.enabled)
            }
        }
    }
}

private struct LabeledField<Field: View>: View {
    let title: String
    @ViewBuilder let field: Field

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title)
                .font(.footnote)
                .foregroundStyle(SemanticColors.textSecondary)
            field
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        }
        .padding(.vertical, 8)
    }
}

// MARK: - Pairing

private struct CachedQRCode {
    let uri: String
    let image: UIImage
}

struct PairingSettings: View {
    private static let ciContext = CIContext(options: [.useSoftwareRenderer: false])

    let store: AppStore
    @State private var showingScanner = false
    @State private var showingQR = false
    @State private var scanned: String?
    @State private var status: String?
    @State private var cachedQR: CachedQRCode?

    var body: some View {
        SettingsForm(store: store, destination: .pair) {
            Section {
                FilledRowButton(title: L10n.tr("settings.pair.scan_qr", default: "扫码配对"), icon: "qrcode.viewfinder") {
                    showingScanner = true
                }
                .accessibilityIdentifier("settings.scanQRButton")
            } footer: {
                Text(L10n.tr("settings.pair.hint", default: "在电脑端「偏好设置」点「配对其他设备」，再用这台设备扫码。"))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
                    .padding(.top, 8)
            }

            StatusSection(message: status)

            Section {
                Button {
                    if let paste = UIPasteboard.general.string {
                        pair(paste)
                    } else {
                        status = L10n.tr("settings.pair.clipboard_empty", default: "剪贴板为空")
                    }
                } label: {
                    Label(L10n.tr("settings.pair.paste", default: "粘贴配对链接"), systemImage: "doc.on.clipboard")
                }
                .foregroundStyle(.primary)
            }

            if let uri = store.latestPairingURI {
                Section {
                    DisclosureGroup(isExpanded: $showingQR) {
                        if let image = (cachedQR?.uri == uri ? cachedQR?.image : nil) ?? Self.qrImage(from: uri) {
                            Image(uiImage: image)
                                .interpolation(.none)
                                .resizable()
                                .scaledToFit()
                                .frame(width: 200, height: 200)
                                .padding(14)
                                .background(Color.white, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 12)
                                .accessibilityLabel(L10n.tr("settings.pair.share_qr", default: "显示配对二维码"))
                        }
                    } label: {
                        Label(L10n.tr("settings.pair.share_qr", default: "显示配对二维码"), systemImage: "qrcode")
                    }
                    Button {
                        UIPasteboard.general.string = uri
                        status = L10n.tr("settings.pair.uri_copied", default: "配对链接已复制到剪贴板")
                    } label: {
                        Label(L10n.tr("settings.pair.copy_uri", default: "复制配对链接"), systemImage: "link")
                    }
                    .foregroundStyle(.primary)
                } header: {
                    Text(L10n.tr("settings.pair.share_title", default: "配对另一台设备"))
                }
            }
        }
        .onAppear {
            store.refreshPairingURI()
            takeMessage()
            updateQRIfNeeded()
        }
        .onChange(of: store.syncConfigRevision) { store.refreshPairingURI() }
        .onChange(of: showingQR) { updateQRIfNeeded() }
        .onChange(of: store.latestPairingURI) { updateQRIfNeeded() }
        .onChange(of: store.pairingStatusMessage) { takeMessage() }
        .sheet(isPresented: $showingScanner, onDismiss: {
            if let raw = scanned {
                scanned = nil
                pair(raw)
            }
        }) {
            QRScannerSheet { scanned = $0 }
        }
    }

    private func pair(_ raw: String) {
        // Results and errors arrive through `pairingStatusMessage`.
        Task { await store.importPairing(raw: raw) }
    }

    private func takeMessage() {
        guard let message = store.pairingStatusMessage else { return }
        status = message
        store.pairingStatusMessage = nil
    }

    private func updateQRIfNeeded() {
        guard showingQR, let uri = store.latestPairingURI else { return }
        guard cachedQR?.uri != uri else { return }
        if let image = Self.qrImage(from: uri) {
            cachedQR = CachedQRCode(uri: uri, image: image)
        }
    }

    private static func qrImage(from text: String) -> UIImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }
        let scaled = output.transformed(by: CGAffineTransform(scaleX: 8, y: 8))
        guard let image = ciContext.createCGImage(scaled, from: scaled.extent) else { return nil }
        return UIImage(cgImage: image)
    }
}

/// Checks that a sync service answers, without saving anything or sending the token.
private struct TestConnectionRow: View {
    let store: AppStore
    let url: String
    @State private var testing: Task<Void, Never>?
    @State private var result: (text: String, failed: Bool)?

    var body: some View {
        Button(action: test) {
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    TextLinkLabel(title: L10n.tr("settings.diag.test_health", default: "测试连接"))
                    Spacer()
                    if testing != nil { ProgressView() }
                }
                if let result {
                    Text(result.text)
                        .font(.footnote)
                        .foregroundStyle(result.failed ? SemanticColors.textDanger : SemanticColors.textSecondary)
                        .accessibilityIdentifier("settings.testConnection.result")
                }
            }
        }
        .disabled(testing != nil || url.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        .accessibilityIdentifier("settings.testConnection")
        .onChange(of: url) {
            // The answer was about the previous address.
            testing?.cancel()
            testing = nil
            result = nil
        }
    }

    private func test() {
        result = nil
        testing = Task {
            let outcome = await store.testWorkerHealth(url: url)
            guard !Task.isCancelled else { return }
            testing = nil
            switch outcome {
            case .success:
                result = (L10n.tr("settings.diag.health_reachable", default: "能连到同步服务。访问令牌会在同步时验证。"), false)
            case .failure(let error):
                result = (L10n.trFormat("settings.diag.health_fail", default: "连接失败：%@", error.localizedDescription), true)
            }
        }
    }
}

// MARK: - Sync service

private enum SyncSetupMode: String, CaseIterable, Identifiable {
    case connectExisting
    case provisionNew

    var id: String { rawValue }

    var label: String {
        switch self {
        case .connectExisting: return L10n.tr("settings.sync.mode.connect", default: "连接已有服务")
        case .provisionNew: return L10n.tr("settings.sync.mode.provision", default: "一键部署")
        }
    }
}

struct SyncSettings: View {
    let store: AppStore
    @State private var mode = SyncSetupMode.connectExisting
    @State private var enabled = false
    @State private var workerURL = ""
    @State private var token = ""
    @State private var encrypted = false
    @State private var passphrase = ""
    @State private var hydratedRevision: Int?
    @State private var status: String?

    @State private var cfToken = ""
    @State private var cfAccountId = ""
    @State private var workerName = "tokenvane-sync-worker"
    @State private var provisionEncrypted = true
    @State private var provisionPassphrase = ""
    @State private var provisionToken = ""
    @State private var provisionedURL: String?

    var body: some View {
        SettingsForm(store: store, destination: .sync) {
            Section {
                Picker(L10n.tr("settings.sync.mode_picker", default: "配置方式"), selection: $mode) {
                    ForEach(SyncSetupMode.allCases) { Text($0.label).tag($0) }
                }
                .pickerStyle(.segmented)
                .listRowInsets(EdgeInsets())
                .listRowBackground(Color.clear)
            }

            StatusSection(message: status)

            if mode == .connectExisting {
                connectSections
            } else {
                provisionSections
            }
        }
        .onAppear {
            hydrate()
            if cfToken.isEmpty { cfToken = store.loadSecretMasked(account: .cloudflareApiToken) }
        }
        .onChange(of: store.bootstrap) { hydrate() }
        .onChange(of: store.syncConfigRevision) { hydrate() }
    }

    @ViewBuilder
    private var connectSections: some View {
        Section {
            Toggle(L10n.tr("settings.sync.enable", default: "启用云同步"), isOn: $enabled)
            LabeledField(title: L10n.tr("settings.sync.worker_url", default: "服务地址")) {
                TextField("https://tokenvane-sync.workers.dev", text: $workerURL)
                    .keyboardType(.URL)
                    .accessibilityIdentifier("settings.workerURLField")
            }
            LabeledField(title: L10n.tr("settings.sync.token", default: "访问令牌")) {
                SecureField(L10n.tr("settings.sync.token_placeholder", default: "输入访问令牌"), text: $token)
            }
            TestConnectionRow(store: store, url: workerURL)
        }
        Section {
            Toggle(L10n.tr("settings.sync.e2ee_enable", default: "端到端加密（E2EE）"), isOn: $encrypted)
            if encrypted {
                LabeledField(title: L10n.tr("settings.sync.e2ee_passphrase", default: "加密口令")) {
                    SecureField(L10n.tr("settings.sync.e2ee_placeholder", default: "输入解密口令"), text: $passphrase)
                }
            }
        }
        Section {
            FilledRowButton(title: L10n.tr("settings.sync.save", default: "保存并连接"), action: save)
        }
    }

    @ViewBuilder
    private var provisionSections: some View {
        Section {
            LabeledField(title: L10n.tr("provision.cf_token", default: "Cloudflare API Token（Workers Scripts:Edit）")) {
                SecureField(L10n.tr("provision.cf_token_placeholder", default: "输入 Cloudflare API 令牌（存 Keychain）"), text: $cfToken)
            }
            LabeledField(title: L10n.tr("provision.worker_name", default: "Worker 名称")) {
                TextField("tokenvane-sync-worker", text: $workerName)
            }
            LabeledField(title: L10n.tr("provision.account_id", default: "Account ID（可选）")) {
                TextField(L10n.tr("provision.account_id_placeholder", default: "留空自动识别第一个账户"), text: $cfAccountId)
            }
            LabeledField(title: L10n.tr("provision.bearer", default: "Sync Token（可选）")) {
                SecureField(L10n.tr("provision.bearer_placeholder", default: "留空自动生成随机密钥"), text: $provisionToken)
            }
        } footer: {
            Text(L10n.tr("provision.desc", default: "输入 Cloudflare API Token 即可在手机端一键部署云同步服务。"))
                .font(.footnote)
                .foregroundStyle(SemanticColors.textSecondary)
        }
        Section {
            Toggle(L10n.tr("provision.e2ee", default: "启用端到端加密（E2EE）"), isOn: $provisionEncrypted)
            if provisionEncrypted {
                LabeledField(title: L10n.tr("provision.passphrase", default: "加密口令（可选）")) {
                    SecureField(L10n.tr("provision.passphrase_placeholder", default: "留空自动生成"), text: $provisionPassphrase)
                }
            }
        }
        if store.isProvisioning || store.provisionStep != nil {
            Section { progress }
        }
        if provisionedURL != nil {
            Section {
                NavigationLink(value: SettingsDestination.pair) {
                    Label(L10n.tr("settings.pair.share_title", default: "配对另一台设备"), systemImage: "qrcode")
                }
            }
        }
        Section {
            FilledRowButton(
                title: store.isProvisioning
                    ? L10n.tr("provision.running", default: "正在部署…")
                    : L10n.tr("provision.submit", default: "一键部署并连接"),
                action: provision
            )
            .disabled(store.isProvisioning)
        }
    }

    private var progress: some View {
        let steps = CloudSyncProvisionStep.allCases
        let current = store.provisionStep.flatMap { steps.firstIndex(of: $0) } ?? -1
        let done = !store.isProvisioning && provisionedURL != nil
        return VStack(alignment: .leading, spacing: 14) {
            ForEach(Array(steps.enumerated()), id: \.element) { index, step in
                HStack(spacing: 12) {
                    Group {
                        if done || index < current {
                            Image(systemName: "checkmark.circle.fill").foregroundStyle(SemanticColors.statusLive)
                        } else if store.isProvisioning && index == current {
                            ProgressView().controlSize(.small)
                        } else {
                            Image(systemName: "circle").foregroundStyle(.tertiary)
                        }
                    }
                    .frame(width: 24)
                    Text(step.label)
                        .foregroundStyle(done || index <= current ? Color.primary : SemanticColors.textSecondary)
                }
            }
        }
        .padding(.vertical, 10)
    }

    private func save() {
        Task {
            let ok = await store.saveSyncSettings(
                enabled: enabled,
                workerURL: workerURL,
                bearerToken: token,
                e2eeEnabled: encrypted,
                e2eePassphrase: passphrase
            )
            status = ok
                ? L10n.tr("settings.sync.saved", default: "配置已保存")
                : (store.lastErrorMessage ?? L10n.tr("pairing.status.save_failed", default: "保存失败"))
        }
    }

    private func provision() {
        Task {
            if let outcome = await store.provisionWorker(
                workerName: workerName,
                cfApiToken: cfToken,
                cfAccountId: cfAccountId,
                bearerToken: provisionToken,
                e2eeEnabled: provisionEncrypted,
                e2eePassphrase: provisionPassphrase
            ) {
                provisionedURL = outcome.workerURL
                status = L10n.trFormat("provision.done", default: "部署并连接成功: %@", outcome.workerURL)
            } else {
                status = store.lastErrorMessage ?? L10n.tr("provision.failed", default: "部署失败")
            }
        }
    }

    /// Fills the form from the saved settings, but never over something being typed.
    private func hydrate() {
        guard let config = store.bootstrap?.syncConfig, hydratedRevision != store.syncConfigRevision else { return }
        hydratedRevision = store.syncConfigRevision
        enabled = config.enabled
        workerURL = config.workerUrl ?? ""
        encrypted = config.e2eeEnabled
        token = store.loadSecretMasked(account: .syncBearerToken)
        passphrase = store.loadSecretMasked(account: .e2eePassphrase)
    }
}

// MARK: - Appearance

struct AppearanceSettings: View {
    let store: AppStore

    var body: some View {
        SettingsForm(store: store, destination: .appearance) {
            Section {
                Picker(L10n.tr("settings.prefs.theme", default: "外观"), selection: Binding(
                    get: { store.bootstrap?.preferences.theme ?? "system" },
                    set: { next in Task { await store.applyPreferencesPatch(MobilePreferencesPatchDTO(theme: next)) } }
                )) {
                    Text(L10n.tr("settings.prefs.theme.system", default: "系统")).tag("system")
                    Text(L10n.tr("settings.prefs.theme.light", default: "浅色")).tag("light")
                    Text(L10n.tr("settings.prefs.theme.dark", default: "深色")).tag("dark")
                }
                .pickerStyle(.segmented)
                .listRowInsets(EdgeInsets())
                .listRowBackground(Color.clear)
            }

            Section(L10n.tr("settings.theme_color.title", default: "主题色")) {
                LazyVGrid(columns: Array(repeating: GridItem(.flexible()), count: 4), spacing: 12) {
                    ForEach(ThemeColorCodec.presets) { swatch($0) }
                }
                .padding(.vertical, 12)
                .sensoryFeedback(.selection, trigger: store.themeAccentHex)

                ColorPicker(
                    L10n.tr("settings.theme_color.custom", default: "自定义颜色"),
                    selection: Binding(get: { store.themeAccentColor }, set: { store.setThemeAccentColor($0) }),
                    supportsOpacity: false
                )
                .accessibilityIdentifier("settings.themeColorPicker")
            }

            Section(L10n.tr("settings.background", default: "背景")) {
                WallpaperSettings(appearance: store.appearance)
            }
        }
    }

    private func swatch(_ preset: ThemeAccentPreset) -> some View {
        let selected = store.themeAccentHex == preset.hex
        return Button {
            withAnimation(.snappy(duration: 0.24)) { store.setThemeAccentHex(preset.hex) }
        } label: {
            Circle()
                .fill(ThemeColorCodec.color(fromHex: preset.hex))
                .frame(width: 38, height: 38)
                .overlay {
                    if selected { Circle().strokeBorder(.primary, lineWidth: 2.5).padding(-5) }
                }
                .frame(maxWidth: .infinity, minHeight: 52)
                .contentShape(Rectangle())
        }
        .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.9))
        .accessibilityLabel(L10n.tr(preset.titleKey, default: preset.defaultTitle))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

// MARK: - Notifications

struct NotificationSettings: View {
    @Environment(\.openURL) private var openURL
    @Bindable var store: AppStore
    @State private var testResult: String?

    var body: some View {
        SettingsForm(store: store, destination: .notifications) {
            Section {
                Toggle(L10n.tr("settings.prefs.reset_notifications", default: "配额重置通知"), isOn: $store.resetNotificationsEnabled)
            } footer: {
                Text(L10n.tr("settings.notifications.hint", default: "订阅余量重置时提醒你。"))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            }

            if store.resetNotificationsEnabled {
                Section { permissionRows }
                Section { backgroundRows }
            }
        }
        .task { await store.refreshNotificationStatus() }
    }

    @ViewBuilder
    private var permissionRows: some View {
        let status = store.notificationStatus
        switch status.permission {
        case .denied:
            Text(L10n.tr("settings.notifications.permission_denied", default: "系统权限待开启"))
                .foregroundStyle(SemanticColors.textWarning)
            systemSettingsButton
        case .notDetermined:
            Text(L10n.tr("settings.notifications.permission_pending", default: "待授权系统通知"))
            Button {
                Task { _ = await store.requestNotificationPermissionAndReconcile() }
            } label: {
                TextLinkLabel(title: L10n.tr("settings.notifications.authorize", default: "立即授权"))
            }
        case .authorized:
            LabeledContent(
                L10n.tr("settings.notifications.next", default: "下次提醒"),
                value: status.nextFireAtMs.map { TokenVaneFormatters.formatBucketTimestamp($0, isDateOnly: false) }
                    ?? L10n.tr("settings.notifications.waiting", default: "等待配额重置")
            )
            Button {
                Task {
                    testResult = await store.sendTestResetNotification()
                        ? L10n.tr("settings.notifications.test_sent", default: "测试通知已发送")
                        : L10n.tr("settings.notifications.test_denied", default: "请先在系统设置开启通知权限")
                }
            } label: {
                TextLinkLabel(title: L10n.tr("settings.notifications.test", default: "发送测试通知"))
            }
            .accessibilityIdentifier("settings.testNotificationButton")
            if let testResult {
                Text(testResult).foregroundStyle(SemanticColors.textSecondary)
            }
        }
    }

    /// A desktop can start a new quota window while the phone is asleep; only a background sync lets the
    /// phone learn its reset time, so show whether that is working.
    @ViewBuilder
    private var backgroundRows: some View {
        if store.isBackgroundRefreshAvailable {
            LabeledContent(
                L10n.tr("settings.notifications.background_sync", default: "上次后台同步"),
                value: store.lastBackgroundSyncAtMs.map { TokenVaneFormatters.formatRelativeSync(atMs: $0) }
                    ?? L10n.tr("settings.notifications.background_sync_none", default: "暂无")
            )
        } else {
            Text(L10n.tr("settings.notifications.background_refresh_off", default: "后台 App 刷新已关闭，提醒可能延迟"))
                .foregroundStyle(SemanticColors.textWarning)
            systemSettingsButton
        }
    }

    @ViewBuilder
    private var systemSettingsButton: some View {
        if let url = URL(string: UIApplication.openSettingsURLString) {
            Button { openURL(url) } label: {
                TextLinkLabel(title: L10n.tr("live_activity.open_settings", default: "打开系统设置"))
            }
        }
    }
}

// MARK: - Currency and catalogs

struct CurrencySettings: View {
    let store: AppStore
    @State private var manualRate = ""
    @State private var status: String?

    var body: some View {
        let automatic = store.bootstrap?.preferences.exchangeRateAuto ?? true
        SettingsForm(store: store, destination: .currency) {
            Section {
                Picker(L10n.tr("settings.prefs.currency", default: "币种"), selection: Binding(
                    get: { store.currency },
                    set: { next in Task { await store.applyPreferencesPatch(MobilePreferencesPatchDTO(currency: next)) } }
                )) {
                    Text("USD ($)").tag("USD")
                    Text("CNY (¥)").tag("CNY")
                }
                .pickerStyle(.segmented)
                .listRowInsets(EdgeInsets())
                .listRowBackground(Color.clear)
            }

            StatusSection(message: status)

            Section(L10n.tr("settings.prefs.rate_section", default: "汇率")) {
                Toggle(L10n.tr("settings.prefs.auto_rate", default: "自动更新汇率"), isOn: Binding(
                    get: { automatic },
                    set: { next in
                        Task {
                            await store.setAutoExchangeRate(next)
                            manualRate = store.manualRateDraft
                        }
                    }
                ))
                if automatic {
                    LabeledContent(L10n.tr("settings.prefs.rate_label", default: "USD → CNY"), value: store.usdToCnyRate)
                        .monospacedDigit()
                    Button(action: fetchRate) {
                        TextLinkLabel(title: L10n.tr("settings.prefs.rate_fetch", default: "更新汇率"))
                    }
                } else {
                    LabeledContent(L10n.tr("settings.prefs.rate_label", default: "USD → CNY")) {
                        TextField("7.25", text: $manualRate)
                            .keyboardType(.decimalPad)
                            .multilineTextAlignment(.trailing)
                            .monospacedDigit()
                    }
                    Button(action: applyRate) {
                        TextLinkLabel(title: L10n.tr("settings.prefs.rate_apply", default: "应用"))
                    }
                }
            }

            Section(L10n.tr("settings.catalogs.title", default: "单价与订阅目录")) {
                Toggle(L10n.tr("settings.prefs.auto_catalogs", default: "自动更新目录"), isOn: Binding(
                    get: { store.bootstrap?.preferences.autoSyncPricing ?? true },
                    set: { next in Task { await store.applyPreferencesPatch(MobilePreferencesPatchDTO(autoSyncPricing: next)) } }
                ))
                Button(action: updateCatalogs) {
                    HStack {
                        TextLinkLabel(title: L10n.tr("settings.catalogs.sync_now", default: "立即更新汇率与目录"))
                        Spacer()
                        if store.isSyncingCatalogs { ProgressView() }
                    }
                }
                .disabled(store.isSyncingCatalogs)
            }
        }
        .onAppear { manualRate = store.manualRateDraft }
    }

    private func fetchRate() {
        Task {
            if let rate = await store.syncExchangeRateNow() {
                status = L10n.trFormat("settings.prefs.rate_updated", default: "汇率已更新: %@", String(format: "%.4f", rate))
            } else {
                status = L10n.tr("settings.prefs.rate_failed", default: "汇率获取异常")
            }
        }
    }

    private func applyRate() {
        Task {
            if await store.applyManualExchangeRate(manualRate) {
                manualRate = store.manualRateDraft
                status = L10n.trFormat("settings.prefs.rate_updated", default: "汇率已更新: %@", manualRate)
            } else {
                status = L10n.tr("settings.prefs.rate_invalid", default: "请输入 0.1 ~ 100 之间的有效汇率")
            }
        }
    }

    private func updateCatalogs() {
        Task {
            guard let summary = await store.syncAllCatalogsNow() else { return }
            if summary.pricingCount == nil && summary.subscriptionCount == nil {
                status = L10n.tr("settings.catalogs.failed", default: "目录没有更新成功，请检查网络后再试")
            } else if summary.pricingCount == nil || summary.subscriptionCount == nil {
                status = L10n.tr("settings.catalogs.partial", default: "只更新了部分目录，请稍后再试")
            } else {
                status = L10n.trFormat(
                    "settings.catalogs.updated",
                    default: "目录更新完成：单价 %lld 条 · 订阅 %lld 条",
                    Int64(summary.pricingCount ?? 0),
                    Int64(summary.subscriptionCount ?? 0)
                )
            }
        }
    }
}

// MARK: - Diagnostics

struct DiagnosticsSettings: View {
    let store: AppStore
    @State private var status: String?
    @State private var confirmingReset = false

    var body: some View {
        let config = store.bootstrap?.syncConfig
        SettingsForm(store: store, destination: .diagnostics) {
            Section {
                LabeledContent(L10n.tr("settings.diag.version", default: "版本"), value: AppVersion.full)
                LabeledContent(
                    L10n.tr("settings.diag.devices", default: "已同步设备"),
                    value: L10n.trFormat("overview.devices.count", default: "%lld 台", Int64(store.bootstrap?.syncedDevices.count ?? 0))
                )
                LabeledContent(L10n.tr("settings.diag.last_sync", default: "最近同步"),
                               value: store.dataAsOf ?? L10n.tr("settings.diag.never", default: "从未同步"))
            }

            if let error = store.coreInitError ?? store.lastErrorMessage ?? config?.lastSyncError {
                Section(L10n.tr("settings.diag.last_error", default: "最近的错误")) {
                    Text(error)
                        .foregroundStyle(SemanticColors.textDanger)
                        .textSelection(.enabled)
                }
            }

            StatusSection(message: status)

            Section {
                TestConnectionRow(store: store, url: config?.workerUrl ?? "")
                Button(role: .destructive) { confirmingReset = true } label: {
                    Text(L10n.tr("settings.sync.reset_button", default: "重置同步缓存"))
                        .foregroundStyle(SemanticColors.textDanger)
                }
            }
        }
        .alert(L10n.tr("settings.sync.reset_title", default: "确认重置本地缓存？"), isPresented: $confirmingReset) {
            Button(L10n.tr("pairing.alert.cancel", default: "取消"), role: .cancel) {}
            Button(L10n.tr("settings.sync.reset_confirm", default: "清空并重新同步"), role: .destructive) {
                Task {
                    status = await store.resetSyncCache()
                        ? L10n.tr("settings.sync.reset_done", default: "已重置本地缓存")
                        : L10n.tr("settings.sync.reset_failed", default: "重置失败，本地缓存没有改动")
                }
            }
        } message: {
            Text(L10n.tr("settings.sync.reset_message", default: "将清除本地同步记录并重新获取数据。"))
        }
    }
}
