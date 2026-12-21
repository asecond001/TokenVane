import SwiftUI

enum AccountModalKind: String, CaseIterable, Identifiable {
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

struct AccountEditorSheet: View {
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
        _paygName = State(initialValue: editingPayg?.accountName ?? L10n.trFormat("accounts.payg.default_name", default: "%@ 账户", TokenVaneFormatters.providerDisplayName(initialPaygProvider)))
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
                    paygName = L10n.trFormat("accounts.payg.default_name", default: "%@ 账户", TokenVaneFormatters.providerDisplayName(newPid))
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
            TextField(L10n.tr("accounts.editor.provider", default: "服务商"), text: $planProviderId)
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
            Toggle(L10n.tr("accounts.editor.enabled", default: "启用追踪"), isOn: $planEnabled)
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
                Text(L10n.trFormat("accounts.sub.window_limit", default: "上限（%@）", windowUnit == "micro_usd" ? "USD" : "Tokens"))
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
