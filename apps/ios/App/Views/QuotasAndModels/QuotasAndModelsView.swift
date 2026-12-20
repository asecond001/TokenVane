import SwiftUI
import UIKit

private enum AccountModalKind: String, CaseIterable, Identifiable {
    case payg
    case subscription

    var id: String { rawValue }

    var label: String {
        switch self {
        case .payg: return L10n.tr("accounts.kind.payg", default: "按量 API / PAYG")
        case .subscription: return L10n.tr("accounts.kind.subscription", default: "订阅配额计划")
        }
    }
}

private enum ActiveAccountSheet: Identifiable {
    case create
    case editPayg(PaygAccountStatusDTO)
    case editSubscription(SubscriptionPlanStatusDTO)

    var id: String {
        switch self {
        case .create: return "create"
        case .editPayg(let item): return "payg::\(item.account.accountId)"
        case .editSubscription(let item): return "sub::\(item.plan.planId)"
        }
    }
}

private struct RemotePlanGroup: Identifiable {
    let id: String
    let deviceName: String
    let providerId: String
    let planName: String
    let monthlyFeeMicroUsd: Int64
    let items: [RemoteSubscriptionSnapshotDTO]
}

public struct QuotasAndModelsView: View {
    @Environment(\.openURL) private var openURL
    @Bindable var store: AppStore
    @State private var activeSheet: ActiveAccountSheet?
    @State private var selectedWindowDetail: RemoteSubscriptionSnapshotDTO?

    private static let officialBalanceProviders: Set<String> = [
        "kimi_code",
        "deepseek_harness",
        "qcode",
        "minimax_code"
    ]

    public init(store: AppStore) {
        self.store = store
    }

    public var body: some View {
        List {
            summaryHeaderSection

            if planGroups.isEmpty {
                Section {
                    Text(L10n.tr("quotas.waiting", default: "订阅窗口待同步，或点击右上角添加本机计划"))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .padding(.vertical, 6)
                } header: {
                    Text(L10n.tr("quotas.section.title", default: "已同步订阅窗口"))
                        .font(.caption.weight(.semibold))
                        .tracking(VaneTypography.Tracking.label)
                }
                .listRowBackground(SemanticColors.surfaceCard)
            } else {
                ForEach(planGroups) { group in
                    Section {
                        ForEach(group.items) { sub in
                            Button {
                                selectedWindowDetail = sub
                            } label: {
                                subscriptionWindowRow(sub)
                            }
                            .buttonStyle(.plain)
                            .swipeActions(edge: .trailing, allowsFullSwipe: true) {
                                let isPinned = store.isLiveActivityPinned(sub)
                                Button {
                                    Task { await store.toggleLiveActivityWatch(for: sub) }
                                } label: {
                                    Label(
                                        isPinned
                                            ? L10n.tr("quota.unpin_live_activity", default: "停止")
                                            : L10n.tr("quota.pin_live_activity", default: "追踪"),
                                        systemImage: isPinned ? "stop.circle.fill" : "dot.radiowaves.left.and.right"
                                    )
                                }
                                .tint(isPinned ? SemanticColors.statusDanger : store.themeAccentColor)
                            }
                        }
                    } header: {
                        planGroupHeader(group)
                    }
                    .listRowBackground(SemanticColors.surfaceCard)
                }
            }

            if !store.localSubscriptions.isEmpty {
                localSubscriptionsSection
            }

            paygAccountsSection
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .listRowSeparatorTint(SemanticColors.hairline)
        .refreshable {
            await store.triggerManualSync()
        }
        .background(Color.clear)
        .sheet(item: $selectedWindowDetail) { sub in
            QuotaWindowDetailSheet(store: store, subscription: sub)
        }
        .sheet(item: $activeSheet) { sheet in
            switch sheet {
            case .create:
                AccountEditorSheet(
                    store: store,
                    initialKind: .payg,
                    editingPayg: nil,
                    editingPlan: nil
                )
            case .editPayg(let item):
                AccountEditorSheet(
                    store: store,
                    initialKind: .payg,
                    editingPayg: item.account,
                    editingPlan: nil
                )
            case .editSubscription(let item):
                AccountEditorSheet(
                    store: store,
                    initialKind: .subscription,
                    editingPayg: nil,
                    editingPlan: item.plan
                )
            }
        }
    }

    // MARK: - Account Hub Summary Strip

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

    private var summaryHeaderSection: some View {
        let paygCount = filteredRemotePayg.count + store.paygAccounts.count

        return Section {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(L10n.tr("quotas.hub.title", default: "账户与配额中心"))
                            .font(.subheadline.weight(.semibold))
                            .tracking(VaneTypography.Tracking.title)
                        Text(
                            L10n.trFormat(
                                "quotas.hub.summary",
                                default: "%lld 项订阅 · %lld 个按量账户 · 月固定 %@",
                                Int64(uniqueSubscriptionCount),
                                Int64(paygCount),
                                TokenVaneFormatters.formatCurrency(
                                    totalMonthlyCommitmentMicroUsd,
                                    currency: store.currency,
                                    rateString: store.usdToCnyRate
                                )
                            )
                        )
                        .font(.caption2)
                        .tabularMetrics()
                        .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button {
                        activeSheet = .create
                    } label: {
                        Label(L10n.tr("quotas.hub.add", default: "添加账户"), systemImage: "plus")
                            .font(.caption.weight(.semibold))
                            .tracking(VaneTypography.Tracking.label)
                            .foregroundStyle(store.themeAccentForeground)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                            .background(store.themeAccentColor, in: Capsule(style: .continuous))
                    }
                    .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                    .accessibilityIdentifier("quotas.addAccountButton")
                }

                if let feedback = store.liveActivityFeedback {
                    HStack(spacing: 8) {
                        Text(feedback.message)
                            .font(.caption)
                            .foregroundStyle(SemanticColors.statusWarning)
                        Spacer()
                        if feedback.canOpenSettings,
                           let settingsURL = URL(string: UIApplication.openSettingsURLString) {
                            Button(L10n.tr("live_activity.open_settings", default: "系统设置")) {
                                openURL(settingsURL)
                            }
                            .font(.caption.weight(.semibold))
                        }
                        Button {
                            store.dismissLiveActivityFeedback()
                        } label: {
                            Image(systemName: "xmark")
                                .font(.caption2.weight(.semibold))
                                .foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 8)
                    .background(SemanticColors.surfaceSubtle, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                }

                if let error = store.lastErrorMessage {
                    Text(error)
                        .font(.caption2)
                        .foregroundStyle(SemanticColors.statusDanger)
                }
            }
            .padding(.vertical, 4)
        }
        .listRowBackground(SemanticColors.surfaceCard)
    }

    // MARK: - Synced Remote Subscriptions Grouped by Plan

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
                monthlyFeeMicroUsd: first.monthlyFeeMicroUsd,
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

    private func planGroupHeader(_ group: RemotePlanGroup) -> some View {
        HStack(spacing: 7) {
            Circle()
                .fill(TokenVaneFormatters.providerColor(group.providerId))
                .frame(width: 7, height: 7)
            Text(group.planName)
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
                .foregroundStyle(.primary)
                .textCase(nil)
            Text("· \(group.deviceName)")
                .font(.caption2)
                .foregroundStyle(.secondary)
                .textCase(nil)
                .lineLimit(1)
            Spacer()
            if group.monthlyFeeMicroUsd > 0 {
                Text(
                    L10n.trFormat(
                        "quotas.fee_per_month",
                        default: "%@/月",
                        TokenVaneFormatters.formatCurrency(
                            group.monthlyFeeMicroUsd,
                            currency: store.currency,
                            rateString: store.usdToCnyRate
                        )
                    )
                )
                .font(.caption2)
                .tabularMetrics()
                .foregroundStyle(.secondary)
                .textCase(nil)
            }
        }
    }

    private func subscriptionWindowRow(_ sub: RemoteSubscriptionSnapshotDTO) -> some View {
        let isPinned = store.isLiveActivityPinned(sub)
        let severityColor = TokenVaneFormatters.quotaSeverityColor(usedPercent: sub.usedPercent)

        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Text(TokenVaneFormatters.formatWindowLabel(sub.windowLabel))
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(.primary)
                    .lineLimit(1)

                if isPinned {
                    Label(L10n.tr("quota.pinned_badge", default: "追踪中"), systemImage: "dot.radiowaves.left.and.right")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(SemanticColors.statusLive)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(SemanticColors.statusLiveSoft, in: Capsule(style: .continuous))
                }

                Spacer()

                Text(TokenVaneFormatters.formatRemainingPercent(fromUsed: sub.usedPercent, decimals: 1))
                    .font(.subheadline.weight(.semibold))
                    .rollingMetrics(sub.usedPercent)
                    .foregroundStyle(severityColor)
            }

            LinearProgressStrip(
                progressPercent: TokenVaneFormatters.remainingPercent(fromUsed: sub.usedPercent),
                tint: severityColor
            )

            HStack {
                Text(
                    sub.source == "official_header" || sub.source == "official_api" || sub.source == "official_cli" || sub.source == "official_log_snapshot"
                        ? L10n.tr("overview.quotas.source.official", default: "官方")
                        : L10n.tr("overview.quotas.source.estimated", default: "推算")
                )
                .font(.caption2)
                .foregroundStyle(.secondary)
                Spacer()
                QuotaCountdownText(
                    resetsAtMs: sub.resetsAtMs,
                    activeSuffix: L10n.tr("quota.reset_suffix", default: "后重置")
                )
                .font(.caption2)
                .tabularMetrics()
                .foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 4)
        .contentShape(Rectangle())
    }

    // MARK: - Local Subscriptions (iPhone configured)

    private var localSubscriptionsSection: some View {
        Section {
            ForEach(store.localSubscriptions) { status in
                let plan = status.plan
                let tierOptions = store.subscriptionTemplates.filter {
                    $0.providerId.caseInsensitiveCompare(plan.providerId) == .orderedSame
                }

                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .top, spacing: 8) {
                        Circle()
                            .fill(TokenVaneFormatters.providerColor(plan.providerId))
                            .frame(width: 7, height: 7)
                            .padding(.top, 5)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(plan.planName)
                                .font(.subheadline.weight(.medium))
                                .lineLimit(2)
                                .fixedSize(horizontal: false, vertical: true)
                            HStack(spacing: 6) {
                                Text(TokenVaneFormatters.providerDisplayName(plan.providerId))
                                Text("·")
                                Text(
                                    plan.monthlyFeeMicroUsd > 0
                                        ? L10n.trFormat(
                                            "quotas.fee_per_month",
                                            default: "%@/月",
                                            TokenVaneFormatters.formatCurrency(plan.monthlyFeeMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)
                                        )
                                        : L10n.tr("quotas.fee.free", default: "$0/月")
                                )
                            }
                            .font(.caption2)
                            .tabularMetrics()
                            .foregroundStyle(.secondary)
                        }
                        Spacer()
                        HStack(spacing: 8) {
                            Button {
                                Task {
                                    _ = await store.setSubscriptionPlanEnabled(
                                        planId: plan.planId,
                                        enabled: !plan.enabled
                                    )
                                }
                            } label: {
                                Text(
                                    plan.enabled
                                        ? L10n.tr("quotas.status.enabled", default: "已启用")
                                        : L10n.tr("quotas.status.paused", default: "已停用")
                                )
                                .font(.caption2.weight(.medium))
                                .foregroundStyle(plan.enabled ? SemanticColors.statusLive : .secondary)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background(
                                    plan.enabled ? SemanticColors.statusLiveSoft : SemanticColors.surfaceSubtle,
                                    in: Capsule(style: .continuous)
                                )
                            }
                            .buttonStyle(.plain)

                            if !tierOptions.isEmpty {
                                Menu {
                                    ForEach(tierOptions) { tpl in
                                        Button {
                                            let updated = SubscriptionPlanDTO(
                                                planId: plan.planId,
                                                providerId: plan.providerId,
                                                planName: tpl.planName,
                                                enabled: plan.enabled,
                                                monthlyFeeMicroUsd: tpl.monthlyFeeMicroUsd,
                                                windows: plan.windows.isEmpty ? tpl.windows : plan.windows,
                                                isUserConfigured: true,
                                                autoSource: plan.autoSource,
                                                updatedAtMs: Int64(Date().timeIntervalSince1970 * 1000)
                                            )
                                            Task { _ = await store.upsertSubscriptionPlan(updated) }
                                        } label: {
                                            let feeLabel = tpl.monthlyFeeMicroUsd > 0
                                                ? TokenVaneFormatters.formatCurrency(tpl.monthlyFeeMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)
                                                : "$0"
                                            let isCurrent = tpl.planName == plan.planName && tpl.monthlyFeeMicroUsd == plan.monthlyFeeMicroUsd
                                            if isCurrent {
                                                Label("\(tpl.planName) · \(feeLabel)", systemImage: "checkmark")
                                            } else {
                                                Text("\(tpl.planName) · \(feeLabel)")
                                            }
                                        }
                                    }
                                    Divider()
                                    Button(L10n.tr("quotas.tier.custom", default: "自定义档位…")) {
                                        activeSheet = .editSubscription(status)
                                    }
                                } label: {
                                    Text(L10n.tr("quotas.tier.picker", default: "档位"))
                                        .font(.caption2.weight(.medium))
                                        .foregroundStyle(.primary)
                                        .padding(.horizontal, 9)
                                        .padding(.vertical, 3)
                                        .liquidGlassControl(interactive: true)
                                }
                            } else {
                                Button(L10n.tr("models.action.edit", default: "编辑")) {
                                    activeSheet = .editSubscription(status)
                                }
                                .font(.caption2.weight(.medium))
                                .foregroundStyle(store.themeAccentColor)
                            }
                        }
                    }

                    Text("本月 \(TokenVaneFormatters.formatCurrency(status.monthCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate)) · \(TokenVaneFormatters.formatCompactTokens(status.monthTokens))")
                        .font(.caption2)
                        .tabularMetrics()
                        .foregroundStyle(.secondary)

                    if isListedAbove(status) {
                        Text(
                            L10n.trFormat(
                                "quotas.local.shared",
                                default: "与 %@ 同账号，限额见上方",
                                (status.sharedDevices ?? []).joined(separator: "、")
                            )
                        )
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                    }

                    ForEach(isListedAbove(status) ? [] : status.windows) { win in
                        let color = TokenVaneFormatters.quotaSeverityColor(usedPercent: win.usedPercent)
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                Text(TokenVaneFormatters.formatWindowLabel(win.label))
                                    .font(.caption.weight(.medium))
                                    .lineLimit(1)
                                Spacer()
                                Text(TokenVaneFormatters.formatRemainingPercent(fromUsed: win.usedPercent, decimals: 1))
                                    .font(.caption.weight(.semibold))
                                    .rollingMetrics(win.usedPercent)
                                    .foregroundStyle(color)
                            }
                            LinearProgressStrip(
                                progressPercent: TokenVaneFormatters.remainingPercent(fromUsed: win.usedPercent),
                                tint: color
                            )
                            HStack {
                                Text(win.source == "local_estimation" ? L10n.tr("overview.quotas.source.estimated", default: "推算") : L10n.tr("overview.quotas.source.official", default: "官方"))
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                                Spacer()
                                QuotaCountdownText(
                                    resetsAtMs: win.resetsAtMs,
                                    activeSuffix: L10n.tr("quota.reset_suffix", default: "后重置")
                                )
                                .font(.caption2)
                                .tabularMetrics()
                                .foregroundStyle(.secondary)
                            }
                        }
                    }
                }
                .opacity(plan.enabled ? 1.0 : 0.58)
                .padding(.vertical, 4)
                .swipeActions(edge: .trailing) {
                    Button(role: .destructive) {
                        Task { _ = await store.deleteSubscriptionPlan(planId: plan.planId) }
                    } label: {
                        Label(L10n.tr("common.delete", default: "删除"), systemImage: "trash")
                    }
                }
            }
        } header: {
            Text(L10n.tr("quotas.local.title", default: "本机订阅计划"))
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
        }
        .listRowBackground(SemanticColors.surfaceCard)
    }

    // MARK: - Pay-as-you-go (Remote + Local)

    private var paygAccountsSection: some View {
        let localList = store.paygAccounts
        let remoteList = filteredRemotePayg

        return Section {
            if localList.isEmpty && remoteList.isEmpty {
                Text(L10n.tr("quotas.payg.empty", default: "点击右上角添加 API Key 或手工余额追踪"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 4)
            } else {
                ForEach(localList) { status in
                    localPaygRow(status)
                        .swipeActions(edge: .trailing) {
                            Button(role: .destructive) {
                                Task { _ = await store.deletePaygAccount(accountId: status.account.accountId) }
                            } label: {
                                Label(L10n.tr("common.delete", default: "删除"), systemImage: "trash")
                            }
                        }
                }
                ForEach(remoteList) { remote in
                    remotePaygRow(remote)
                }
            }
        } header: {
            Text(L10n.tr("quotas.payg.title", default: "按量付费 / API 余额"))
                .font(.caption.weight(.semibold))
                .tracking(VaneTypography.Tracking.label)
        }
        .listRowBackground(SemanticColors.surfaceCard)
    }

    private func localPaygRow(_ status: PaygAccountStatusDTO) -> some View {
        let acct = status.account
        let isRefreshing = store.refreshingPaygAccountIds.contains(acct.accountId)
        let supportsOfficial = Self.officialBalanceProviders.contains(acct.providerId)
        let hasSavedKey = !store.loadSecretMasked(account: acct.apiKeySlot).isEmpty
        let keyRejected = hasSavedKey && store.rejectedPaygKeyAccountIds.contains(acct.accountId)

        let balanceText: String = {
            if let off = status.officialBalance {
                return formatBalanceAmount(micro: off.totalBalanceMicro, balCurrency: off.currency)
            }
            if let manual = status.remainingManualBalanceMicroUsd {
                return TokenVaneFormatters.formatCurrency(manual, currency: store.currency, rateString: store.usdToCnyRate)
            }
            return "—"
        }()

        return VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 8) {
                Circle()
                    .fill(TokenVaneFormatters.providerColor(acct.providerId))
                    .frame(width: 7, height: 7)
                VStack(alignment: .leading, spacing: 2) {
                    Text(acct.accountName)
                        .font(.subheadline.weight(.medium))
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                    HStack(spacing: 6) {
                        Text(TokenVaneFormatters.providerDisplayName(acct.providerId))
                            .foregroundStyle(.secondary)
                        if keyRejected {
                            Label(
                                L10n.tr("quotas.payg.key_rejected", default: "密钥已失效"),
                                systemImage: "exclamationmark.triangle.fill"
                            )
                            .foregroundStyle(SemanticColors.statusWarning)
                        }
                    }
                    .font(.caption2)
                }
                Spacer()
                Text(balanceText)
                    .font(.subheadline.weight(.semibold))
                    .tabularMetrics()
            }

            HStack(spacing: 10) {
                Text("今日 \(TokenVaneFormatters.formatCurrency(status.todayCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))")
                Text("本月 \(TokenVaneFormatters.formatCurrency(status.monthCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))")
                Spacer()
                if let off = status.officialBalance {
                    Text(TokenVaneFormatters.formatRelativeSync(atMs: off.fetchedAtMs))
                }
            }
            .font(.caption2)
            .tabularMetrics()
            .foregroundStyle(.secondary)

            if let budgetPct = status.budgetUsedPercent, let budgetMicro = acct.monthlyBudgetMicroUsd, budgetMicro > 0 {
                let remainingBudgetPct = TokenVaneFormatters.remainingPercent(fromUsed: budgetPct)
                let remainingBudgetMicro = max(Int64(0), budgetMicro - status.monthCostMicroUsd)
                HStack(spacing: 8) {
                    LinearProgressStrip(
                        progressPercent: remainingBudgetPct,
                        tint: TokenVaneFormatters.quotaSeverityColor(usedPercent: budgetPct)
                    )
                    Text("\(TokenVaneFormatters.formatRemainingPercent(fromUsed: budgetPct, decimals: 0)) · \(TokenVaneFormatters.formatCurrency(remainingBudgetMicro, currency: store.currency, rateString: store.usdToCnyRate)) / \(TokenVaneFormatters.formatCurrency(budgetMicro, currency: store.currency, rateString: store.usdToCnyRate))")
                        .font(.caption2)
                        .tabularMetrics()
                        .foregroundStyle(.secondary)
                }
            }

            HStack(spacing: 10) {
                if supportsOfficial && hasSavedKey {
                    Button {
                        Task { _ = await store.refreshPaygBalance(acct) }
                    } label: {
                        HStack(spacing: 4) {
                            if isRefreshing {
                                ProgressView()
                                    .controlSize(.mini)
                            } else {
                                Image(systemName: "arrow.clockwise")
                                    .font(.caption2)
                            }
                            Text(L10n.tr("quotas.payg.refresh", default: "刷新余额"))
                                .font(.caption2.weight(.medium))
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 4)
                        .liquidGlassControl(interactive: true)
                    }
                    .buttonStyle(LiquidPressButtonStyle(pressedScale: 0.96))
                    .disabled(isRefreshing)
                }

                Spacer()

                Button(
                    keyRejected
                        ? L10n.tr("quotas.payg.update_key", default: "更新密钥")
                        : L10n.tr("models.action.edit", default: "编辑")
                ) {
                    activeSheet = .editPayg(status)
                }
                .font(.caption2.weight(.medium))
                .foregroundStyle(store.themeAccentColor)
            }
        }
        .padding(.vertical, 4)
    }

    private func remotePaygRow(_ remote: RemotePaygSnapshotDTO) -> some View {
        let hasOfficialBalance: Bool = {
            guard let cur = remote.currency else { return false }
            return cur.uppercased() == "CREDITS_UNLIMITED" || remote.totalBalanceMicro != nil
        }()

        let balanceText: String = {
            if hasOfficialBalance, let cur = remote.currency {
                return formatBalanceAmount(micro: remote.totalBalanceMicro, balCurrency: cur)
            }
            if let manual = remote.remainingManualBalanceMicroUsd {
                return TokenVaneFormatters.formatCurrency(manual, currency: store.currency, rateString: store.usdToCnyRate)
            }
            return "—"
        }()

        let badgeLabel: String = {
            if hasOfficialBalance {
                return remote.providerId == "codex"
                    ? L10n.tr("quotas.payg.badge.credits", default: "本地记录余额")
                    : L10n.tr("quotas.payg.badge.official", default: "官方 API 余额")
            }
            return L10n.tr("quotas.payg.badge.budget", default: "月度预算")
        }()

        let budgetMicro = remote.monthlyBudgetMicroUsd
        let budgetPct: Double? = {
            guard let budgetMicro, budgetMicro > 0 else { return nil }
            return max(0.0, (Double(remote.monthCostMicroUsd) / Double(budgetMicro)) * 100.0)
        }()

        return VStack(alignment: .leading, spacing: 7) {
            HStack(alignment: .top, spacing: 8) {
                Circle()
                    .fill(TokenVaneFormatters.providerColor(remote.providerId))
                    .frame(width: 7, height: 7)
                    .padding(.top, 5)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(remote.accountName)
                            .font(.subheadline.weight(.medium))
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                        Text(badgeLabel)
                            .font(.system(size: 10, weight: .medium))
                            .foregroundStyle(hasOfficialBalance ? SemanticColors.statusLive : .secondary)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(
                                hasOfficialBalance ? SemanticColors.statusLiveSoft : SemanticColors.surfaceSubtle,
                                in: Capsule(style: .continuous)
                            )
                        if !remote.enabled {
                            Text(L10n.tr("quotas.status.paused", default: "已停用"))
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(SemanticColors.surfaceSubtle, in: Capsule(style: .continuous))
                        }
                    }
                    Text("\(remote.deviceDisplayName) · \(TokenVaneFormatters.providerDisplayName(remote.providerId))")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Text(balanceText)
                    .font(.subheadline.weight(.semibold))
                    .tabularMetrics()
            }

            if hasOfficialBalance,
               let cur = remote.currency,
               (remote.grantedBalanceMicro != nil || remote.toppedUpBalanceMicro != nil) {
                HStack(spacing: 10) {
                    if let granted = remote.grantedBalanceMicro {
                        Text(
                            L10n.trFormat(
                                "quotas.payg.granted",
                                default: "赠金 %@",
                                formatBalanceAmount(micro: granted, balCurrency: cur)
                            )
                        )
                    }
                    if let toppedUp = remote.toppedUpBalanceMicro {
                        Text(
                            L10n.trFormat(
                                "quotas.payg.topped_up",
                                default: "充值 %@",
                                formatBalanceAmount(micro: toppedUp, balCurrency: cur)
                            )
                        )
                    }
                }
                .font(.caption2)
                .tabularMetrics()
                .foregroundStyle(.secondary)
            }

            if hasOfficialBalance, let manual = remote.remainingManualBalanceMicroUsd {
                HStack {
                    Text(L10n.tr("quotas.payg.manual_remaining", default: "预充剩余"))
                        .foregroundStyle(.secondary)
                    Spacer()
                    Text(TokenVaneFormatters.formatCurrency(manual, currency: store.currency, rateString: store.usdToCnyRate))
                        .fontWeight(.medium)
                        .foregroundStyle(manual <= 0 ? SemanticColors.statusDanger : .primary)
                }
                .font(.caption2)
                .tabularMetrics()
            }

            HStack(spacing: 10) {
                Text("今日 \(TokenVaneFormatters.formatCurrency(remote.todayCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))")
                Text("本月 \(TokenVaneFormatters.formatCurrency(remote.monthCostMicroUsd, currency: store.currency, rateString: store.usdToCnyRate))")
                Spacer()
                if let fetched = remote.fetchedAtMs {
                    Text(TokenVaneFormatters.formatRelativeSync(atMs: fetched))
                } else {
                    Text(TokenVaneFormatters.formatRelativeSync(atMs: remote.updatedAtMs))
                }
            }
            .font(.caption2)
            .tabularMetrics()
            .foregroundStyle(.secondary)

            if let budgetMicro, budgetMicro > 0, let budgetPct {
                let remainingBudgetPct = TokenVaneFormatters.remainingPercent(fromUsed: budgetPct)
                let remainingBudgetMicro = max(Int64(0), budgetMicro - remote.monthCostMicroUsd)
                HStack(spacing: 8) {
                    LinearProgressStrip(
                        progressPercent: remainingBudgetPct,
                        tint: TokenVaneFormatters.quotaSeverityColor(usedPercent: budgetPct)
                    )
                    Text("\(TokenVaneFormatters.formatRemainingPercent(fromUsed: budgetPct, decimals: 0)) · \(TokenVaneFormatters.formatCurrency(remainingBudgetMicro, currency: store.currency, rateString: store.usdToCnyRate)) / \(TokenVaneFormatters.formatCurrency(budgetMicro, currency: store.currency, rateString: store.usdToCnyRate))")
                        .font(.caption2)
                        .tabularMetrics()
                        .foregroundStyle(.secondary)
                }
            }
        }
        .opacity(remote.enabled ? 1.0 : 0.58)
        .padding(.vertical, 4)
    }

    private func formatBalanceAmount(micro: Int64?, balCurrency: String) -> String {
        TokenVaneFormatters.formatBalanceAmount(
            micro: micro,
            balCurrency: balCurrency,
            displayCurrency: store.currency,
            rateString: store.usdToCnyRate
        )
    }
}

private struct QuotaWindowDetailSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Bindable var store: AppStore
    let subscription: RemoteSubscriptionSnapshotDTO

    var body: some View {
        let isPinned = store.isLiveActivityPinned(subscription)
        let severityColor = TokenVaneFormatters.quotaSeverityColor(usedPercent: subscription.usedPercent)

        NavigationStack {
            List {
                Section {
                    VStack(alignment: .leading, spacing: 12) {
                        HStack(spacing: 8) {
                            Circle()
                                .fill(TokenVaneFormatters.providerColor(subscription.providerId))
                                .frame(width: 8, height: 8)
                            Text(subscription.planName)
                                .font(.headline.weight(.semibold))
                                .tracking(VaneTypography.Tracking.title)
                            Spacer()
                            Text(TokenVaneFormatters.formatRemainingPercent(fromUsed: subscription.usedPercent, decimals: 1))
                                .font(.title3.weight(.bold))
                                .rollingMetrics(subscription.usedPercent)
                                .foregroundStyle(severityColor)
                        }

                        Text(TokenVaneFormatters.formatWindowLabel(subscription.windowLabel))
                            .font(.subheadline)
                            .foregroundStyle(.secondary)

                        LinearProgressStrip(
                            progressPercent: TokenVaneFormatters.remainingPercent(fromUsed: subscription.usedPercent),
                            tint: severityColor
                        )
                    }
                    .padding(.vertical, 6)
                }
                .listRowBackground(SemanticColors.surfaceCard)

                Section(L10n.tr("quota.detail.info", default: "窗口详情")) {
                    detailRow(
                        title: L10n.tr("quota.detail.device", default: "所属设备"),
                        value: subscription.deviceDisplayName
                    )
                    detailRow(
                        title: L10n.tr("quota.detail.provider", default: "服务商"),
                        value: TokenVaneFormatters.providerDisplayName(subscription.providerId)
                    )
                    detailRow(
                        title: L10n.tr("quota.detail.source", default: "数据来源"),
                        value: (subscription.source == "official_header" || subscription.source == "official_api" || subscription.source == "official_cli" || subscription.source == "official_log_snapshot")
                            ? L10n.tr("overview.quotas.source.official", default: "官方")
                            : L10n.tr("overview.quotas.source.estimated", default: "推算")
                    )
                    HStack {
                        Text(L10n.tr("quota.detail.reset", default: "重置时间"))
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                        Spacer()
                        QuotaCountdownText(
                            resetsAtMs: subscription.resetsAtMs,
                            activeSuffix: L10n.tr("quota.reset_suffix", default: "后重置")
                        )
                        .font(.subheadline.weight(.medium))
                        .tabularMetrics()
                    }
                }
                .listRowBackground(SemanticColors.surfaceCard)

                Section {
                    Button {
                        Task {
                            await store.toggleLiveActivityWatch(for: subscription)
                            dismiss()
                        }
                    } label: {
                        HStack {
                            Spacer()
                            Label(
                                isPinned
                                    ? L10n.tr("quota.detail.stop_watch", default: "停止灵动岛显示")
                                    : L10n.tr("quota.detail.start_watch", default: "在灵动岛实时显示"),
                                systemImage: isPinned ? "stop.circle.fill" : "dot.radiowaves.left.and.right"
                            )
                            .font(.subheadline.weight(.semibold))
                            .tracking(VaneTypography.Tracking.label)
                            .foregroundStyle(isPinned ? .white : store.themeAccentForeground)
                            Spacer()
                        }
                        .padding(.vertical, 6)
                    }
                    .listRowBackground(isPinned ? SemanticColors.statusDanger : store.themeAccentColor)
                }
            }
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .background(SemanticColors.surfaceCanvas)
            .navigationTitle(TokenVaneFormatters.formatWindowLabel(subscription.windowLabel))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("common.done", default: "完成")) {
                        dismiss()
                    }
                }
            }
        }
        .tracking(VaneTypography.Tracking.body)
        .presentationDetents([.medium])
        .presentationDragIndicator(.visible)
    }

    private func detailRow(title: String, value: String) -> some View {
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
}

private struct AccountEditorSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Bindable var store: AppStore

    let isEditing: Bool
    @State private var kind: AccountModalKind

    // PAYG fields
    @State private var paygAccountId: String
    @State private var paygProviderId: String
    private let originalPaygProviderId: String
    @State private var paygName: String
    @State private var paygApiKey = ""
    @State private var paygManualBalance = ""
    @State private var paygMonthlyBudget = ""
    @State private var paygEnabled: Bool

    // Subscription fields
    @State private var planId: String
    @State private var planProviderId: String
    @State private var planName: String
    @State private var planMonthlyFeeUsd: String
    @State private var planEnabled: Bool
    @State private var selectedTemplateId = "__custom__"
    @State private var windowLabel: String
    @State private var windowHours: String
    @State private var windowUnit: String
    @State private var windowLimit: String
    @State private var additionalWindows: [SubscriptionWindowRuleDTO] = []

    private let paygProviders = [
        "deepseek_harness",
        "kimi_code",
        "minimax_code",
        "qcode",
        "claude_code",
        "codex",
        "workbuddy",
        "cursor",
        "github_copilot",
        "windsurf"
    ]

    init(
        store: AppStore,
        initialKind: AccountModalKind,
        editingPayg: PaygAccountDTO?,
        editingPlan: SubscriptionPlanDTO?
    ) {
        self.store = store
        self.isEditing = (editingPayg != nil || editingPlan != nil)
        _kind = State(initialValue: initialKind)

        let rate = TokenVaneFormatters.exchangeRate(from: store.usdToCnyRate)
        func toInputAmount(_ microUsd: Int64?) -> String {
            guard let microUsd, microUsd > 0 else { return "" }
            let usd = Double(microUsd) / 1_000_000.0
            let display = store.currency.uppercased() == "CNY" ? usd * rate : usd
            return String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), display)
        }

        _paygAccountId = State(initialValue: editingPayg?.accountId ?? "payg_\(UUID().uuidString.prefix(8).lowercased())")
        let initialPaygProvider = editingPayg?.providerId ?? "deepseek_harness"
        _paygProviderId = State(initialValue: initialPaygProvider)
        originalPaygProviderId = initialPaygProvider
        _paygName = State(initialValue: editingPayg?.accountName ?? "\(TokenVaneFormatters.providerDisplayName(initialPaygProvider)) 账户")
        _paygManualBalance = State(initialValue: toInputAmount(editingPayg?.manualBalanceMicroUsd))
        _paygMonthlyBudget = State(initialValue: toInputAmount(editingPayg?.monthlyBudgetMicroUsd))
        _paygEnabled = State(initialValue: editingPayg?.enabled ?? true)

        _planId = State(initialValue: editingPlan?.planId ?? "sub_\(UUID().uuidString.prefix(8).lowercased())")
        _planProviderId = State(initialValue: editingPlan?.providerId ?? "claude_code")
        _planName = State(initialValue: editingPlan?.planName ?? "Claude Pro")
        let feeUsd = Double(editingPlan?.monthlyFeeMicroUsd ?? 20_000_000) / 1_000_000.0
        _planMonthlyFeeUsd = State(initialValue: String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), feeUsd))
        _planEnabled = State(initialValue: editingPlan?.enabled ?? true)

        let firstWin = editingPlan?.windows.first ?? SubscriptionWindowRuleDTO(
            windowId: "5h",
            label: "5h 滚动窗口",
            durationHours: 5,
            rolling: true,
            unit: "micro_usd",
            limitValue: 5_000_000
        )
        _windowLabel = State(initialValue: TokenVaneFormatters.formatWindowLabel(firstWin.label))
        _windowHours = State(initialValue: String(firstWin.durationHours))
        _windowUnit = State(initialValue: firstWin.unit)
        if firstWin.unit == "micro_usd" {
            _windowLimit = State(initialValue: String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), Double(firstWin.limitValue) / 1_000_000.0))
        } else {
            _windowLimit = State(initialValue: String(firstWin.limitValue))
        }
        _additionalWindows = State(initialValue: Array((editingPlan?.windows ?? []).dropFirst()))
    }

    var body: some View {
        NavigationStack {
            Form {
                if !isEditing {
                    Picker(L10n.tr("accounts.editor.kind", default: "账户类型"), selection: $kind) {
                        ForEach(AccountModalKind.allCases) { k in
                            Text(k.label).tag(k)
                        }
                    }
                    .pickerStyle(.segmented)
                }

                if kind == .payg {
                    paygFormSections
                } else {
                    subscriptionFormSections
                }
            }
            .navigationTitle(
                isEditing
                    ? L10n.tr("accounts.editor.edit_title", default: "编辑账户")
                    : L10n.tr("accounts.editor.new_title", default: "添加账户")
            )
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L10n.tr("pairing.alert.cancel", default: "取消")) {
                        dismiss()
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("common.save", default: "保存")) {
                        Task { await saveForm() }
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var paygFormSections: some View {
        Section(L10n.tr("accounts.payg.section.basic", default: "基础信息")) {
            Picker(L10n.tr("accounts.editor.provider", default: "服务商"), selection: $paygProviderId) {
                ForEach(paygProviders, id: \.self) { pid in
                    Text(TokenVaneFormatters.providerDisplayName(pid)).tag(pid)
                }
            }
            // An automatic account is tied to its provider by id; another provider needs an account of its own.
            .disabled(isEditing && paygAccountId.hasPrefix("auto_"))
            .onChange(of: paygProviderId) { _, newPid in
                // A key typed for one provider must not end up at another.
                paygApiKey = ""
                if !isEditing {
                    paygName = "\(TokenVaneFormatters.providerDisplayName(newPid)) 账户"
                }
            }

            TextField(L10n.tr("accounts.editor.name", default: "账户备注名称"), text: $paygName)
            Toggle(L10n.tr("accounts.editor.enabled", default: "启用追踪"), isOn: $paygEnabled)
        }

        Section(L10n.tr("accounts.payg.section.auth_budget", default: "密钥与预算")) {
            SecureField(
                isEditing
                    ? (paygProviderId == originalPaygProviderId
                        ? L10n.tr("accounts.payg.apikey_edit_placeholder", default: "API Key（留空则保持 Keychain 现有密钥）")
                        : L10n.tr("accounts.payg.apikey_switched_placeholder", default: "API Key（更换服务商后需重新填写）"))
                    : L10n.tr("accounts.payg.apikey_placeholder", default: "API Key（可选，存入 Keychain 用于刷新官方余额）"),
                text: $paygApiKey
            )
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()

            HStack {
                Text(L10n.trFormat("accounts.payg.manual_balance", default: "当前余额 (%@)", store.currency))
                Spacer()
                TextField("0.00", text: $paygManualBalance)
                    .keyboardType(.decimalPad)
                    .multilineTextAlignment(.trailing)
                    .frame(width: 110)
            }

            HStack {
                Text(L10n.trFormat("accounts.payg.monthly_budget", default: "月预算预警 (%@)", store.currency))
                Spacer()
                TextField("0.00", text: $paygMonthlyBudget)
                    .keyboardType(.decimalPad)
                    .multilineTextAlignment(.trailing)
                    .frame(width: 110)
            }
        }
    }

    @ViewBuilder
    private var subscriptionFormSections: some View {
        if !isEditing && !store.subscriptionTemplates.isEmpty {
            Section(L10n.tr("accounts.sub.section.template", default: "常用套餐")) {
                Picker(L10n.tr("accounts.sub.template_picker", default: "选择模板"), selection: $selectedTemplateId) {
                    Text(L10n.tr("accounts.sub.template_custom", default: "自定义方案")).tag("__custom__")
                    ForEach(store.subscriptionTemplates) { tpl in
                        Text("\(tpl.planName) (\(TokenVaneFormatters.providerDisplayName(tpl.providerId)))")
                            .tag(tpl.templateId)
                    }
                }
                .onChange(of: selectedTemplateId) { _, tplId in
                    if let tpl = store.subscriptionTemplates.first(where: { $0.templateId == tplId }) {
                        applyTemplate(tpl)
                    }
                }
            }
        }

        Section(L10n.tr("accounts.sub.section.plan", default: "订阅详情")) {
            TextField(L10n.tr("accounts.editor.provider", default: "服务商 ID"), text: $planProviderId)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            TextField(L10n.tr("accounts.sub.plan_name", default: "订阅名称"), text: $planName)
            HStack {
                Text(L10n.tr("accounts.sub.monthly_fee_usd", default: "月费 (USD)"))
                Spacer()
                TextField("20.00", text: $planMonthlyFeeUsd)
                    .keyboardType(.decimalPad)
                    .multilineTextAlignment(.trailing)
                    .frame(width: 110)
            }
            Toggle(L10n.tr("accounts.editor.enabled", default: "启用监控"), isOn: $planEnabled)
        }

        Section(L10n.tr("accounts.sub.section.window", default: "配额周期")) {
            TextField(L10n.tr("accounts.sub.window_label", default: "周期名称"), text: $windowLabel)
            HStack {
                Text(L10n.tr("accounts.sub.window_hours", default: "周期时长 (小时)"))
                Spacer()
                TextField("5", text: $windowHours)
                    .keyboardType(.numberPad)
                    .multilineTextAlignment(.trailing)
                    .frame(width: 90)
            }
            Picker(L10n.tr("accounts.sub.window_unit", default: "计价单位"), selection: $windowUnit) {
                Text("USD").tag("micro_usd")
                Text("Tokens").tag("tokens")
            }
            .pickerStyle(.segmented)

            HStack {
                Text(windowUnit == "micro_usd" ? "上限 (USD)" : "上限 (Tokens)")
                Spacer()
                TextField(windowUnit == "micro_usd" ? "5.00" : "1000000", text: $windowLimit)
                    .keyboardType(.decimalPad)
                    .multilineTextAlignment(.trailing)
                    .frame(width: 110)
            }
        }
    }

    private func applyTemplate(_ tpl: SubscriptionPlanTemplateDTO) {
        planProviderId = tpl.providerId
        planName = tpl.planName
        let feeUsd = Double(tpl.monthlyFeeMicroUsd) / 1_000_000.0
        planMonthlyFeeUsd = String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), feeUsd)
        if let first = tpl.windows.first {
            windowLabel = TokenVaneFormatters.formatWindowLabel(first.label)
            windowHours = String(first.durationHours)
            windowUnit = first.unit
            if first.unit == "micro_usd" {
                windowLimit = String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), Double(first.limitValue) / 1_000_000.0)
            } else {
                windowLimit = String(first.limitValue)
            }
        }
        additionalWindows = Array(tpl.windows.dropFirst())
    }

    private func parseDisplayCurrencyToMicroUsd(_ raw: String) -> Int64? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let val = Double(trimmed), val.isFinite, val >= 0 else {
            return nil
        }
        let usd = store.currency.uppercased() == "CNY"
            ? val / TokenVaneFormatters.exchangeRate(from: store.usdToCnyRate)
            : val
        return Int64((usd * 1_000_000.0).rounded())
    }

    private func saveForm() async {
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        if kind == .payg {
            let trimmedName = paygName.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmedName.isEmpty else { return }
            let manualMicro = parseDisplayCurrencyToMicroUsd(paygManualBalance)
            let budgetMicro = parseDisplayCurrencyToMicroUsd(paygMonthlyBudget)
            let account = PaygAccountDTO(
                accountId: paygAccountId,
                providerId: paygProviderId,
                accountName: trimmedName,
                enabled: paygEnabled,
                manualBalanceMicroUsd: manualMicro,
                balanceAnchorMs: manualMicro != nil ? nowMs : nil,
                monthlyBudgetMicroUsd: budgetMicro,
                isAuto: false,
                updatedAtMs: nowMs
            )
            let trimmedKey = paygApiKey.trimmingCharacters(in: .whitespacesAndNewlines)
            // Blank keeps the saved key, except after switching providers: never send one vendor's key to another.
            let keepsSavedKey = isEditing && trimmedKey.isEmpty && paygProviderId == originalPaygProviderId
            let keyArg: String? = keepsSavedKey ? nil : trimmedKey
            if await store.upsertPaygAccount(account, apiKey: keyArg) {
                dismiss()
            }
        } else {
            let trimmedName = planName.trimmingCharacters(in: .whitespacesAndNewlines)
            let trimmedProvider = planProviderId.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmedName.isEmpty, !trimmedProvider.isEmpty else { return }
            let feeMicro = Int64(((Double(planMonthlyFeeUsd) ?? 0) * 1_000_000.0).rounded())
            let hours = max(1, Int64(windowHours) ?? 5)
            let rawLimit = Double(windowLimit) ?? 0
            let limitVal: Int64 = windowUnit == "micro_usd"
                ? Int64((rawLimit * 1_000_000.0).rounded())
                : Int64(rawLimit.rounded())

            let primaryWin = SubscriptionWindowRuleDTO(
                windowId: "\(hours)h",
                label: windowLabel.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "\(hours)h" : windowLabel,
                durationHours: hours,
                rolling: true,
                unit: windowUnit,
                limitValue: max(1, limitVal)
            )
            let plan = SubscriptionPlanDTO(
                planId: planId,
                providerId: trimmedProvider,
                planName: trimmedName,
                enabled: planEnabled,
                monthlyFeeMicroUsd: max(0, feeMicro),
                windows: [primaryWin] + additionalWindows,
                isUserConfigured: true,
                autoSource: nil,
                updatedAtMs: nowMs
            )
            if await store.upsertSubscriptionPlan(plan) {
                dismiss()
            }
        }
    }
}
