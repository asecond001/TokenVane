import Foundation

/// Typed money and limits, stored as millionths. Anything unreadable is an error the form can show, never a silent zero.
enum AmountInput {
    struct Invalid: Error {}

    /// Far above any real price or balance, far below what overflows once multiplied.
    static let maximum = 1_000_000_000.0

    /// Blank gives nil. A comma counts as the decimal point only where the keyboard offers it as one.
    static func value(
        _ raw: String,
        maximum: Double = maximum,
        decimalSeparator: String = Locale.current.decimalSeparator ?? "."
    ) throws -> Double? {
        var text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.isEmpty { return nil }
        if decimalSeparator == "," { text = text.replacingOccurrences(of: ",", with: ".") }
        guard text.wholeMatch(of: /[0-9]+(\.[0-9]*)?|\.[0-9]+/) != nil,
              let value = Double(text), value <= maximum else { throw Invalid() }
        return value
    }

    static func micro(
        _ raw: String,
        perUsd rate: Double = 1,
        decimalSeparator: String = Locale.current.decimalSeparator ?? "."
    ) throws -> Int64? {
        guard let value = try value(raw, decimalSeparator: decimalSeparator) else { return nil }
        guard rate > 0, let micro = Int64(exactly: (value / rate * 1_000_000).rounded()) else { throw Invalid() }
        return micro
    }

    /// The exact amount, so saving an untouched field does not change it.
    static func text(_ micro: Int64) -> String {
        NSDecimalNumber(decimal: Decimal(micro) / 1_000_000).stringValue
    }
}
