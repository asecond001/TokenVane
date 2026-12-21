import SwiftUI

enum SettingsDestination: CaseIterable, Hashable {
    case pair, sync, appearance, notifications, currency, diagnostics

    var title: String {
        switch self {
        case .pair: L10n.tr("settings.pair.title", default: "配对设备")
        case .sync: L10n.tr("settings.sync.section_title", default: "同步服务")
        case .appearance: L10n.tr("settings.appearance.title", default: "外观")
        case .notifications: L10n.tr("settings.notifications.title", default: "通知")
        case .currency: L10n.tr("settings.prefs.title", default: "货币与目录")
        case .diagnostics: L10n.tr("settings.diag.title", default: "诊断与版本")
        }
    }

    var icon: String {
        switch self {
        case .pair: "qrcode.viewfinder"
        case .sync: "icloud"
        case .appearance: "circle.lefthalf.filled"
        case .notifications: "bell"
        case .currency: "dollarsign.circle"
        case .diagnostics: "info.circle"
        }
    }
}

/// Sync status first, then one short row per topic; every form lives on its own page.
public struct SettingsView: View {
    let store: AppStore

    public init(store: AppStore) {
        self.store = store
    }

    public var body: some View {
        PageScroll(store: store) {
            VStack(alignment: .leading, spacing: 12) {
                syncCard
                if let message = store.pairingStatusMessage {
                    Text(message)
                        .font(.footnote)
                        .foregroundStyle(SemanticColors.textSecondary)
                }
            }
            CardList {
                link(.pair)
                link(.sync, store.syncConfigConfigured
                     ? L10n.tr("settings.sync.connected", default: "已配置")
                     : L10n.tr("settings.sync.not_connected", default: "未配置"))
            }
            CardList {
                link(.appearance, themeLabel)
                link(.notifications, !store.resetNotificationsEnabled
                     ? L10n.tr("settings.off", default: "已关闭")
                     : store.notificationStatus.permission == .authorized
                     ? L10n.tr("settings.on", default: "已开启")
                     : L10n.tr("settings.notifications.needs_permission", default: "待授权"))
                link(.currency, store.currency)
            }
            CardList {
                link(.diagnostics, AppVersion.short)
            }
        }
        .task { await store.refreshNotificationStatus() }
        .navigationDestination(for: SettingsDestination.self) { destination in
            switch destination {
            case .pair: PairingSettings(store: store)
            case .sync: SyncSettings(store: store)
            case .appearance: AppearanceSettings(store: store)
            case .notifications: NotificationSettings(store: store)
            case .currency: CurrencySettings(store: store)
            case .diagnostics: DiagnosticsSettings(store: store)
            }
        }
    }

    private func link(_ destination: SettingsDestination, _ value: String = "") -> some View {
        NavigationLink(value: destination) {
            ValueRow(title: destination.title, value: value, quiet: true, icon: destination.icon, chevron: true)
        }
        .buttonStyle(RowButtonStyle())
        .accessibilityIdentifier("settings.\(destination)")
    }

    private var themeLabel: String {
        switch store.bootstrap?.preferences.theme {
        case "light": L10n.tr("settings.prefs.theme.light", default: "浅色")
        case "dark": L10n.tr("settings.prefs.theme.dark", default: "深色")
        default: L10n.tr("settings.prefs.theme.system", default: "系统")
        }
    }

    // MARK: - Sync card

    private var syncCard: some View {
        let state = syncState
        let count = store.bootstrap?.syncedDevices.count ?? 0
        return ViewThatFits(in: .horizontal) {
            HStack(spacing: 12) {
                syncText(state, count: count).fixedSize()
                Spacer(minLength: 12)
                syncAction
            }
            VStack(alignment: .leading, spacing: 16) {
                syncText(state, count: count)
                syncAction
            }
        }
        .surfaceCard()
    }

    private func syncText(_ state: (title: String, color: Color), count: Int) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Circle()
                .fill(state.color)
                .frame(width: 9, height: 9)
                .alignmentGuide(.firstTextBaseline) { $0[.bottom] + 2 }
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                Text(state.title).fontWeight(.semibold)
                Text(syncDetail(count: count))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            }
        }
        .accessibilityElement(children: .combine)
    }

    private func syncDetail(count: Int) -> String {
        guard store.syncConfigConfigured else {
            return L10n.tr("settings.sync.unpaired_hint", default: "配对电脑后自动同步用量")
        }
        guard let at = store.bootstrap?.syncConfig.lastSyncAtMs, at > 0 else {
            return L10n.trFormat("overview.devices.count", default: "%lld 台", Int64(count))
        }
        return L10n.trFormat("settings.sync.summary", default: "%lld 台设备 · %@同步", Int64(count),
                             TokenVaneFormatters.formatRelativeSync(atMs: at))
    }

    @ViewBuilder
    private var syncAction: some View {
        if store.syncConfigConfigured {
            Button { Task { await store.triggerManualSync() } } label: {
                SmallFilledLabel(title: L10n.tr("settings.sync.now", default: "立即同步"))
            }
            .buttonStyle(LiquidPressButtonStyle())
            .disabled(store.connectionState == .syncing)
        } else {
            NavigationLink(value: SettingsDestination.pair) {
                SmallFilledLabel(title: SettingsDestination.pair.title)
            }
            .buttonStyle(LiquidPressButtonStyle())
        }
    }

    private var syncState: (title: String, color: Color) {
        guard store.syncConfigConfigured else {
            return (L10n.tr("settings.sync.state_unpaired", default: "还没有连接电脑"), .secondary)
        }
        switch store.connectionState {
        case .live: return (L10n.tr("settings.sync.state_live", default: "云同步正常"), SemanticColors.statusLive)
        case .syncing: return (L10n.tr("settings.sync.state_syncing", default: "正在同步…"), SemanticColors.statusLive)
        case .offline: return (L10n.tr("status.offline", default: "离线"), SemanticColors.statusWarning)
        case .error: return (L10n.tr("status.error", default: "同步异常"), SemanticColors.statusWarning)
        }
    }
}

enum AppVersion {
    static let short = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "—"
    static let full = "\(short) (\(Bundle.main.infoDictionary?["CFBundleVersion"] as? String ?? "1"))"
}

private struct SmallFilledLabel: View {
    @Environment(\.vaneAccentFill) private var fill
    @Environment(\.vaneAccentForeground) private var foreground
    let title: String

    var body: some View {
        Text(title)
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(foreground)
            .padding(.horizontal, 18)
            .frame(minHeight: 44)
            .background(fill, in: Capsule(style: .continuous))
    }
}
