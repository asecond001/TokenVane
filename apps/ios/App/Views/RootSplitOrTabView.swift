import SwiftUI

public struct RootSplitOrTabView: View {
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.scenePhase) private var scenePhase
    @Bindable var store: AppStore
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorSchemeContrast) private var contrast
    @State private var settingsDestination: SettingsDestination?
    @State private var showingFilterSheet = false

    public init(store: AppStore) {
        self.store = store
    }

    private var backdropLayer: some View {
        WorkspaceBackdrop(appearance: store.appearance, tab: store.selectedTab, accent: store.themeAccentColor)
    }

    public var body: some View {
        Group {
            if sizeClass == .regular {
                iPadLayout
            } else {
                iPhoneLayout
            }
        }
        .tracking(VaneTypography.Tracking.body)
        .environment(\.workspaceOpacity, reduceTransparency || contrast == .increased || !store.appearance.translucent
                     ? 1 : store.appearance.wallpaper == nil ? 0.85 : 0.76)
        .task { await store.appearance.load() }
        .tint(ThemeColorCodec.controlTint(forHex: store.themeAccentHex))
        .environment(\.vaneAccentColor, store.themeAccentColor)
        .environment(\.vaneAccentForeground, store.themeAccentForeground)
        .overlay(alignment: .top) {
            resetToastOverlay
        }
        .task(id: store.selectedTab) {
            await store.reloadVisibleRangeData()
        }
        .task(id: scenePhase == .active ? store.latestResetBanner : nil) {
            // The countdown only runs while the banner can be seen.
            guard scenePhase == .active, let activeBanner = store.latestResetBanner else { return }
            try? await Task.sleep(for: .seconds(3.5))
            if !Task.isCancelled, store.latestResetBanner == activeBanner {
                withAnimation(.easeOut(duration: 0.25)) {
                    store.dismissResetBanner()
                }
            }
        }
        .sheet(isPresented: $showingFilterSheet) {
            GlobalFilterSheet(
                store: store,
                showProviderFilter: store.selectedTab != .quotas
            )
        }
        .alert(
            L10n.tr("pairing.alert.title", default: "连接云同步"),
            isPresented: Binding(
                get: { store.pendingPairing != nil },
                set: { if !$0 { store.cancelPendingPairing() } }
            ),
            presenting: store.pendingPairing
        ) { payload in
            // Capture the payload: the binding clears `pendingPairing` as the alert dismisses.
            Button(L10n.tr("pairing.alert.connect", default: "连接")) {
                Task { await store.confirmPairing(payload) }
            }
            .accessibilityIdentifier("pairing.confirmButton")
            Button(L10n.tr("pairing.alert.cancel", default: "取消"), role: .cancel) {
                store.cancelPendingPairing()
            }
        } message: { payload in
            Text(pairingSummary(payload))
        }
    }

    private func pairingSummary(_ payload: DesktopPairingPayload) -> String {
        let host = URL(string: payload.url)?.host ?? payload.url
        let mode = payload.e2ee
            ? L10n.tr("pairing.summary.mode.e2ee", default: "端到端加密")
            : L10n.tr("pairing.summary.mode.plain", default: "标准传输")
        var lines = [
            L10n.trFormat("pairing.summary.worker", default: "Worker · %@", host),
            L10n.trFormat("pairing.summary.mode", default: "传输 · %@", mode)
        ]
        if let replaced = store.replacedWorkerHost(for: payload) {
            lines.append(L10n.trFormat("pairing.summary.replace", default: "将替换 · %@", replaced))
        }
        if store.disablesEncryption(payload) {
            lines.append(L10n.tr("pairing.summary.disables_e2ee", default: "将关闭端到端加密"))
        }
        return lines.joined(separator: "\n")
    }

    private var iPhoneLayout: some View {
        TabView(selection: $store.selectedTab) {
            Tab(MainTab.overview.title, systemImage: MainTab.overview.systemImage, value: MainTab.overview) {
                iPhoneTabStack(tab: .overview) {
                    OverviewView(store: store)
                }
            }

            Tab(MainTab.analytics.title, systemImage: MainTab.analytics.systemImage, value: MainTab.analytics) {
                iPhoneTabStack(tab: .analytics) {
                    AnalyticsView(store: store)
                }
            }

            Tab(MainTab.models.title, systemImage: MainTab.models.systemImage, value: MainTab.models) {
                iPhoneTabStack(tab: .models) {
                    ModelsCompareView(store: store)
                }
            }

            Tab(MainTab.quotas.title, systemImage: MainTab.quotas.systemImage, value: MainTab.quotas) {
                iPhoneTabStack(tab: .quotas) {
                    QuotasAndModelsView(store: store)
                }
            }

            Tab(MainTab.settings.title, systemImage: MainTab.settings.systemImage, value: MainTab.settings) {
                iPhoneTabStack(tab: .settings) {
                    SettingsView(store: store, destination: $settingsDestination)
                }
            }
        }
        .sensoryFeedback(.selection, trigger: store.selectedTab)
    }

    @ViewBuilder
    private func iPhoneTabStack<Content: View>(tab: MainTab, @ViewBuilder content: () -> Content) -> some View {
        NavigationStack {
            VStack(spacing: 0) {
                pageHeader(for: tab)
                content().modifier(WorkspaceSheet())
            }
            .background(backdropLayer)
            .toolbar(.hidden, for: .navigationBar)
        }
    }

    private var iPadLayout: some View {
        NavigationSplitView {
            List(MainTab.allCases, selection: Binding(
                get: { store.selectedTab },
                set: { if let v = $0 { store.selectedTab = v } }
            )) { tab in
                Label(tab.navTitle, systemImage: tab.systemImage)
                    .tag(tab)
            }
            .navigationTitle(L10n.tr("app.name", default: "TokenVane"))
        } detail: {
            VStack(spacing: 0) {
                pageHeader(for: store.selectedTab)
                Group {
                    switch store.selectedTab {
                    case .overview:
                        OverviewView(store: store)
                    case .analytics:
                        AnalyticsView(store: store)
                    case .models:
                        ModelsCompareView(store: store)
                    case .quotas:
                        QuotasAndModelsView(store: store)
                    case .settings:
                        SettingsView(store: store, destination: $settingsDestination)
                    }
                }
                .modifier(WorkspaceSheet())
                .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: store.selectedTab)
            }
            .background(backdropLayer)
            .toolbar(.hidden, for: .navigationBar)
        }
    }

    @ViewBuilder
    private var resetToastOverlay: some View {
        if let banner = store.latestResetBanner {
            Button {
                withAnimation(.easeOut(duration: 0.2)) {
                    store.dismissResetBanner()
                }
            } label: {
                HStack(spacing: 8) {
                    Circle()
                        .fill(SemanticColors.statusLive)
                        .frame(width: 7, height: 7)
                    Text(banner)
                        .font(.caption.weight(.medium))
                        .tracking(VaneTypography.Tracking.label)
                        .foregroundStyle(.primary)
                        .lineLimit(2)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 9)
                .liquidGlassControl(interactive: true)
            }
            .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
            .padding(.horizontal, 20)
            .padding(.top, 8)
            .transition(.move(edge: .top).combined(with: .opacity))
        }
    }

    private func showsTimeRangeControls(for tab: MainTab) -> Bool {
        tab == .analytics || tab == .models
    }

    @ViewBuilder
    private func pageHeader(for tab: MainTab) -> some View {
        HStack(alignment: .center, spacing: 10) {
            Text(tab.navTitle)
                .font(.title2.weight(.bold))
                .tracking(VaneTypography.Tracking.title)
                .foregroundStyle(.primary)
                .lineLimit(1)
                .minimumScaleFactor(0.78)

            Spacer(minLength: 8)

            switch tab {
            case .overview, .analytics, .models, .quotas:
                Button {
                    showingFilterSheet = true
                } label: {
                    HStack(spacing: 6) {
                        if hasActiveScopeFilter {
                            Circle()
                                .fill(store.themeAccentColor)
                                .frame(width: 6, height: 6)
                        }
                        Text(compactScopeSummary(for: tab))
                            .font(.caption.weight(.medium))
                            .tracking(VaneTypography.Tracking.label)
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                        Circle()
                            .fill(syncIndicatorColor)
                            .frame(width: 6, height: 6)
                        Text(syncIndicatorText)
                            .font(.caption2.weight(.medium))
                            .tracking(VaneTypography.Tracking.compact)
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 7)
                    .liquidGlassControl(interactive: true)
                    .contentTransition(.identity)
                    .transaction { $0.animation = nil }
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.95))
                .accessibilityIdentifier("global.filterPill")

            case .settings:
                Menu {
                    ForEach(SettingsDestination.allCases, id: \.self) { target in
                        Button(target.title, systemImage: target.icon) { settingsDestination = target }
                    }
                } label: {
                    Image(systemName: "list.bullet")
                        .frame(width: 36, height: 36)
                        .liquidGlassControl()
                }
                .accessibilityLabel(L10n.tr("settings.jump", default: "跳到设置分区"))
                .accessibilityIdentifier("settings.jump")
                Button {
                    Task { await store.triggerManualSync() }
                } label: {
                    HStack(spacing: 6) {
                        Circle()
                            .fill(syncIndicatorColor)
                            .frame(width: 6, height: 6)
                        Text(syncIndicatorText)
                            .font(.caption.weight(.medium))
                            .tracking(VaneTypography.Tracking.label)
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 7)
                    .liquidGlassControl(interactive: true)
                    .contentTransition(.identity)
                    .transaction { $0.animation = nil }
                }
                .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.95))
                .accessibilityIdentifier("global.settingsSyncPill")
            }
        }
        .padding(.horizontal, 16)
        .padding(.top, 10)
        .padding(.bottom, 10)
    }

    private var hasActiveScopeFilter: Bool {
        store.selectedDeviceId != nil || store.selectedProviderId != nil
    }

    private func compactScopeSummary(for tab: MainTab) -> String {
        var parts: [String] = []
        if let devId = store.selectedDeviceId,
           let devName = store.bootstrap?.syncedDevices.first(where: { $0.deviceId == devId })?.deviceName {
            parts.append(devName)
        }
        if tab != .quotas, let providerId = store.selectedProviderId {
            parts.append(TokenVaneFormatters.providerDisplayName(providerId))
        }
        if parts.isEmpty {
            parts.append(L10n.tr("filter.all_short", default: "全部"))
        }
        if tab == .overview {
            parts.append(L10n.tr("range.today", default: "今日"))
        }
        return parts.joined(separator: " · ")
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
