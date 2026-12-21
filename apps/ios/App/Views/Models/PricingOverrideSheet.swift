import SwiftUI

struct PricingOverrideDraft: Identifiable {
    let id = UUID()
    var isEditingExistingOverride: Bool
    var modelPattern: String
    var providerId: String
    var inputUsd: String
    var outputUsd: String
    var cacheReadUsd: String
    var cacheWriteUsd: String
    var reasoningUsd: String

    static func empty(defaultProvider: String) -> PricingOverrideDraft {
        PricingOverrideDraft(
            isEditingExistingOverride: false,
            modelPattern: "",
            providerId: defaultProvider,
            inputUsd: "3.0",
            outputUsd: "15.0",
            cacheReadUsd: "0.3",
            cacheWriteUsd: "3.75",
            reasoningUsd: "15.0"
        )
    }

    static func from(entry: ModelPricingEntryDTO) -> PricingOverrideDraft {
        PricingOverrideDraft(
            isEditingExistingOverride: entry.isUserOverride,
            modelPattern: entry.modelPattern,
            providerId: entry.providerId,
            inputUsd: formatRate(entry.inputPerMMicroUsd),
            outputUsd: formatRate(entry.outputPerMMicroUsd),
            cacheReadUsd: formatRate(entry.cacheReadPerMMicroUsd),
            cacheWriteUsd: formatRate(entry.cacheWritePerMMicroUsd),
            reasoningUsd: formatRate(entry.reasoningPerMMicroUsd)
        )
    }

    static func from(row: ModelStatRowDTO) -> PricingOverrideDraft {
        if let eff = row.effectivePricing {
            return from(entry: eff)
        }
        return PricingOverrideDraft(
            isEditingExistingOverride: false,
            modelPattern: row.modelId,
            providerId: row.providerId,
            inputUsd: "0",
            outputUsd: "0",
            cacheReadUsd: "0",
            cacheWriteUsd: "0",
            reasoningUsd: "0"
        )
    }

    private static func formatRate(_ micro: Int64) -> String {
        String(format: "%.4g", locale: Locale(identifier: "en_US_POSIX"), Double(micro) / 1_000_000.0)
    }
}

struct ModelPricingOverrideSheet: View {
    @Environment(\.dismiss) private var dismiss
    @State var draft: PricingOverrideDraft
    let onSave: @MainActor (ModelPricingEntryDTO) async -> Bool
    let onDelete: @MainActor (String) async -> Bool

    var body: some View {
        NavigationStack {
            Form {
                Section(L10n.tr("models.override.target", default: "模型匹配规则")) {
                    TextField(L10n.tr("models.override.pattern_placeholder", default: "模型名或前缀 (如 claude-sonnet-4-5)"), text: $draft.modelPattern)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField(L10n.tr("models.override.provider", default: "服务商 ID"), text: $draft.providerId)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                }

                Section(L10n.tr("models.override.rates_usd_per_m", default: "USD / 1M Tokens 单价")) {
                    rateField(L10n.tr("tokens.input", default: "输入"), text: $draft.inputUsd)
                    rateField(L10n.tr("tokens.output", default: "输出"), text: $draft.outputUsd)
                    rateField(L10n.tr("tokens.cache_read", default: "缓存读取"), text: $draft.cacheReadUsd)
                    rateField(L10n.tr("tokens.cache_write", default: "缓存写入"), text: $draft.cacheWriteUsd)
                    rateField(L10n.tr("tokens.reasoning", default: "推理"), text: $draft.reasoningUsd)
                }

                if draft.isEditingExistingOverride {
                    Section {
                        Button(role: .destructive) {
                            let pattern = draft.modelPattern
                            Task {
                                if await onDelete(pattern) {
                                    dismiss()
                                }
                            }
                        } label: {
                            Text(L10n.tr("models.override.delete", default: "恢复目录默认价格"))
                        }
                    }
                }
            }
            .navigationTitle(L10n.tr("models.override.title", default: "自定义模型单价"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(L10n.tr("pairing.alert.cancel", default: "取消")) {
                        dismiss()
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L10n.tr("common.save", default: "保存")) {
                        Task { await submit() }
                    }
                    .disabled(draft.modelPattern.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
        }
    }

    private func rateField(_ title: String, text: Binding<String>) -> some View {
        HStack {
            Text(title)
            Spacer()
            TextField("0", text: text)
                .keyboardType(.decimalPad)
                .multilineTextAlignment(.trailing)
                .frame(width: 96)
        }
    }

    private func submit() async {
        let pattern = draft.modelPattern.trimmingCharacters(in: .whitespacesAndNewlines)
        let provider = draft.providerId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !pattern.isEmpty else { return }

        func toMicro(_ raw: String) -> Int64 {
            let val = Double(raw.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 0
            return Int64(max(0, (val * 1_000_000.0).rounded()))
        }

        let entry = ModelPricingEntryDTO(
            modelPattern: pattern,
            providerId: provider.isEmpty ? "claude_code" : provider,
            inputPerMMicroUsd: toMicro(draft.inputUsd),
            outputPerMMicroUsd: toMicro(draft.outputUsd),
            cacheReadPerMMicroUsd: toMicro(draft.cacheReadUsd),
            cacheWritePerMMicroUsd: toMicro(draft.cacheWriteUsd),
            reasoningPerMMicroUsd: toMicro(draft.reasoningUsd),
            isUserOverride: true,
            effectiveFrom: TokenVaneFormatters.formatDayKey(Date())
        )
        if await onSave(entry) {
            dismiss()
        }
    }
}
