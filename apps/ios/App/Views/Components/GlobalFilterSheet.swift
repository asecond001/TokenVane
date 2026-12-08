import SwiftUI

public struct GlobalFilterSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Bindable var store: AppStore
    public let showProviderFilter: Bool

    public init(
        store: AppStore,
        showProviderFilter: Bool = true
    ) {
        self.store = store
        self.showProviderFilter = showProviderFilter
    }

    public var body: some View {
        NavigationStack {
            List {
                Section(L10n.tr("filter.section.currency_sync", default: "展示与同步")) {
                    Button {
                        Task { await store.toggleCurrency() }
                    } label: {
                        HStack {
                            Label(L10n.tr("settings.prefs.currency", default: "币种"), systemImage: "dollarsign.arrow.circlepath")
                                .foregroundStyle(.primary)
                            Spacer()
                            Text(store.currency == "CNY" ? "CNY (¥)" : "USD ($)")
                                .font(.subheadline.weight(.semibold))
                                .tabularMetrics()
                                .foregroundStyle(store.themeAccentColor)
                        }
                    }
                    .accessibilityIdentifier("global.currencyToggle")

                    Button {
                        Task { await store.triggerManualSync() }
                    } label: {
                        HStack {
                            Label(L10n.tr("settings.sync.now", default: "立即同步"), systemImage: "arrow.triangle.2.circlepath")
                                .foregroundStyle(.primary)
                            Spacer()
                            HStack(spacing: 6) {
                                Circle()
                                    .fill(syncIndicatorColor)
                                    .frame(width: 7, height: 7)
                                Text(syncIndicatorText)
                                    .font(.caption)
                                    .tabularMetrics()
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                    .accessibilityIdentifier("global.syncPulse")
                }
                .listRowBackground(SemanticColors.surfaceCard)

                Section(L10n.tr("filter.section.device", default: "同步设备")) {
                    Button {
                        Task { await store.selectDevice(nil) }
                    } label: {
                        HStack {
                            Label(L10n.tr("filter.all_devices", default: "全部设备"), systemImage: "desktopcomputer")
                                .foregroundStyle(.primary)
                            Spacer()
                            if store.selectedDeviceId == nil {
                                Image(systemName: "checkmark")
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(store.themeAccentColor)
                            }
                        }
                    }

                    if let devices = store.bootstrap?.syncedDevices {
                        ForEach(devices) { dev in
                            Button {
                                Task { await store.selectDevice(dev.deviceId) }
                            } label: {
                                HStack {
                                    Text(dev.deviceName)
                                        .foregroundStyle(.primary)
                                    Spacer()
                                    if store.selectedDeviceId == dev.deviceId {
                                        Image(systemName: "checkmark")
                                            .font(.caption.weight(.semibold))
                                            .foregroundStyle(store.themeAccentColor)
                                    }
                                }
                            }
                        }
                    }
                }
                .listRowBackground(SemanticColors.surfaceCard)

                if showProviderFilter {
                    Section(L10n.tr("filter.section.provider", default: "模型服务商")) {
                        Button {
                            Task { await store.selectProvider(nil) }
                        } label: {
                            HStack {
                                Label(L10n.tr("filter.all_providers", default: "全部服务商"), systemImage: "cpu")
                                    .foregroundStyle(.primary)
                                Spacer()
                                if store.selectedProviderId == nil {
                                    Image(systemName: "checkmark")
                                        .font(.caption.weight(.semibold))
                                        .foregroundStyle(store.themeAccentColor)
                                }
                            }
                        }

                        ForEach(store.availableProviders, id: \.self) { providerId in
                            Button {
                                Task { await store.selectProvider(providerId) }
                            } label: {
                                HStack(spacing: 10) {
                                    Circle()
                                        .fill(TokenVaneFormatters.providerColor(providerId))
                                        .frame(width: 8, height: 8)
                                    Text(TokenVaneFormatters.providerDisplayName(providerId))
                                        .foregroundStyle(.primary)
                                    Spacer()
                                    if store.selectedProviderId == providerId {
                                        Image(systemName: "checkmark")
                                            .font(.caption.weight(.semibold))
                                            .foregroundStyle(store.themeAccentColor)
                                    }
                                }
                            }
                        }
                    }
                    .listRowBackground(SemanticColors.surfaceCard)
                }
            }
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .background(SemanticColors.surfaceCanvas)
            .navigationTitle(L10n.tr("filter.sheet.title", default: "全局筛选与控制"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("common.done", default: "完成")) {
                        dismiss()
                    }
                    .fontWeight(.semibold)
                    .accessibilityIdentifier("global.filterDoneButton")
                }
            }
        }
        .tracking(VaneTypography.Tracking.body)
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
    }

    private var syncIndicatorColor: Color {
        switch store.connectionState {
        case .live: return SemanticColors.statusLive
        case .syncing: return SemanticColors.statusWarning
        case .error: return SemanticColors.statusDanger
        case .offline: return Color.secondary.opacity(0.45)
        }
    }

    private var syncIndicatorText: String {
        switch store.connectionState {
        case .live: return L10n.tr("sync.status.live", default: "在线")
        case .syncing: return L10n.tr("sync.status.syncing", default: "同步中")
        case .error: return L10n.tr("sync.status.error", default: "异常")
        case .offline:
            return TokenVaneFormatters.formatRelativeSync(atMs: store.bootstrap?.syncConfig.lastSyncAtMs)
        }
    }
}
