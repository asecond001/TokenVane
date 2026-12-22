import SwiftUI
import UIKit

private struct RemotePlanGroup: Identifiable {
    let id: String
    let deviceName: String
    let providerId: String
    let planName: String
    let items: [RemoteSubscriptionSnapshotDTO]
}

private enum PendingDeletion {
    case plan(id: String, name: String)
    case account(id: String, name: String)

    var title: String {
        switch self {
        case .plan(_, let name): L10n.trFormat("accounts.delete_plan_confirm", default: "删除计划「%@」？", name)
        case .account(_, let name): L10n.trFormat("accounts.delete_account_confirm", default: "删除账户「%@」和它的密钥？", name)
        }
    }
}

/// How much of each plan is left. A list, so that windows and accounts keep their swipe actions.
public struct QuotasAndModelsView: View {
    @Bindable var store: AppStore
    @State private var addingAccount = false
    @State private var windowDetail: RemoteSubscriptionSnapshotDTO?
    @State private var deleting: PendingDeletion?

    public init(store: AppStore) {
        self.store = store
    }

    public var body: some View {
        let subs = filteredSubscriptions
        let groups = makePlanGroups(from: subs)
        let localPayg = visibleLocalPayg
        let remotePayg = filteredRemotePayg
        let empty = groups.isEmpty && store.localSubscriptions.isEmpty && localPayg.isEmpty && remotePayg.isEmpty
        let summary = empty ? nil : subscriptionSummary(from: subs)

        List {
            Section {
                VStack(alignment: .leading, spacing: 12) {
                    if let summary {
                        Text(L10n.trFormat("quotas.summary", default: "%lld 项订阅 · 每月 %@",
                                           Int64(summary.count), store.money(summary.monthlyMicroUsd)))
                            .font(.subheadline)
                            .monospacedDigit()
                            .foregroundStyle(SemanticColors.textSecondary)
                    }
                    PageNotices(store: store, includesProvider: false)
                    LiveActivityFeedbackCard(store: store)
                    if empty {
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

            ForEach(groups) { group in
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

            if !localPayg.isEmpty || !remotePayg.isEmpty {
                Section {
                    ForEach(localPayg) { localPaygRow($0) }
                    ForEach(remotePayg) { remote in
                        NavigationLink { RemotePaygDetail(store: store, account: remote) } label: {
                            remotePaygRow(remote)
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
        .task { await store.ensureQuotasLoaded() }
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button { addingAccount = true } label: { Image(systemName: "plus") }
                    .accessibilityLabel(L10n.tr("quotas.hub.add", default: "添加账户"))
                    .accessibilityIdentifier("quotas.addAccountButton")
            }
        }
        .scopeFilter(store, showsProviders: false)
        .sheet(item: $windowDetail) { QuotaWindowDetailSheet(store: store, subscription: $0) }
        .confirmationDialog(
            deleting?.title ?? "",
            isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }),
            titleVisibility: .visible,
            presenting: deleting
        ) { item in
            Button(L10n.tr("common.delete", default: "删除"), role: .destructive) {
                Task {
                    switch item {
                    case .plan(let id, _): await store.deleteSubscriptionPlan(planId: id)
                    case .account(let id, _): await store.deletePaygAccount(accountId: id)
                    }
                }
            }
        }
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

    private var visibleLocalPayg: [PaygAccountStatusDTO] {
        guard let devId = store.selectedDeviceId else { return store.paygAccounts }
        return devId == store.bootstrap?.viewerDeviceId ? store.paygAccounts : []
    }

    private var filteredRemotePayg: [RemotePaygSnapshotDTO] {
        if let devId = store.selectedDeviceId {
            return (store.bootstrap?.remotePaygAccounts ?? []).filter { $0.deviceId == devId }
        }
        let viewerId = store.bootstrap?.viewerDeviceId ?? ""
        let localCovered = Set(
            store.paygAccounts
                .filter { $0.account.enabled && !($0.sharedDeviceIds ?? []).isEmpty }
                .map { "\(viewerId)::\($0.account.accountId)" }
        )
        let merged = store.bootstrap?.mergedPaygAccounts ?? store.bootstrap?.remotePaygAccounts ?? []
        return merged.filter { localCovered.isDisjoint(with: $0.memberIds) }
    }

    private func subscriptionSummary(from subs: [RemoteSubscriptionSnapshotDTO]) -> (count: Int, monthlyMicroUsd: Int64) {
        var seenRemote = Set<String>()
        var seenLocal = Set<String>()
        var sum: Int64 = 0
        for sub in subs {
            let key = "\(sub.deviceId)::\(sub.planId)"
            if seenRemote.insert(key).inserted && sub.monthlyFeeMicroUsd > 0 {
                sum += sub.monthlyFeeMicroUsd
            }
        }
        for local in store.localSubscriptions where !isListedAbove(local) {
            seenLocal.insert(local.plan.planId)
            if local.plan.enabled && local.plan.monthlyFeeMicroUsd > 0 {
                sum += local.plan.monthlyFeeMicroUsd
            }
        }
        return (seenRemote.count + seenLocal.count, sum)
    }

    private func makePlanGroups(from subs: [RemoteSubscriptionSnapshotDTO]) -> [RemotePlanGroup] {
        let grouped = Dictionary(grouping: subs) { sub in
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
            let lMax = lhs.items.first?.usedPercent ?? 0
            let rMax = rhs.items.first?.usedPercent ?? 0
            if lMax != rMax { return lMax > rMax }
            return lhs.planName < rhs.planName
        }
    }

    // MARK: - Rows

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
            // Not marked destructive: the row must stay until the deletion is confirmed.
            Button {
                deleting = .plan(id: plan.planId, name: plan.planName)
            } label: {
                Label(L10n.tr("common.delete", default: "删除"), systemImage: "trash")
            }
            .tint(SemanticColors.statusDanger)
        }
    }

    private func localPaygRow(_ status: PaygAccountStatusDTO) -> some View {
        NavigationLink { LocalPaygDetail(store: store, status: status) } label: {
            let summary = store.summary(of: status)
            if status.account.enabled, !summary.isWarning, let shared = status.sharedDevices, !shared.isEmpty {
                let sharedLabel = L10n.trFormat("quotas.local.shared", default: "与 %@ 同账号", shared.joined(separator: "、"))
                PaygSummary(
                    title: summary.title,
                    providerId: summary.providerId,
                    enabled: summary.enabled,
                    value: summary.value,
                    note: "\(sharedLabel) · \(summary.note)",
                    isWarning: summary.isWarning
                ).row
            } else {
                summary.row
            }
        }
        .swipeActions(edge: .trailing) {
            // Not marked destructive: the row must stay until the deletion is confirmed.
            Button {
                deleting = .account(id: status.account.accountId, name: status.account.accountName)
            } label: {
                Label(L10n.tr("common.delete", default: "删除"), systemImage: "trash")
            }
            .tint(SemanticColors.statusDanger)
        }
    }

    private func remotePaygRow(_ remote: RemotePaygSnapshotDTO) -> ValueRow {
        let summary = store.summary(of: remote)
        guard store.selectedDeviceId == nil,
              (store.bootstrap?.syncedDevices.count ?? 0) > 1,
              !remote.deviceDisplayName.isEmpty else {
            return summary.row
        }
        return PaygSummary(
            title: summary.title,
            providerId: summary.providerId,
            enabled: summary.enabled,
            value: summary.value,
            note: "\(remote.deviceDisplayName) · \(summary.note)",
            isWarning: summary.isWarning
        ).row
    }
}

private extension View {
    func quotaRows() -> some View {
        listRowInsets(EdgeInsets(top: 0, leading: 18, bottom: 0, trailing: 18))
            .listRowBackground(WorkspaceRowBackground())
    }
}
