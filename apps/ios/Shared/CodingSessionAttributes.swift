import ActivityKit
import Foundation

public struct CodingSessionAttributes: ActivityAttributes, Sendable {
    public struct ContentState: Codable, Hashable, Sendable {
        public var usedPercent: Double
        public var resetsAtEpochSeconds: TimeInterval?
        /// Missing in activities started by a version that only showed the cost.
        public var todayTokens: Int64?
        public var todayCostFormatted: String
        public var latestTps: Double?
        public var updatedAtEpochSeconds: TimeInterval
        /// The plan's other windows. Missing in activities started by a version that followed only one.
        public var companions: [CompanionWindow]?

        public struct CompanionWindow: Codable, Hashable, Sendable {
            public var windowId: String
            public var usedPercent: Double
            public var resetsAtEpochSeconds: TimeInterval?

            public init(windowId: String, usedPercent: Double, resetsAtEpochSeconds: TimeInterval?) {
                self.windowId = windowId
                self.usedPercent = usedPercent
                self.resetsAtEpochSeconds = resetsAtEpochSeconds
            }
        }

        public var resetsAtDate: Date? {
            guard let resetsAtEpochSeconds else { return nil }
            return Date(timeIntervalSince1970: resetsAtEpochSeconds)
        }

        /// Tokens first: when space runs out, the cost is what gets cut.
        public var todayUsageFormatted: String {
            guard let todayTokens else { return todayCostFormatted }
            return "\(TokenVaneFormatters.formatCompactTokens(todayTokens)) tok · \(todayCostFormatted)"
        }

        public init(
            usedPercent: Double,
            resetsAtEpochSeconds: TimeInterval?,
            todayTokens: Int64?,
            todayCostFormatted: String,
            latestTps: Double?,
            updatedAtEpochSeconds: TimeInterval,
            companions: [CompanionWindow]? = nil
        ) {
            self.usedPercent = usedPercent
            self.resetsAtEpochSeconds = resetsAtEpochSeconds
            self.todayTokens = todayTokens
            self.todayCostFormatted = todayCostFormatted
            self.latestTps = latestTps
            self.updatedAtEpochSeconds = updatedAtEpochSeconds
            self.companions = companions
        }
    }

    public let deviceId: String
    public let deviceName: String
    public let providerId: String
    public let providerName: String
    public let planId: String
    public let planName: String
    public let windowId: String
    public let windowLabel: String

    public init(
        deviceId: String,
        deviceName: String,
        providerId: String,
        providerName: String,
        planId: String,
        planName: String,
        windowId: String,
        windowLabel: String
    ) {
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.providerId = providerId
        self.providerName = providerName
        self.planId = planId
        self.planName = planName
        self.windowId = windowId
        self.windowLabel = windowLabel
    }
}
