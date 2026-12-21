import SwiftUI
import UIKit

private struct RemotePlanGroup: Identifiable {
    let id: String
    let deviceName: String
    let providerId: String
    let planName: String
    let items: [RemoteSubscriptionSnapshotDTO]
}

/// How much of each plan is left. A list, so that windows and accounts keep their swipe actions.
public struct QuotasAndModelsView: View {
    @Environment(\.openURL) private var openURL
    @Bindable var store: AppStore
    @State private var addingAccount = false
    @State private var windowDetail: RemoteSubscriptionSnapshotDTO?

    public init(store: AppStore) {
        self.store = store
    }

    private var isEmpty: Bool {
        planGroups.isEmpty && store.localSubscriptions.isEmpty && store.paygAccounts.isEmpty && filteredRemotePayg.isEmpty
    }

    public var body: some View {
        List {
            Section {
                VStack(alignment: .leading, spacing: 12) {
                    if !isEmpty {
                        Text(L10n.trFormat("quotas.summary", default: "%lld 项订阅 · 每月 %@",
                                           Int64(uniqueSubscriptionCount), store.money(totalMonthlyCommitmentMicroUsd)))
                            .font(.subheadline)
                            .monospacedDigit()
                            .foregroundStyle(SemanticColors.textSecondary)
                    }
                    PageNotices(store: store, includesProvider: false)
                    feedback
                    if isEmpty {
                        EmptyPage(
                            icon: "creditcard",
                            title: L10n.tr("quotas.empty.title", default: "还没有订阅或余额"),
                            message: L10n.tr("quotas.empty.message", default: "电脑同步后会自动显示，也可以在这里添加订阅计划或 API 账户。")
                        ) {
                            Button { addingAccount = true } label: {
                                FilledButtonLabel(title: L10n.tr("quotas.hub.add", default: "添加账户"))
                            }
                            .buttonStyle(LiquidPressButtonStyle())
                        }
                    }
                }
                .listRowInsets(EdgeInsets())
                .listRowBackground(Color.clear)
                .listRowSeparator(.hidden)
            }

            ForEach(planGroups) { group in
                Section {
                    ForEach(group.items) { windowRow($0) }
                } header: {
                    planHeader(group)
                }
            }
            .quotaRows()

            if !store.localSubscriptions.isEmpty {
                Section {
                    ForEach(store.localSubscriptions) { localPlanRow($0) }
                } header: {
                    header(L10n.tr("quotas.local.title", default: "本机计划"))
                }
                .quotaRows()
            }

            if !store.paygAccounts.isEmpty || !filteredRemotePayg.isEmpty {
                Section {
                    ForEach(store.paygAccounts) { localPaygRow($0) }
                    ForEach(filteredRemotePayg) { remote in
                        NavigationLink { RemotePaygDetail(store: store, account: remote) } label: {
                            store.summary(of: remote).row
                        }
                    }
                } header: {
                    header(L10n.tr("quotas.payg.title", default: "API 余额"))
                }
                .quotaRows()
            }
        }
        .listStyle(.insetGrouped)
        .listSectionSpacing(26)
        .scrollContentBackground(.hidden)
        .listRowSeparatorTint(SemanticColors.hairline)
        .listColumn()
        .contentMargins(.top, 0, for: .scrollContent)
        .refreshable { await store.triggerManualSync() }
        .pageBackdrop(store)
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button { addingAccount = true } label: { Image(systemName: "plus") }
                    .accessibilityLabel(L10n.tr("quotas.hub.add", default: "添加账户"))
                    .accessibilityIdentifier("quotas.addAccountButton")
            }
        }
        .scopeFilter(store, showsProviders: false)
        .sheet(item: $windowDetail) { QuotaWindowDetailSheet(store: store, subscription: $0) }
        .sheet(isPresented: $addingAccount) {
            AccountEditorSheet(store: store, initialKind: .payg, editingPayg: nil, editingPlan: nil)
        }
    }

    // MARK: - Data

    private var filteredSubscriptions: [RemoteSubscriptionSnapshotDTO] {
        if let devId = store.selectedDeviceId {
            return (store.bootstrap?.remoteSubscriptions ?? []).filter { $0.deviceId == devId }
        }
        return store.bootstrap?.mergedSubscriptions ?? []
    }

    /// The synced list already shows the quota of an account that other devices use too.
    private func isListedAbove(_ status: SubscriptionPlanStatusDTO) -> Bool {
        status.isListed(onDevice: store.selectedDeviceId)
    }

    private var filteredRemotePayg: [RemotePaygSnapshotDTO] {
        let all = store.bootstrap?.remotePaygAccounts ?? []
        if let devId = store.selectedDeviceId {
            return all.filter { $0.deviceId == devId }
        }
        return all
    }

    private var uniqueSubscriptionCount: Int {
        let remotePlans = Set(filteredSubscriptions.map { "\($0.deviceId)::\($0.planId)" })
        let localPlans = Set(store.localSubscriptions.filter { !isListedAbove($0) }.map(\.plan.planId))
        return remotePlans.count + localPlans.count
    }

    private var totalMonthlyCommitmentMicroUsd: Int64 {
        var seenRemote = Set<String>()
        var sum: Int64 = 0
        for sub in filteredSubscriptions where sub.monthlyFeeMicroUsd > 0 {
            let key = "\(sub.deviceId)::\(sub.planId)"
            if seenRemote.insert(key).inserted {
                sum += sub.monthlyFeeMicroUsd
            }
        }
        for local in store.localSubscriptions where local.plan.enabled && local.plan.monthlyFeeMicroUsd > 0 && !isListedAbove(local) {
            sum += local.plan.monthlyFeeMicroUsd
        }
        return sum
    }

    private var planGroups: [RemotePlanGroup] {
        let grouped = Dictionary(grouping: filteredSubscriptions) { sub in
            "\(sub.deviceId)::\(sub.providerId)::\(sub.planId)"
        }
        return grouped.compactMap { key, rows in
            guard let first = rows.first else { return nil }
            let sortedItems = rows.sorted { $0.usedPercent > $1.usedPercent }
            return RemotePlanGroup(
                id: key,
                deviceName: first.deviceDisplayName,
                providerId: first.providerId,
                planName: first.planName,
                items: sortedItems
            )
        }
        .sorted { lhs, rhs in
            let lMax = lhs.items.map(\.usedPercent).max() ?? 0
            let rMax = rhs.items.map(\.usedPercent).max() ?? 0
            if lMax != rMax { return lMax > rMax }
            return lhs.planName < rhs.planName
        }
    }

    // MARK: - Rows

    @ViewBuilder
    private var feedback: some View {
        if let feedback = store.liveActivityFeedback {
            HStack(alignment: .top, spacing: 12) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(feedback.message)
                        .foregroundStyle(SemanticColors.textWarning)
                    if feedback.canOpenSettings, let url = URL(string: UIApplication.openSettingsURLString) {
                        Button { openURL(url) } label: {
                            TextLinkLabel(title: L10n.tr("live_activity.open_settings", default: "打开系统设置"))
                        }
                        .buttonStyle(.plain)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                Button { store.dismissLiveActivityFeedback() } label: {
                    Image(systemName: "xmark")
                        .foregroundStyle(SemanticColors.textSecondary)
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .padding(-12)
                .accessibilityLabel(L10n.tr("common.close", default: "关闭"))
            }
            .font(.subheadline)
            .surfaceCard()
        }
    }

    private func header(_ title: String) -> some View {
        Text(title)
            .font(.title3.weight(.semibold))
            .foregroundStyle(Color.primary)
            .textCase(nil)
            .padding(.bottom, 4)
            .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 8, trailing: 0))
    }

    private func planHeader(_ group: RemotePlanGroup) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Circle()
                .fill(TokenVaneFormatters.providerColor(group.providerId))
                .frame(width: 9, height: 9)
                .alignmentGuide(.firstTextBaseline) { $0[.bottom] + 2 }
            VStack(alignment: .leading, spacing: 3) {
                Text(group.planName)
                    .font(.title3.weight(.semibold))
                    .foregroundStyle(Color.primary)
                Text(group.deviceName)
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            }
        }
        .textCase(nil)
        .listRowInsets(EdgeInsets(top: 0, leading: 0, bottom: 10, trailing: 0))
        .accessibilityElement(children: .combine)
    }

    private func windowRow(_ item: RemoteSubscriptionSnapshotDTO) -> some View {
        let isPinned = store.isLiveActivityPinned(item)
        return Button { windowDetail = item } label: {
            QuotaMeter(
                title: TokenVaneFormatters.windowTitle(item.windowLabel),
                usedPercent: item.usedPercent,
                resetsAtMs: item.resetsAtMs,
                estimated: item.isEstimated,
                tracked: isPinned,
                chevron: true
            )
        }
        .buttonStyle(RowButtonStyle())
        .swipeActions(edge: .trailing, allowsFullSwipe: true) {
            Button {
                Task { await store.toggleLiveActivityWatch(for: item) }
            } label: {
                Label(
                    isPinned
                        ? L10n.tr("quota.unpin_live_activity", default: "停止")
                        : L10n.tr("quota.pin_live_activity", default: "追踪"),
                    systemImage: isPinned ? "stop.circle.fill" : "dot.radiowaves.left.and.right"
                )
            }
            .tint(isPinned ? SemanticColors.statusDanger : store.themeAccentFill)
        }
    }

    private func localPlanRow(_ status: SubscriptionPlanStatusDTO) -> some View {
        let plan = status.plan
        return NavigationLink { LocalPlanDetail(store: store, status: status) } label: {
            ValueRow(
                title: plan.planName,
                detail: isListedAbove(status)
                    ? L10n.trFormat("quotas.local.shared", default: "与 %@ 同账号", (status.sharedDevices ?? []).joined(separator: "、"))
                    : TokenVaneFormatters.providerDisplayName(plan.providerId),
                value: plan.enabled
                    ? L10n.tr("quotas.status.enabled", default: "已启用")
                    : L10n.tr("quotas.status.paused", default: "已停用"),
                quiet: true,
                dot: plan.enabled ? TokenVaneFormatters.providerColor(plan.providerId) : Color.secondary.opacity(0.5)
            )
        }
        .swipeActions(edge: .trailing) {
            Button(role: .destructive) {
                Task { _ = await store.deleteSubscriptionPlan(planId: plan.planId) }
            } label: {
                Label(L10n.tr("common.delete", default: "删除"), systemImage: "trash")
            }
        }
    }

    private func localPaygRow(_ status: PaygAccountStatusDTO) -> some View {
        NavigationLink { LocalPaygDetail(store: store, status: status) } label: {
            store.summary(of: status).row
        }
        .swipeActions(edge: .trailing) {
            Button(role: .destructive) {
                Task { _ = await store.deletePaygAccount(accountId: status.account.accountId) }
            } label: {
                Label(L10n.tr("common.delete", default: "删除"), systemImage: "trash")
            }
        }
    }
}

private extension View {
    func quotaRows() -> some View {
        listRowInsets(EdgeInsets(top: 0, leading: 18, bottom: 0, trailing: 18))
            .listRowBackground(WorkspaceRowBackground())
    }
}
