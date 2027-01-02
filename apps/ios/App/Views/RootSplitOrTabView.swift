import SwiftUI

public struct RootSplitOrTabView: View {
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.scenePhase) private var scenePhase
    @Bindable var store: AppStore
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast
    @State private var settingsPath: [SettingsDestination] = []

    public init(store: AppStore) {
        self.store = store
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
                     ? 1 : store.appearance.hasCustomBackground ? store.appearance.cardOpacity : 0.85)
        .task { await store.appearance.load() }
        .tint(store.themeAccentControlTint)
        .environment(\.vaneAccentColor, store.themeAccentColor)
        .environment(\.vaneAccentFill, store.themeAccentFill)
        .environment(\.vaneAccentText, store.themeAccentText)
        .environment(\.vaneAccentForeground, store.themeAccentForeground)
        .overlay(alignment: .top) {
            resetToastOverlay
        }
        .onReceive(NotificationCenter.default.publisher(for: .NSCalendarDayChanged).receive(on: DispatchQueue.main)) { _ in
            Task { await store.reloadAllData() }
        }
        .task(id: store.selectedTab) {
            await store.reloadVisibleRangeData()
        }
        .task(id: scenePhase == .active ? store.latestResetBannerItem : nil) {
            // The countdown only runs while the banner can be seen.
            guard scenePhase == .active, let activeBanner = store.latestResetBannerItem else { return }
            let duration: Duration = activeBanner.kind == .early ? .seconds(4.5) : .seconds(3.5)
            try? await Task.sleep(for: duration)
            if !Task.isCancelled, store.latestResetBannerItem == activeBanner {
                withAnimation(.easeOut(duration: 0.25)) {
                    store.dismissResetBanner()
                }
            }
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
                // The result shows on the pairing page; from another tab, stay where the user is.
                if store.selectedTab == .settings { settingsPath = [.pair] }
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
            ForEach(MainTab.allCases) { tab in
                Tab(tab.title, systemImage: tab.systemImage, value: tab) {
                    page(for: tab)
                }
            }
        }
        .sensoryFeedback(.selection, trigger: store.selectedTab)
    }

    private var iPadLayout: some View {
        NavigationSplitView {
            List(MainTab.allCases, selection: Binding(
                get: { store.selectedTab },
                set: { if let v = $0 { store.selectedTab = v } }
            )) { tab in
                Label(tab.title, systemImage: tab.systemImage)
                    .tag(tab)
            }
            .navigationTitle(L10n.tr("app.name", default: "TokenVane"))
        } detail: {
            page(for: store.selectedTab)
        }
    }

    @ViewBuilder
    private func page(for tab: MainTab) -> some View {
        switch tab {
        case .overview:
            NavigationStack { OverviewView(store: store, openSettings: openSettings).navigationTitle(tab.title) }
        case .analytics:
            NavigationStack { AnalyticsView(store: store).navigationTitle(tab.title) }
        case .models:
            NavigationStack { ModelsCompareView(store: store).navigationTitle(tab.title) }
        case .quotas:
            NavigationStack { QuotasAndModelsView(store: store).navigationTitle(tab.title) }
        case .settings:
            NavigationStack(path: $settingsPath) { SettingsView(store: store).navigationTitle(tab.title) }
        }
    }

    private func openSettings(_ destination: SettingsDestination) {
        settingsPath = [destination]
        store.selectedTab = .settings
    }

    @ViewBuilder
    private var resetToastOverlay: some View {
        if let banner = store.latestResetBannerItem {
            Button {
                withAnimation(.easeOut(duration: 0.2)) {
                    store.dismissResetBanner()
                }
            } label: {
                HStack(spacing: 8) {
                    if banner.kind == .early {
                        Image(systemName: "sparkles")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(SemanticColors.statusWarning)
                    } else {
                        Circle()
                            .fill(SemanticColors.statusLive)
                            .frame(width: 7, height: 7)
                    }
                    Text(banner.text)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(.primary)
                        .lineLimit(2)
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 12)
                .liquidGlassControl(interactive: true)
            }
            .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
            .padding(.horizontal, 20)
            .padding(.top, 8)
            .transition(.move(edge: .top).combined(with: .opacity))
        }
    }
}
