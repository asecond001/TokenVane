import CoreImage
import CoreImage.CIFilterBuiltins
import SwiftUI
import UIKit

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

enum SettingsDestination: CaseIterable, Hashable {
    case pair, sync, diagnostics, currency, appearance

    var title: String {
        switch self {
        case .pair: L10n.tr("settings.pair.title", default: "快捷配对")
        case .sync: L10n.tr("settings.sync.section_title", default: "云同步配置")
        case .diagnostics: L10n.tr("settings.diag.title", default: "同步状态")
        case .currency: L10n.tr("settings.prefs.title", default: "货币与目录")
        case .appearance: L10n.tr("settings.appearance.title", default: "外观与通知")
        }
    }

    var icon: String {
        switch self {
        case .pair: "qrcode.viewfinder"
        case .sync: "icloud"
        case .diagnostics: "waveform.path.ecg"
        case .currency: "dollarsign.circle"
        case .appearance: "paintpalette"
        }
    }
}

public struct SettingsView: View {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Binding private var destination: SettingsDestination?
    @Environment(\.openURL) private var openURL
    @Bindable var store: AppStore

    @State private var setupMode: SyncSetupMode = .connectExisting
    @State private var syncEnabled = false
    @State private var workerURL = ""
    @State private var bearerToken = ""
    @State private var e2eeEnabled = false
    @State private var e2eePassphrase = ""

    // Cloudflare Provisioning inputs
    @State private var cfApiToken = ""
    @State private var cfAccountId = ""
    @State private var workerName = "tokenvane-sync-worker"
    @State private var provisionE2ee = true
    @State private var provisionPassphrase = ""
    @State private var provisionBearer = ""
    @State private var completedProvisionURL: String?

    // Preferences & Workspace inputs
    @State private var manualExchangeRate = "7.25"
    @State private var autoExchangeRate = true
    @State private var autoSyncPricing = true
    @State private var selectedTheme = "system"
    @State private var resetNotifications = true

    @State private var showingPairingQR = false
    @State private var showingQRScanner = false
    @State private var showingResetAlert = false
    @State private var statusBanner: String?
    @State private var testNotificationFeedback: String?
    @State private var testNotificationFeedbackIsError = false
    @State private var testNotificationFeedbackToken = 0
    @State private var didHydratePreferences = false
    @State private var hydratedSyncRevision: Int?
    @State private var scannedPairingRaw: String?

    init(store: AppStore, destination: Binding<SettingsDestination?> = .constant(nil)) {
        self._destination = destination
        self.store = store
    }

    public var body: some View {
        ScrollViewReader { proxy in
            List {
                pairingActionsSection.id(SettingsDestination.pair)
                syncConfigurationSection.id(SettingsDestination.sync)
                diagnosticsSection.id(SettingsDestination.diagnostics)
                currencyAndCatalogsSection.id(SettingsDestination.currency)
                appearanceAndBackdropSection.id(SettingsDestination.appearance)
            }
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .listRowSeparatorTint(SemanticColors.hairline)
            .onChange(of: destination) { _, target in
                guard let target else { return }
                withAnimation(reduceMotion ? nil : .easeInOut(duration: 0.32)) {
                    proxy.scrollTo(target, anchor: .top)
                }
                destination = nil
            }
        }
        .background(Color.clear)
        .onAppear {
            hydrateFromStore()
            resetNotifications = store.resetNotificationsEnabled
            Task { await store.refreshNotificationStatus() }
            if let message = store.pairingStatusMessage {
                statusBanner = message
                store.pairingStatusMessage = nil
            }
        }
        .onChange(of: store.bootstrap) { _, _ in
            hydrateFromStore()
        }
        .onChange(of: store.syncConfigRevision) { _, _ in
            hydrateFromStore()
        }
        .onChange(of: store.pairingStatusMessage) { _, message in
            if let message {
                statusBanner = message
                store.pairingStatusMessage = nil
            }
        }
        .task(id: testNotificationFeedbackToken) {
            let capturedToken = testNotificationFeedbackToken
            guard capturedToken > 0 else { return }
            try? await Task.sleep(for: .seconds(3.5))
            if testNotificationFeedbackToken == capturedToken {
                withAnimation(.easeOut(duration: 0.2)) {
                    testNotificationFeedback = nil
                }
            }
        }
        .sheet(isPresented: $showingQRScanner, onDismiss: {
            if let raw = scannedPairingRaw {
                scannedPairingRaw = nil
                handlePairingRaw(raw)
            }
        }) {
            QRScannerSheet { raw in
                scannedPairingRaw = raw
            }
        }
        .alert(L10n.tr("settings.sync.reset_title", default: "确认重置本地缓存？"), isPresented: $showingResetAlert) {
            Button(L10n.tr("pairing.alert.cancel", default: "取消"), role: .cancel) {}
            Button(L10n.tr("settings.sync.reset_confirm", default: "清空并重新同步"), role: .destructive) {
                Task {
                    await store.resetSyncCache()
                    statusBanner = L10n.tr("settings.sync.reset_done", default: "已重置本地缓存")
                }
            }
        } message: {
            Text(L10n.tr("settings.sync.reset_message", default: "将清除本地同步记录并重新获取数据。"))
        }
    }

    private var pairingActionsSection: some View {
        Section {
            HStack(spacing: 10) {
                Button {
                    showingQRScanner = true
                } label: {
                    Label(L10n.tr("settings.pair.scan_qr", default: "扫码配对"), systemImage: "qrcode.viewfinder")
                        .font(.caption.weight(.semibold))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(store.themeAccentForeground)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(store.themeAccentColor, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                .accessibilityIdentifier("settings.scanQRButton")

                Button {
                    if let paste = UIPasteboard.general.string {
                        handlePairingRaw(paste)
                    } else {
                        statusBanner = L10n.tr("settings.pair.clipboard_empty", default: "剪贴板为空")
                    }
                } label: {
                    Label(L10n.tr("settings.pair.paste", default: "粘贴配对链接"), systemImage: "doc.on.clipboard")
                        .font(.caption.weight(.semibold))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.primary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .liquidGlassControl(in: RoundedRectangle(cornerRadius: 10, style: .continuous), interactive: true)
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
            }
            .padding(.vertical, 2)

            if let pairingURI = store.latestPairingURI {
                DisclosureGroup(isExpanded: $showingPairingQR) {
                    VStack(spacing: 10) {
                        if let qrImage = Self.generateQRImage(from: pairingURI) {
                            Image(uiImage: qrImage)
                                .interpolation(.none)
                                .resizable()
                                .scaledToFit()
                                .frame(width: 170, height: 170)
                                .padding(10)
                                .background(Color.white, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }

                        Button {
                            UIPasteboard.general.string = pairingURI
                            statusBanner = L10n.tr("settings.pair.uri_copied", default: "配对链接已复制到剪贴板")
                        } label: {
                            Label(L10n.tr("settings.pair.copy_uri", default: "复制配对链接"), systemImage: "link")
                                .font(.caption.weight(.medium))
                                .foregroundStyle(.primary)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 8)
                                .liquidGlassControl(in: RoundedRectangle(cornerRadius: 10, style: .continuous), interactive: true)
                        }
                        .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                    }
                    .padding(.vertical, 6)
                } label: {
                    Label(L10n.tr("settings.pair.share_qr", default: "显示配对二维码"), systemImage: "qrcode")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.secondary)
                }
            }

            if let statusBanner {
                Text(statusBanner)
                    .font(.caption)
                    .foregroundStyle(.tint)
            }
        } header: {
            Text(L10n.tr("settings.pair.title", default: "快捷配对"))
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
        }
        .listRowBackground(WorkspaceRowBackground())
    }

    private var syncConfigurationSection: some View {
        Section {
            Picker(L10n.tr("settings.sync.mode_picker", default: "配置方式"), selection: $setupMode) {
                ForEach(SyncSetupMode.allCases) { mode in
                    Text(mode.label).tag(mode)
                }
            }
            .pickerStyle(.segmented)
            .padding(.vertical, 2)

            if setupMode == .connectExisting {
                connectExistingWorkerRows
            } else {
                provisionCloudflareWorkerRows
            }
        } header: {
            Text(L10n.tr("settings.sync.section_title", default: "云同步配置"))
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
        }
        .listRowBackground(WorkspaceRowBackground())
    }

    @ViewBuilder
    private var connectExistingWorkerRows: some View {
        Toggle(L10n.tr("settings.sync.enable", default: "启用云同步"), isOn: $syncEnabled)
            .font(.subheadline.weight(.medium))

        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("settings.sync.worker_url", default: "服务地址"))
                .font(.caption2)
                .foregroundStyle(.secondary)
            TextField("https://tokenvane-sync.workers.dev", text: $workerURL)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .keyboardType(.URL)
                .font(.subheadline.monospaced())
                .tracking(VaneTypography.Tracking.compact)
                .accessibilityIdentifier("settings.workerURLField")
        }
        .padding(.vertical, 2)

        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("settings.sync.token", default: "访问令牌"))
                .font(.caption2)
                .foregroundStyle(.secondary)
            SecureField(L10n.tr("settings.sync.token_placeholder", default: "输入访问令牌"), text: $bearerToken)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .font(.subheadline.monospaced())
                .tracking(VaneTypography.Tracking.compact)
        }
        .padding(.vertical, 2)

        Toggle(L10n.tr("settings.sync.e2ee_enable", default: "端到端加密（E2EE）"), isOn: $e2eeEnabled)
            .font(.subheadline.weight(.medium))

        if e2eeEnabled {
            VStack(alignment: .leading, spacing: 4) {
                Text(L10n.tr("settings.sync.e2ee_passphrase", default: "加密口令"))
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                SecureField(L10n.tr("settings.sync.e2ee_placeholder", default: "输入解密口令"), text: $e2eePassphrase)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .font(.subheadline.monospaced())
                    .tracking(VaneTypography.Tracking.compact)
            }
            .padding(.vertical, 2)
        }

        Button {
            Task {
                let ok = await store.saveSyncSettings(
                    enabled: syncEnabled,
                    workerURL: workerURL,
                    bearerToken: bearerToken,
                    e2eeEnabled: e2eeEnabled,
                    e2eePassphrase: e2eePassphrase
                )
                statusBanner = ok
                    ? L10n.tr("settings.sync.saved", default: "配置已保存")
                    : (store.lastErrorMessage ?? L10n.tr("pairing.status.save_failed", default: "保存失败"))
            }
        } label: {
            Text(L10n.tr("settings.sync.save", default: "保存并连接"))
                .font(.subheadline.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(store.themeAccentForeground)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 11)
                .background(store.themeAccentColor, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.97))
        .padding(.vertical, 4)
    }

    @ViewBuilder
    private var provisionCloudflareWorkerRows: some View {
        Text(L10n.tr("provision.desc", default: "输入 Cloudflare API Token 即可在手机端一键部署云同步服务。"))
            .font(.caption)
            .foregroundStyle(.secondary)

        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("provision.cf_token", default: "Cloudflare API Token（Workers Scripts:Edit）"))
                .font(.caption2)
                .foregroundStyle(.secondary)
            SecureField(L10n.tr("provision.cf_token_placeholder", default: "输入 Cloudflare API 令牌（存 Keychain）"), text: $cfApiToken)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .font(.subheadline.monospaced())
        }
        .padding(.vertical, 2)

        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("provision.worker_name", default: "Worker 名称"))
                .font(.caption2)
                .foregroundStyle(.secondary)
            TextField("tokenvane-sync-worker", text: $workerName)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .font(.subheadline.monospaced())
        }
        .padding(.vertical, 2)

        VStack(alignment: .leading, spacing: 4) {
            Text(L10n.tr("provision.account_id", default: "Account ID（可选）"))
                .font(.caption2)
                .foregroundStyle(.secondary)
            TextField(L10n.tr("provision.account_id_placeholder", default: "留空自动识别第一个账户"), text: $cfAccountId)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .font(.subheadline.monospaced())
        }
        .padding(.vertical, 2)

        Toggle(L10n.tr("provision.e2ee", default: "启用端到端加密（E2EE）"), isOn: $provisionE2ee)
            .font(.subheadline.weight(.medium))

        if provisionE2ee {
            SecureField(L10n.tr("provision.passphrase_placeholder", default: "E2EE 口令（留空自动生成）"), text: $provisionPassphrase)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .font(.subheadline.monospaced())
        }

        SecureField(L10n.tr("provision.bearer_placeholder", default: "Sync Token（留空自动生成随机密钥）"), text: $provisionBearer)
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .font(.subheadline.monospaced())

        if store.isProvisioning || store.provisionStep != nil {
            provisionProgressCard
        }

        Button {
            Task {
                if let outcome = await store.provisionWorker(
                    workerName: workerName,
                    cfApiToken: cfApiToken,
                    cfAccountId: cfAccountId,
                    bearerToken: provisionBearer,
                    e2eeEnabled: provisionE2ee,
                    e2eePassphrase: provisionPassphrase
                ) {
                    completedProvisionURL = outcome.workerURL
                    showingPairingQR = true
                    statusBanner = L10n.trFormat("provision.done", default: "部署并连接成功: %@", outcome.workerURL)
                } else {
                    statusBanner = store.lastErrorMessage ?? L10n.tr("provision.failed", default: "部署失败")
                }
            }
        } label: {
            HStack(spacing: 8) {
                if store.isProvisioning {
                    ProgressView()
                        .tint(store.themeAccentForeground)
                        .controlSize(.small)
                }
                Text(
                    store.isProvisioning
                        ? L10n.tr("provision.running", default: "正在部署...")
                        : L10n.tr("provision.submit", default: "一键部署并连接")
                )
                .font(.subheadline.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
            }
            .foregroundStyle(store.themeAccentForeground)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 11)
            .background(store.themeAccentColor, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .buttonStyle(.plain)
        .disabled(store.isProvisioning)
        .padding(.vertical, 4)
    }

    private var provisionProgressCard: some View {
        let steps = CloudSyncProvisionStep.allCases
        let currentIndex = store.provisionStep.flatMap { steps.firstIndex(of: $0) } ?? -1
        let allDone = (!store.isProvisioning && completedProvisionURL != nil)

        return VStack(alignment: .leading, spacing: 6) {
            ForEach(Array(steps.enumerated()), id: \.element) { idx, step in
                HStack(spacing: 8) {
                    if allDone || idx < currentIndex {
                        Image(systemName: "checkmark.circle.fill")
                            .font(.caption)
                            .foregroundStyle(SemanticColors.statusLive)
                    } else if store.isProvisioning && idx == currentIndex {
                        ProgressView()
                            .controlSize(.mini)
                    } else {
                        Circle()
                            .strokeBorder(SemanticColors.hairline, lineWidth: 1)
                            .frame(width: 12, height: 12)
                    }
                    Text(step.label)
                        .font(.caption)
                        .foregroundStyle(idx <= currentIndex || allDone ? .primary : .secondary)
                }
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(SemanticColors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    private var diagnosticsSection: some View {
        let cfg = store.bootstrap?.syncConfig
        let syncedCount = store.bootstrap?.syncedDevices.count ?? 0

        return Section {
            diagnosticRow(
                title: L10n.tr("settings.diag.devices", default: "已同步设备"),
                value: L10n.trFormat("overview.devices.count", default: "%lld 台", Int64(syncedCount))
            )
            diagnosticRow(
                title: L10n.tr("settings.diag.last_sync", default: "最近同步"),
                value: TokenVaneFormatters.formatRelativeSync(atMs: cfg?.lastSyncAtMs)
            )
            diagnosticRow(
                title: L10n.tr("settings.diag.version", default: "客户端版本"),
                value: appVersionLabel
            )

            if let err = store.lastErrorMessage ?? cfg?.lastSyncError {
                Text(err)
                    .font(.caption)
                    .foregroundStyle(SemanticColors.statusDanger)
            }

            HStack(spacing: 10) {
                Button {
                    Task {
                        let res = await store.testWorkerHealth(url: workerURL, token: bearerToken)
                        switch res {
                        case .success(let txt):
                            statusBanner = L10n.trFormat("settings.diag.health_ok", default: "连接正常：%@", txt)
                        case .failure(let err):
                            statusBanner = L10n.trFormat("settings.diag.health_fail", default: "连接失败：%@", err.localizedDescription)
                        }
                    }
                } label: {
                    Text(L10n.tr("settings.diag.test_health", default: "测试连接"))
                        .font(.caption.weight(.medium))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.primary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 9)
                        .liquidGlassControl(in: RoundedRectangle(cornerRadius: 10, style: .continuous), interactive: true)
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))

                Button {
                    Task {
                        await store.triggerManualSync()
                        statusBanner = L10n.tr("settings.sync.now_done", default: "同步完成")
                    }
                } label: {
                    Text(L10n.tr("settings.sync.now", default: "立即同步"))
                        .font(.caption.weight(.medium))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.primary)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 9)
                        .liquidGlassControl(in: RoundedRectangle(cornerRadius: 10, style: .continuous), interactive: true)
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
            }
            .padding(.vertical, 2)

            Button(role: .destructive) {
                showingResetAlert = true
            } label: {
                Text(L10n.tr("settings.sync.reset_button", default: "重置同步缓存"))
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(SemanticColors.statusDanger)
            }
        } header: {
            Text(L10n.tr("settings.diag.title", default: "同步状态"))
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
        }
        .listRowBackground(WorkspaceRowBackground())
    }

    private var currencyAndCatalogsSection: some View {
        Section {
            HStack {
                Text(L10n.tr("settings.prefs.currency", default: "币种"))
                    .font(.subheadline)
                Spacer()
                Picker(L10n.tr("settings.prefs.currency", default: "币种"), selection: Binding(
                    get: { store.currency },
                    set: { next in
                        Task { await store.applyPreferencesPatch(MobilePreferencesPatchDTO(currency: next)) }
                    }
                )) {
                    Text("USD ($)").tag("USD")
                    Text("CNY (¥)").tag("CNY")
                }
                .pickerStyle(.segmented)
                .frame(maxWidth: 180)
            }

            Toggle(L10n.tr("settings.prefs.auto_rate", default: "自动更新汇率"), isOn: $autoExchangeRate)
                .font(.subheadline)
                .onChange(of: autoExchangeRate) { _, val in
                    guard val != store.bootstrap?.preferences.exchangeRateAuto else { return }
                    Task {
                        await store.setAutoExchangeRate(val)
                        manualExchangeRate = store.manualRateDraft
                    }
                }

            if autoExchangeRate {
                HStack(spacing: 8) {
                    Text(L10n.tr("settings.prefs.rate_label", default: "USD → CNY"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    Text(store.usdToCnyRate)
                        .font(.subheadline.monospacedDigit().weight(.medium))
                        .tabularMetrics()
                    Spacer()
                    Button(L10n.tr("settings.prefs.rate_fetch", default: "更新汇率")) {
                        Task {
                            if let rate = await store.syncExchangeRateNow() {
                                let formatted = String(format: "%.4f", rate)
                                statusBanner = L10n.trFormat("settings.prefs.rate_updated", default: "汇率已更新: %@", formatted)
                            } else {
                                statusBanner = L10n.tr("settings.prefs.rate_failed", default: "汇率获取异常")
                            }
                        }
                    }
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.tint)
                }
            } else {
                HStack(spacing: 8) {
                    Text(L10n.tr("settings.prefs.rate_label", default: "USD → CNY"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    TextField("7.25", text: $manualExchangeRate)
                        .keyboardType(.decimalPad)
                        .font(.subheadline.monospacedDigit())
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                        .frame(width: 90)
                        .background(SemanticColors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    Button(L10n.tr("settings.prefs.rate_apply", default: "应用")) {
                        Task {
                            if await store.applyManualExchangeRate(manualExchangeRate) {
                                manualExchangeRate = store.manualRateDraft
                                statusBanner = L10n.trFormat("settings.prefs.rate_updated", default: "汇率已更新: %@", manualExchangeRate)
                            } else {
                                statusBanner = L10n.tr("settings.prefs.rate_invalid", default: "请输入 0.1 ~ 100 之间的有效汇率")
                            }
                        }
                    }
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.tint)
                    Spacer()
                }
            }

            Toggle(L10n.tr("settings.prefs.auto_catalogs", default: "自动更新单价与订阅目录"), isOn: $autoSyncPricing)
                .font(.subheadline)
                .onChange(of: autoSyncPricing) { _, val in
                    guard val != store.bootstrap?.preferences.autoSyncPricing else { return }
                    Task { await store.applyPreferencesPatch(MobilePreferencesPatchDTO(autoSyncPricing: val)) }
                }

            Button {
                Task {
                    if let summary = await store.syncAllCatalogsNow() {
                        statusBanner = L10n.trFormat(
                            "settings.catalogs.updated",
                            default: "目录更新完成：单价 %lld 条 · 订阅 %lld 条",
                            Int64(summary.pricingCount ?? 0),
                            Int64(summary.subscriptionCount ?? 0)
                        )
                    }
                }
            } label: {
                HStack(spacing: 8) {
                    if store.isSyncingCatalogs {
                        ProgressView()
                            .controlSize(.mini)
                    } else {
                        Image(systemName: "arrow.clockwise.circle")
                            .font(.caption)
                    }
                    Text(L10n.tr("settings.catalogs.sync_now", default: "立即更新汇率与目录"))
                        .font(.caption.weight(.medium))
                        .tracking(VaneTypography.Tracking.label)
                }
                .foregroundStyle(.primary)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 8)
            }
            .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
            .disabled(store.isSyncingCatalogs)
        } header: {
            Text(L10n.tr("settings.prefs.title", default: "货币与目录"))
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
        }
        .listRowBackground(WorkspaceRowBackground())
    }

    private var appearanceAndBackdropSection: some View {
        Section {
            HStack {
                Text(L10n.tr("settings.prefs.theme", default: "外观"))
                    .font(.subheadline)
                Spacer()
                Picker(L10n.tr("settings.prefs.theme", default: "外观"), selection: $selectedTheme) {
                    Text(L10n.tr("settings.prefs.theme.system", default: "系统")).tag("system")
                    Text(L10n.tr("settings.prefs.theme.light", default: "浅色")).tag("light")
                    Text(L10n.tr("settings.prefs.theme.dark", default: "深色")).tag("dark")
                }
                .pickerStyle(.segmented)
                .frame(maxWidth: 220)
                .onChange(of: selectedTheme) { _, val in
                    guard val != store.bootstrap?.preferences.theme else { return }
                    Task { await store.applyPreferencesPatch(MobilePreferencesPatchDTO(theme: val)) }
                }
            }

            WallpaperSettings(appearance: store.appearance)

            ColorPicker(
                L10n.tr("settings.theme_color.title", default: "主题色"),
                selection: Binding(
                    get: { store.themeAccentColor },
                    set: { store.setThemeAccentColor($0) }
                ),
                supportsOpacity: false
            )
            .font(.subheadline)
            .accessibilityIdentifier("settings.themeColorPicker")

            LazyVGrid(columns: [GridItem(.adaptive(minimum: 32), spacing: 6)], spacing: 8) {
                ForEach(ThemeColorCodec.presets) { preset in
                    let isSelected = store.themeAccentHex == preset.hex
                    let swatchColor = ThemeColorCodec.color(fromHex: preset.hex)
                    Button {
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.78)) {
                            store.setThemeAccentHex(preset.hex)
                        }
                    } label: {
                        ZStack {
                            Circle()
                                .fill(swatchColor)
                                .frame(width: 28, height: 28)
                                .overlay(
                                    Circle()
                                        .strokeBorder(
                                            isSelected ? Color.primary : Color.black.opacity(0.08),
                                            lineWidth: isSelected ? 2 : 0.75
                                        )
                                        .padding(isSelected ? -3 : 0)
                                )
                            if isSelected {
                                Image(systemName: "checkmark")
                                    .font(.caption2.weight(.bold))
                                    .foregroundStyle(ThemeColorCodec.contrastingForeground(forHex: preset.hex))
                            }
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 4)
                    }
                    .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.90))
                    .accessibilityLabel(L10n.tr(preset.titleKey, default: preset.defaultTitle))
                }
            }
            .sensoryFeedback(.selection, trigger: store.themeAccentHex)

            Toggle(L10n.tr("settings.prefs.reset_notifications", default: "配额重置通知"), isOn: $resetNotifications)
                .font(.subheadline)
                .onChange(of: resetNotifications) { _, val in
                    store.resetNotificationsEnabled = val
                }

            if resetNotifications {
                notificationDiagnosticsRow
                backgroundSyncRow
            }
        } header: {
            Text(L10n.tr("settings.appearance.title", default: "外观与通知"))
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
        }
        .listRowBackground(WorkspaceRowBackground())
    }

    @ViewBuilder
    private var notificationDiagnosticsRow: some View {
        let status = store.notificationStatus
        HStack(spacing: 8) {
            switch status.permission {
            case .denied:
                Text(L10n.tr("settings.notifications.permission_denied", default: "系统权限待开启"))
                    .font(.caption)
                    .foregroundStyle(SemanticColors.statusWarning)
                Spacer()
                if let settingsURL = URL(string: UIApplication.openSettingsURLString) {
                    Button(L10n.tr("live_activity.open_settings", default: "系统设置")) {
                        openURL(settingsURL)
                    }
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.tint)
                }
            case .notDetermined:
                Text(L10n.tr("settings.notifications.permission_pending", default: "待授权系统通知"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button(L10n.tr("settings.notifications.authorize", default: "立即授权")) {
                    Task { _ = await store.requestNotificationPermissionAndReconcile() }
                }
                .font(.caption.weight(.semibold))
                .foregroundStyle(.tint)
            case .authorized:
                Group {
                    if let nextMs = status.nextFireAtMs {
                        Text(
                            L10n.trFormat(
                                "settings.notifications.next_alert",
                                default: "下次提醒 %@",
                                TokenVaneFormatters.formatBucketTimestamp(nextMs, isDateOnly: false)
                            )
                        )
                    } else {
                        Text(L10n.tr("settings.notifications.waiting", default: "等待配额重置"))
                    }
                }
                .font(.caption)
                .tabularMetrics()
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .minimumScaleFactor(0.85)
                Spacer()
                if let feedback = testNotificationFeedback {
                    Text(feedback)
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(testNotificationFeedbackIsError ? SemanticColors.statusWarning : SemanticColors.statusLive)
                        .lineLimit(1)
                        .fixedSize(horizontal: true, vertical: false)
                        .transition(.opacity)
                }
                Button(L10n.tr("settings.notifications.test", default: "测试通知")) {
                    Task {
                        let ok = await store.sendTestResetNotification()
                        withAnimation(.snappy(duration: 0.2)) {
                            testNotificationFeedbackIsError = !ok
                            testNotificationFeedback = ok
                                ? L10n.tr("settings.notifications.test_sent", default: "测试通知已发送")
                                : L10n.tr("settings.notifications.test_denied", default: "请先在系统设置开启通知权限")
                            testNotificationFeedbackToken &+= 1
                        }
                    }
                }
                .font(.caption.weight(.medium))
                .foregroundStyle(.tint)
                .fixedSize(horizontal: true, vertical: false)
                .accessibilityIdentifier("settings.testNotificationButton")
            }
        }
    }

    /// A desktop can start a new quota window while the phone is asleep; only a background sync lets the
    /// phone learn its reset time, so show whether that is working.
    private var backgroundSyncRow: some View {
        HStack(spacing: 8) {
            if store.isBackgroundRefreshAvailable {
                Text(L10n.tr("settings.notifications.background_sync", default: "上次后台同步"))
                Spacer()
                Text(
                    store.lastBackgroundSyncAtMs.map { TokenVaneFormatters.formatRelativeSync(atMs: $0) }
                        ?? L10n.tr("settings.notifications.background_sync_none", default: "暂无")
                )
                .tabularMetrics()
            } else {
                Text(L10n.tr("settings.notifications.background_refresh_off", default: "后台 App 刷新已关闭，提醒可能延迟"))
                    .foregroundStyle(SemanticColors.statusWarning)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer()
                if let settingsURL = URL(string: UIApplication.openSettingsURLString) {
                    Button(L10n.tr("live_activity.open_settings", default: "系统设置")) {
                        openURL(settingsURL)
                    }
                    .fontWeight(.semibold)
                    .foregroundStyle(.tint)
                }
            }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }

    private var appVersionLabel: String {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "0.6.6"
        let build = info?["CFBundleVersion"] as? String ?? "1"
        return "\(short) (\(build))"
    }

    private func diagnosticRow(title: String, value: String) -> some View {
        HStack {
            Text(title)
                .font(.subheadline)
                .foregroundStyle(.secondary)
            Spacer()
            Text(value)
                .font(.subheadline.weight(.medium))
                .tabularMetrics()
        }
    }

    private func hydrateFromStore() {
        guard let boot = store.bootstrap else { return }
        if !didHydratePreferences {
            didHydratePreferences = true
            manualExchangeRate = store.manualRateDraft
            autoExchangeRate = boot.preferences.exchangeRateAuto
            autoSyncPricing = boot.preferences.autoSyncPricing
            selectedTheme = boot.preferences.theme
            cfApiToken = store.loadSecretMasked(account: .cloudflareApiToken)
        }
        if hydratedSyncRevision != store.syncConfigRevision {
            hydratedSyncRevision = store.syncConfigRevision
            syncEnabled = boot.syncConfig.enabled
            workerURL = boot.syncConfig.workerUrl ?? ""
            e2eeEnabled = boot.syncConfig.e2eeEnabled
            bearerToken = store.loadSecretMasked(account: .syncBearerToken)
            e2eePassphrase = store.loadSecretMasked(account: .e2eePassphrase)
        }
    }

    private func handlePairingRaw(_ raw: String) {
        // Results and errors arrive through `pairingStatusMessage`.
        Task { await store.importPairing(raw: raw) }
    }

    private static func generateQRImage(from text: String) -> UIImage? {
        let data = Data(text.utf8)
        let filter = CIFilter.qrCodeGenerator()
        filter.message = data
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }
        let scaled = output.transformed(by: CGAffineTransform(scaleX: 8, y: 8))
        let context = CIContext()
        guard let cg = context.createCGImage(scaled, from: scaled.extent) else { return nil }
        return UIImage(cgImage: cg)
    }
}
