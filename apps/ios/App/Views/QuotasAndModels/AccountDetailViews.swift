import SwiftUI

/// The one line an API account gets in the list: its balance, or what is left of its budget.
struct PaygSummary {
    let title: String
    let providerId: String
    let enabled: Bool
    let value: String
    let note: String
    let isWarning: Bool

    var row: ValueRow {
        ValueRow(
            title: title,
            detail: note,
            detailColor: isWarning ? SemanticColors.textWarning : SemanticColors.textSecondary,
            value: value,
            dot: enabled ? TokenVaneFormatters.providerColor(providerId) : Color.secondary.opacity(0.5)
        )
    }
}

extension AppStore {
    func balance(_ micro: Int64?, in currency: String) -> String {
        TokenVaneFormatters.formatBalanceAmount(micro: micro, balCurrency: currency, displayCurrency: self.currency, rateString: usdToCnyRate)
    }

    func hasSavedKey(_ account: PaygAccountDTO) -> Bool {
        hasSavedPaygKey(for: account)
    }

    func isKeyRejected(_ account: PaygAccountDTO) -> Bool {
        // Check the in-memory rejected set first so non-rejected accounts skip Keychain lookup completely.
        rejectedPaygKeyAccountIds.contains(account.accountId) && hasSavedKey(account)
    }

    func summary(of status: PaygAccountStatusDTO) -> PaygSummary {
        let account = status.account
        let rejected = isKeyRejected(account)
        let (value, note) = balanceLine(
            official: status.officialBalance.map { balance($0.totalBalanceMicro, in: $0.currency) },
            fetchedAtMs: status.officialBalance?.fetchedAtMs,
            manual: status.remainingManualBalanceMicroUsd,
            budget: account.monthlyBudgetMicroUsd,
            spent: accountsAreFrom(.month) ? status.monthCostMicroUsd : nil,
            fallback: TokenVaneFormatters.providerDisplayName(account.providerId)
        )
        var text = note
        if rejected {
            text = status.officialBalance.map {
                L10n.trFormat("quotas.payg.key_rejected_since", default: "密钥已失效，余额截至 %@",
                              TokenVaneFormatters.formatBucketTimestamp($0.fetchedAtMs, isDateOnly: true))
            } ?? L10n.tr("quotas.payg.key_rejected", default: "密钥已失效")
        } else if !account.enabled {
            text = L10n.tr("quotas.status.paused", default: "已停用")
        }
        return PaygSummary(title: account.accountName, providerId: account.providerId, enabled: account.enabled,
                           value: value, note: text, isWarning: rejected)
    }

    func summary(of remote: RemotePaygSnapshotDTO) -> PaygSummary {
        let (value, note) = balanceLine(
            official: remote.officialCurrency.map { balance(remote.totalBalanceMicro, in: $0) },
            fetchedAtMs: remote.fetchedAtMs ?? remote.updatedAtMs,
            manual: remote.remainingManualBalanceMicroUsd,
            budget: remote.monthlyBudgetMicroUsd,
            spent: isCurrent(.month, countedAt: remote.countedAt) ? remote.monthCostMicroUsd : nil,
            fallback: TokenVaneFormatters.providerDisplayName(remote.providerId)
        )
        return PaygSummary(title: remote.accountName, providerId: remote.providerId, enabled: remote.enabled, value: value,
                           note: remote.enabled ? note : L10n.tr("quotas.status.paused", default: "已停用"), isWarning: false)
    }

    private func balanceLine(
        official: String?, fetchedAtMs: Int64?, manual: Int64?, budget: Int64?, spent: Int64?, fallback: String
    ) -> (String, String) {
        if let official {
            return (official, L10n.trFormat("quotas.payg.updated", default: "%@更新", TokenVaneFormatters.formatRelativeSync(atMs: fetchedAtMs)))
        }
        if let manual { return (money(manual), L10n.tr("quotas.payg.manual_remaining", default: "预充剩余")) }
        if let budget, budget > 0 {
            return (spent.map { money(max(0, budget - $0)) } ?? "—", L10n.tr("quotas.payg.badge.budget", default: "月度预算剩余"))
        }
        return ("—", fallback)
    }
}

private extension RemotePaygSnapshotDTO {
    /// When the other device added up the spending. Its day and month may be over by now.
    var countedAt: Date { Date(timeIntervalSince1970: Double(updatedAtMs) / 1000) }

    /// The currency of a balance the provider reported, or nil when there is none.
    var officialCurrency: String? {
        guard let currency, currency.uppercased() == "CREDITS_UNLIMITED" || totalBalanceMicro != nil else { return nil }
        return currency
    }
}

private struct BudgetCard: View {
    let store: AppStore
    let budget: Int64
    /// Nil while this month's spending is unknown.
    let spent: Int64?

    private var usedPercent: Double { max(0, Double(spent ?? 0) / Double(budget) * 100) }

    var body: some View {
        PageSection(L10n.tr("accounts.budget", default: "月度预算")) {
            CardList {
                VStack(alignment: .leading, spacing: 11) {
                    ValueRow(
                        title: L10n.tr("accounts.budget_left", default: "剩余"),
                        detail: L10n.trFormat("accounts.budget_total", default: "预算 %@", store.money(budget)),
                        value: spent.map { store.money(max(0, budget - $0)) } ?? "—",
                        valueColor: TokenVaneFormatters.quotaTextColor(usedPercent: usedPercent, normal: .primary)
                    )
                    if spent != nil {
                        LinearProgressStrip(
                            progressPercent: TokenVaneFormatters.remainingPercent(fromUsed: usedPercent),
                            tint: TokenVaneFormatters.quotaSeverityColor(usedPercent: usedPercent)
                        )
                        .padding(.bottom, 14)
                        .accessibilityHidden(true)
                    }
                }
            }
        }
    }
}

private struct SpendingCard: View {
    let today: String
    let month: String

    var body: some View {
        PageSection(L10n.tr("accounts.spending", default: "等效费用")) {
            CardList {
                ValueRow(title: L10n.tr("range.today", default: "今日"), value: today)
                ValueRow(title: L10n.tr("range.month", default: "本月"), value: month)
            }
        }
    }
}

private struct DeleteRow: View {
    let title: String
    let action: () async -> Bool
    @Environment(\.dismiss) private var dismiss
    @State private var confirming = false

    var body: some View {
        CardList {
            Button { confirming = true } label: {
                Text(title)
                    .foregroundStyle(SemanticColors.textDanger)
                    .frame(maxWidth: .infinity, minHeight: 56)
                    .contentShape(Rectangle())
            }
            .buttonStyle(RowButtonStyle())
        }
        .confirmationDialog(title, isPresented: $confirming, titleVisibility: .visible) {
            Button(L10n.tr("common.delete", default: "删除"), role: .destructive) {
                Task { if await action() { dismiss() } }
            }
        }
    }
}

private struct AccountHeadline: View {
    let summary: PaygSummary
    let subtitle: String

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(subtitle)
                .foregroundStyle(SemanticColors.textSecondary)
            Headline(value: summary.value)
            Text(summary.note)
                .foregroundStyle(summary.isWarning ? SemanticColors.textWarning : SemanticColors.textSecondary)
        }
        .font(.subheadline)
    }
}

struct LocalPaygDetail: View {
    let store: AppStore
    let status: PaygAccountStatusDTO
    @State private var editing = false

    private static let refreshableProviders: Set<String> = ["kimi_code", "deepseek_harness", "qcode", "minimax_code"]

    var body: some View {
        let current = store.paygAccounts.first { $0.id == status.id } ?? status
        let account = current.account
        if let devId = store.selectedDeviceId, devId != store.bootstrap?.viewerDeviceId {
            let viewerId = store.bootstrap?.viewerDeviceId ?? ""
            let viewerRowId = "\(viewerId)::\(account.accountId)"
            let mergedGroup = store.bootstrap?.mergedPaygAccounts.first { $0.memberIds.contains(viewerRowId) }
            if (current.sharedDeviceIds ?? []).contains(devId),
               let group = mergedGroup,
               let scopedRemote = store.bootstrap?.remotePaygAccounts.first(where: {
                   $0.deviceId == devId && group.memberIds.contains($0.id)
               }) {
                RemotePaygDetail(store: store, account: scopedRemote)
            } else {
                UnavailablePaygScopeView(store: store, title: account.accountName)
            }
        } else {
            localBody(current: current, account: account)
        }
    }

    @ViewBuilder
    private func localBody(current: PaygAccountStatusDTO, account: PaygAccountDTO) -> some View {
        let refreshing = store.refreshingPaygAccountIds.contains(account.accountId)
        PageScroll(store: store) {
            if let error = store.lastErrorMessage {
                Text(error).font(.footnote).foregroundStyle(SemanticColors.textDanger)
            }
            let subtitle: String = {
                let provider = TokenVaneFormatters.providerDisplayName(account.providerId)
                if store.selectedDeviceId == nil,
                   account.enabled,
                   let shared = current.sharedDevices,
                   !shared.isEmpty {
                    let sharedText = L10n.trFormat("quotas.local.shared", default: "与 %@ 同账号", shared.joined(separator: "、"))
                    return "\(provider) · \(sharedText)"
                }
                return provider
            }()
            AccountHeadline(summary: store.summary(of: current), subtitle: subtitle)

            CardList {
                if Self.refreshableProviders.contains(account.providerId) && store.hasSavedKey(account) {
                    Button { Task { _ = await store.refreshPaygBalance(account) } } label: {
                        ValueRow(
                            title: L10n.tr("quotas.payg.refresh", default: "刷新余额"),
                            value: refreshing ? L10n.tr("quotas.payg.refreshing", default: "正在刷新…") : "",
                            quiet: true,
                            icon: "arrow.clockwise"
                        )
                    }
                    .disabled(refreshing)
                }
                Button { editing = true } label: {
                    ValueRow(
                        title: store.isKeyRejected(account)
                            ? L10n.tr("quotas.payg.update_key", default: "更新密钥")
                            : L10n.tr("accounts.editor.edit_title", default: "编辑账户"),
                        icon: store.isKeyRejected(account) ? "key" : "pencil",
                        chevron: true
                    )
                }
            }
            .buttonStyle(RowButtonStyle())

            if let budget = account.monthlyBudgetMicroUsd, budget > 0 {
                BudgetCard(store: store, budget: budget,
                           spent: store.accountsAreFrom(.month) ? current.monthCostMicroUsd : nil)
            }
            if let balance = current.officialBalance {
                BalanceParts(store: store, currency: balance.currency, granted: balance.grantedBalanceMicro,
                             toppedUp: balance.toppedUpBalanceMicro, manual: current.remainingManualBalanceMicroUsd)
            }
            SpendingCard(today: store.accountToday(current.todayCostMicroUsd, store.money(current.todayCostMicroUsd)),
                         month: store.accountsAreFrom(.month) ? store.money(current.monthCostMicroUsd) : "—")
            DeleteRow(title: L10n.tr("accounts.delete_account", default: "删除账户")) {
                await store.deletePaygAccount(accountId: account.accountId)
            }
        }
        .navigationTitle(account.accountName)
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: $editing) {
            AccountEditorSheet(store: store, initialKind: .payg, editingPayg: account, editingPlan: nil)
        }
    }
}

private struct BalanceParts: View {
    let store: AppStore
    let currency: String
    let granted: Int64?
    let toppedUp: Int64?
    let manual: Int64?

    var body: some View {
        if granted != nil || toppedUp != nil || manual != nil {
            PageSection(L10n.tr("accounts.balance_parts", default: "余额构成")) {
                CardList {
                    if let granted {
                        ValueRow(title: L10n.tr("quotas.payg.granted", default: "赠金"), value: store.balance(granted, in: currency))
                    }
                    if let toppedUp {
                        ValueRow(title: L10n.tr("quotas.payg.topped_up", default: "充值"), value: store.balance(toppedUp, in: currency))
                    }
                    if let manual {
                        ValueRow(title: L10n.tr("quotas.payg.manual_remaining", default: "预充剩余"), value: store.money(manual),
                                 valueColor: manual <= 0 ? SemanticColors.textDanger : .primary)
                    }
                }
            }
        }
    }
}

private struct UnavailablePaygScopeView: View {
    let store: AppStore
    let title: String

    var body: some View {
        PageScroll(store: store) {
            EmptyPage(
                icon: "creditcard",
                title: L10n.tr("accounts.unavailable.title", default: "当前筛选范围内无此账户"),
                message: L10n.tr("accounts.unavailable.message", default: "该账户不在所选设备上，或对应账号已变更。")
            ) {
                EmptyView()
            }
        }
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
    }
}

struct RemotePaygDetail: View {
    let store: AppStore
    let account: RemotePaygSnapshotDTO

    private var currentAccount: RemotePaygSnapshotDTO? {
        guard let boot = store.bootstrap else { return account }
        return boot.resolveRemotePaygDetail(account, selectedDeviceId: store.selectedDeviceId)
    }

    var body: some View {
        if let current = currentAccount {
            detailBody(current)
        } else {
            UnavailablePaygScopeView(store: store, title: account.accountName)
        }
    }

    @ViewBuilder
    private func detailBody(_ current: RemotePaygSnapshotDTO) -> some View {
        let countedToday = store.isCurrent(.day, countedAt: current.countedAt)
        let countedThisMonth = store.isCurrent(.month, countedAt: current.countedAt)
        PageScroll(store: store) {
            AccountHeadline(
                summary: store.summary(of: current),
                subtitle: "\(TokenVaneFormatters.providerDisplayName(current.providerId)) · \(current.deviceDisplayName)"
            )
            if let budget = current.monthlyBudgetMicroUsd, budget > 0 {
                BudgetCard(store: store, budget: budget, spent: countedThisMonth ? current.monthCostMicroUsd : nil)
            }
            if let currency = current.officialCurrency {
                BalanceParts(store: store, currency: currency, granted: current.grantedBalanceMicro,
                             toppedUp: current.toppedUpBalanceMicro, manual: current.remainingManualBalanceMicroUsd)
            }
            SpendingCard(today: countedToday ? store.money(current.todayCostMicroUsd) : "—",
                         month: countedThisMonth ? store.money(current.monthCostMicroUsd) : "—")
            if !countedToday {
                Text(L10n.trFormat("accounts.remote_counted_at", default: "%@ 最近一次统计是 %@，今天的费用要等它同步。",
                                   current.deviceDisplayName,
                                   TokenVaneFormatters.formatBucketTimestamp(current.updatedAtMs, isDateOnly: false)))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            }
            if current.memberIds.count > 1 {
                Text(L10n.trFormat("accounts.remote_shared_hint", default: "这个账户由 %@ 同账号同步，显示最新读数。", current.deviceDisplayName))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            } else {
                Text(L10n.trFormat("accounts.remote_hint", default: "这个账户由 %@ 同步，请在那台电脑上修改。", current.deviceDisplayName))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            }
        }
        .navigationTitle(current.accountName)
        .navigationBarTitleDisplayMode(.inline)
    }
}

struct LocalPlanDetail: View {
    let store: AppStore
    let status: SubscriptionPlanStatusDTO
    @State private var editing = false

    var body: some View {
        let current = store.localSubscriptions.first { $0.id == status.id } ?? status
        let plan = current.plan
        let shared = current.isListed(onDevice: store.selectedDeviceId)
        PageScroll(store: store) {
            if let error = store.lastErrorMessage {
                Text(error).font(.footnote).foregroundStyle(SemanticColors.textDanger)
            }
            CardList {
                Toggle(isOn: Binding(
                    get: { plan.enabled },
                    set: { next in Task { _ = await store.setSubscriptionPlanEnabled(planId: plan.planId, enabled: next) } }
                )) {
                    Text(L10n.tr("accounts.editor.enabled", default: "启用追踪"))
                }
                .frame(minHeight: 56)
                tierRow(plan)
                ValueRow(title: L10n.tr("quotas.fee", default: "月费"), value: store.money(plan.monthlyFeeMicroUsd))
                Button { editing = true } label: {
                    ValueRow(title: L10n.tr("accounts.edit_plan", default: "编辑计划"), chevron: true)
                }
                .buttonStyle(RowButtonStyle())
            }

            if shared {
                Text(L10n.trFormat("quotas.local.shared_long", default: "与 %@ 使用同一账号，余量显示在那台设备的计划里。",
                                   (current.sharedDevices ?? []).joined(separator: "、")))
                    .font(.footnote)
                    .foregroundStyle(SemanticColors.textSecondary)
            } else if !current.windows.isEmpty {
                PageSection(L10n.tr("overview.quotas.title", default: "订阅余量")) {
                    CardList {
                        ForEach(current.windows) { window in
                            QuotaMeter(
                                title: TokenVaneFormatters.windowTitle(window.label),
                                usedPercent: window.usedPercent,
                                resetsAtMs: window.resetsAtMs,
                                estimated: window.source == "local_estimation"
                            )
                        }
                    }
                }
            }

            PageSection(L10n.tr("range.month", default: "本月")) {
                CardList {
                    ValueRow(title: "Token", value: store.accountsAreFrom(.month) ? TokenVaneFormatters.formatCompactTokens(current.monthTokens) : "—")
                    ValueRow(title: L10n.tr("models.sort.cost", default: "等效费用"),
                             value: store.accountsAreFrom(.month) ? store.money(current.monthCostMicroUsd) : "—")
                }
            }

            DeleteRow(title: L10n.tr("accounts.delete_plan", default: "删除计划")) {
                await store.deleteSubscriptionPlan(planId: plan.planId)
            }
        }
        .navigationTitle(plan.planName)
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: $editing) {
            AccountEditorSheet(store: store, initialKind: .subscription, editingPayg: nil, editingPlan: plan)
        }
    }

    @ViewBuilder
    private func tierRow(_ plan: SubscriptionPlanDTO) -> some View {
        let tiers = store.subscriptionTemplates.filter { $0.providerId.caseInsensitiveCompare(plan.providerId) == .orderedSame }
        if !tiers.isEmpty {
            Menu {
                ForEach(tiers) { tier in
                    let title = "\(tier.planName) · \(store.money(tier.monthlyFeeMicroUsd))"
                    Button { select(tier, for: plan) } label: {
                        if tier.planName == plan.planName && tier.monthlyFeeMicroUsd == plan.monthlyFeeMicroUsd {
                            Label(title, systemImage: "checkmark")
                        } else {
                            Text(title)
                        }
                    }
                }
                Divider()
                Button(L10n.tr("quotas.tier.custom", default: "自定义档位…")) { editing = true }
            } label: {
                ValueRow(title: L10n.tr("quotas.tier.picker", default: "档位"), value: plan.planName, quiet: true, chevron: true)
            }
            .buttonStyle(RowButtonStyle())
        }
    }

    private func select(_ tier: SubscriptionPlanTemplateDTO, for plan: SubscriptionPlanDTO) {
        let updated = SubscriptionPlanDTO(
            planId: plan.planId,
            providerId: plan.providerId,
            planName: tier.planName,
            enabled: plan.enabled,
            monthlyFeeMicroUsd: tier.monthlyFeeMicroUsd,
            windows: plan.windows.isEmpty ? tier.windows : plan.windows,
            isUserConfigured: true,
            autoSource: plan.autoSource,
            updatedAtMs: Int64(Date().timeIntervalSince1970 * 1000)
        )
        Task { _ = await store.upsertSubscriptionPlan(updated) }
    }
}

/// Why a Live Activity could not start or stop, with the way to fix it.
struct LiveActivityFeedbackCard: View {
    @Environment(\.openURL) private var openURL
    let store: AppStore

    var body: some View {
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
}

/// One quota window: what is left, where the number comes from, and the Live Activity switch.
struct QuotaWindowDetailSheet: View {
    @Environment(\.dismiss) private var dismiss
    let store: AppStore
    let subscription: RemoteSubscriptionSnapshotDTO

    var body: some View {
        let isPinned = store.isLiveActivityPinned(subscription)
        let window = TokenVaneFormatters.windowTitle(subscription.windowLabel)
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 24) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(window)
                            .font(.subheadline)
                            .foregroundStyle(SemanticColors.textSecondary)
                        Headline(value: TokenVaneFormatters.formatRemainingPercent(fromUsed: subscription.usedPercent, decimals: 1))
                            .foregroundStyle(TokenVaneFormatters.quotaTextColor(usedPercent: subscription.usedPercent, normal: .primary))
                        LinearProgressStrip(
                            progressPercent: TokenVaneFormatters.remainingPercent(fromUsed: subscription.usedPercent),
                            tint: TokenVaneFormatters.quotaSeverityColor(usedPercent: subscription.usedPercent)
                        )
                        .accessibilityHidden(true)
                    }

                    Button {
                        Task {
                            await store.toggleLiveActivityWatch(for: subscription)
                            // Stay open to explain why it did not work.
                            if store.liveActivityFeedback == nil { dismiss() }
                        }
                    } label: {
                        if isPinned {
                            Text(L10n.tr("quota.detail.stop_watch", default: "停止灵动岛显示"))
                                .font(.body.weight(.semibold))
                                .foregroundStyle(SemanticColors.textDanger)
                                .frame(maxWidth: .infinity, minHeight: 50)
                                .background(SemanticColors.surfaceCard, in: Capsule(style: .continuous))
                        } else {
                            FilledButtonLabel(title: L10n.tr("quota.detail.start_watch", default: "在灵动岛实时显示"), wide: true)
                        }
                    }
                    .buttonStyle(LiquidPressButtonStyle())

                    LiveActivityFeedbackCard(store: store)

                    CardList {
                        HStack {
                            Text(L10n.tr("quota.detail.reset", default: "重置时间"))
                            Spacer(minLength: 12)
                            QuotaCountdownText(
                                resetsAtMs: subscription.resetsAtMs,
                                activeSuffix: L10n.tr("quota.reset_suffix", default: "后重置")
                            )
                            .fontWeight(.semibold)
                            .monospacedDigit()
                        }
                        .frame(minHeight: 56)
                        ValueRow(title: L10n.tr("quota.detail.source", default: "数据来源"),
                                 value: subscription.isEstimated
                                    ? L10n.tr("overview.quotas.source.estimated", default: "估算")
                                    : L10n.tr("overview.quotas.source.official", default: "官方"))
                        ValueRow(title: L10n.tr("quota.detail.provider", default: "服务商"),
                                 value: TokenVaneFormatters.providerDisplayName(subscription.providerId))
                        ValueRow(title: L10n.tr("quota.detail.device", default: "所属设备"), value: subscription.deviceDisplayName)
                        if subscription.monthlyFeeMicroUsd > 0 {
                            ValueRow(title: L10n.tr("quotas.fee", default: "月费"), value: store.money(subscription.monthlyFeeMicroUsd))
                        }
                    }
                }
                .padding(20)
            }
            .background(SemanticColors.surfaceCanvas)
            .navigationTitle(subscription.planName)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("common.done", default: "完成")) { dismiss() }
                }
            }
        }
        .onAppear { store.dismissLiveActivityFeedback() }
        .onDisappear { store.dismissLiveActivityFeedback() }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
    }
}
