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
    // Kept with the draft: the list behind this sheet keeps refreshing, and with it the balance passed in.
    @State private var originalPaygProviderId: String
    @State private var paygName: String
    @State private var paygApiKey = ""
    @State private var paygManualBalance = ""
    @State private var paygMonthlyBudget = ""
    @State private var paygEnabled: Bool
    @State private var originalPayg: PaygAccountDTO?
    @State private var originalBalance: String
    @State private var originalBudget: String

    @State private var problem: String?
    @State private var saving = false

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
            guard let microUsd else { return "" }
            let usd = Double(max(0, microUsd)) / 1_000_000.0
            let display = store.currency.uppercased() == "CNY" ? usd * rate : usd
            return String(format: "%.2f", locale: Locale(identifier: "en_US_POSIX"), display)
        }

        _paygAccountId = State(initialValue: editingPayg?.accountId ?? "payg_\(UUID().uuidString.prefix(8).lowercased())")
        let initialPaygProvider = editingPayg?.providerId ?? "deepseek_harness"
        _paygProviderId = State(initialValue: initialPaygProvider)
        _originalPaygProviderId = State(initialValue: initialPaygProvider)
        _paygName = State(initialValue: editingPayg?.accountName ?? L10n.trFormat("accounts.payg.default_name", default: "%@ 账户", TokenVaneFormatters.providerDisplayName(initialPaygProvider)))
        _originalPayg = State(initialValue: editingPayg)
        // The field asks for the current balance, so start from what is left rather than the amount once typed.
        let remaining = store.paygAccounts.first { $0.account.accountId == editingPayg?.accountId }?.remainingManualBalanceMicroUsd
        let balance = toInputAmount(editingPayg?.manualBalanceMicroUsd == nil ? nil : remaining ?? editingPayg?.manualBalanceMicroUsd)
        let budget = toInputAmount(editingPayg?.monthlyBudgetMicroUsd)
        _originalBalance = State(initialValue: balance)
        _originalBudget = State(initialValue: budget)
        _paygManualBalance = State(initialValue: balance)
        _paygMonthlyBudget = State(initialValue: budget)
        _paygEnabled = State(initialValue: editingPayg?.enabled ?? true)

        _planId = State(initialValue: editingPlan?.planId ?? "sub_\(UUID().uuidString.prefix(8).lowercased())")
        _planProviderId = State(initialValue: editingPlan?.providerId ?? "claude_code")
        _planName = State(initialValue: editingPlan?.planName ?? "Claude Pro")
        _planMonthlyFeeUsd = State(initialValue: AmountInput.text(editingPlan?.monthlyFeeMicroUsd ?? 20_000_000))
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
        _windowLimit = State(initialValue: Self.limitText(firstWin))
        _additionalWindows = State(initialValue: Array((editingPlan?.windows ?? []).dropFirst()))
    }

    var body: some View {
        NavigationStack {
            Form {
                if let problem {
                    Text(problem)
                        .foregroundStyle(SemanticColors.textDanger)
                        .accessibilityIdentifier("accounts.editor.problem")
                }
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
                    .disabled(saving)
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
        planMonthlyFeeUsd = AmountInput.text(tpl.monthlyFeeMicroUsd)
        if let first = tpl.windows.first {
            windowLabel = TokenVaneFormatters.formatWindowLabel(first.label)
            windowHours = String(first.durationHours)
            windowUnit = first.unit
            windowLimit = Self.limitText(first)
        }
        additionalWindows = Array(tpl.windows.dropFirst())
    }

    private static func limitText(_ window: SubscriptionWindowRuleDTO) -> String {
        window.unit == "micro_usd" ? AmountInput.text(window.limitValue) : String(window.limitValue)
    }

    private struct FormError: Error {
        let message: String
    }

    /// Reads one field, naming it when its content is not a usable number.
    private func read<T>(_ field: String, _ parse: () throws -> T) throws -> T {
        do { return try parse() } catch {
            throw FormError(message: L10n.trFormat("form.invalid_number", default: "「%@」不是有效的数字", field))
        }
    }

    private func required(_ text: String, _ field: String) throws -> String {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { throw FormError(message: L10n.trFormat("form.required", default: "请填写「%@」", field)) }
        return trimmed
    }

    private func saveForm() async {
        guard !saving else { return }
        saving = true
        defer { saving = false }
        do {
            let saved = kind == .payg ? try await savePayg() : try await savePlan()
            if saved {
                dismiss()
            } else {
                problem = store.lastErrorMessage ?? L10n.tr("pairing.status.save_failed", default: "保存失败")
            }
        } catch let error as FormError {
            problem = error.message
        } catch {
            problem = error.localizedDescription
        }
    }

    private func savePayg() async throws -> Bool {
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        let name = try required(paygName, L10n.tr("accounts.editor.name", default: "账户备注名称"))
        let rate = store.currency.uppercased() == "CNY" ? TokenVaneFormatters.exchangeRate(from: store.usdToCnyRate) : 1
        let sameProvider = paygProviderId == originalPaygProviderId
        // Spending counts from the moment a balance is entered, so an untouched one keeps its amount and start.
        let keepsBalance = isEditing && sameProvider && paygManualBalance == originalBalance
        let balance = keepsBalance ? originalPayg?.manualBalanceMicroUsd
            : try read(L10n.trFormat("accounts.payg.manual_balance", default: "当前余额 (%@)", store.currency)) {
                try AmountInput.micro(paygManualBalance, perUsd: rate)
            }
        let budget = isEditing && paygMonthlyBudget == originalBudget ? originalPayg?.monthlyBudgetMicroUsd
            : try read(L10n.trFormat("accounts.payg.monthly_budget", default: "月预算预警 (%@)", store.currency)) {
                try AmountInput.micro(paygMonthlyBudget, perUsd: rate)
            }
        let account = PaygAccountDTO(
            accountId: paygAccountId,
            providerId: paygProviderId,
            accountName: name,
            enabled: paygEnabled,
            manualBalanceMicroUsd: balance,
            balanceAnchorMs: keepsBalance ? originalPayg?.balanceAnchorMs : balance != nil ? nowMs : nil,
            monthlyBudgetMicroUsd: budget,
            isAuto: false,
            updatedAtMs: nowMs
        )
        let key = paygApiKey.trimmingCharacters(in: .whitespacesAndNewlines)
        // Blank keeps the saved key, except after switching providers: never send one vendor's key to another.
        return await store.upsertPaygAccount(account, apiKey: isEditing && key.isEmpty && sameProvider ? nil : key)
    }

    private func savePlan() async throws -> Bool {
        let provider = try required(planProviderId, L10n.tr("accounts.editor.provider", default: "服务商"))
        let name = try required(planName, L10n.tr("accounts.sub.plan_name", default: "订阅名称"))
        let fee = try read(L10n.tr("accounts.sub.monthly_fee_usd", default: "月费 (USD)")) {
            try AmountInput.micro(planMonthlyFeeUsd) ?? 0
        }
        let hours = try read(L10n.tr("accounts.sub.window_hours", default: "周期时长 (小时)")) {
            guard let hours = Int64(windowHours.trimmingCharacters(in: .whitespacesAndNewlines)), (1...100_000).contains(hours)
            else { throw AmountInput.Invalid() }
            return hours
        }
        let limit = try read(L10n.trFormat("accounts.sub.window_limit", default: "上限（%@）", windowUnit == "micro_usd" ? "USD" : "Tokens")) {
            windowUnit == "micro_usd"
                ? try AmountInput.micro(windowLimit) ?? 0
                : Int64((try AmountInput.value(windowLimit, maximum: 1e15) ?? 0).rounded())
        }
        let window = SubscriptionWindowRuleDTO(
            windowId: "\(hours)h",
            label: windowLabel.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "\(hours)h" : windowLabel,
            durationHours: hours,
            rolling: true,
            unit: windowUnit,
            limitValue: max(1, limit)
        )
        return await store.upsertSubscriptionPlan(SubscriptionPlanDTO(
            planId: planId,
            providerId: provider,
            planName: name,
            enabled: planEnabled,
            monthlyFeeMicroUsd: fee,
            windows: [window] + additionalWindows,
            isUserConfigured: true,
            autoSource: nil,
            updatedAtMs: Int64(Date().timeIntervalSince1970 * 1000)
        ))
    }
}
