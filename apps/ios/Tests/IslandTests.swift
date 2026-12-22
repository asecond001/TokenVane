import SwiftUI
import XCTest
@testable import TokenVane

/// What the Dynamic Island says, and that all of it fits. iOS clips an island view that is too wide without a trace,
/// so the room is checked against the narrowest models.
@MainActor
final class IslandTests: XCTestCase {
    private typealias State = CodingSessionAttributes.ContentState
    private let now = Date(timeIntervalSince1970: 1_766_300_000)

    private func content(
        _ provider: String, _ window: String, used: Double = 0, resetsIn: TimeInterval? = 5.5 * 86_400,
        tokens: Int64? = 123_456_789_000, cost: String = "¥1,234,567.8", device: String = "Windows-Workstation-Office-2F",
        companions: [String] = [], stale: Bool = false
    ) -> IslandContent {
        IslandContent(
            attributes: CodingSessionAttributes(
                deviceId: "d", deviceName: device, providerId: provider,
                providerName: TokenVaneFormatters.providerDisplayName(provider),
                planId: "p", planName: "Plan", windowId: window, windowLabel: window
            ),
            state: State(
                usedPercent: used, resetsAtEpochSeconds: resetsIn.map { now.timeIntervalSince1970 + $0 },
                todayTokens: tokens, todayCostFormatted: cost, latestTps: 1234.5,
                updatedAtEpochSeconds: now.timeIntervalSince1970,
                companions: companions.map {
                    .init(windowId: $0, usedPercent: used, resetsAtEpochSeconds: now.timeIntervalSince1970 + 17_900)
                }
            ),
            isStale: stale, now: now
        )
    }

    private var plans: [(provider: String, windows: [String])] {
        [
            ("claude_code", ["5h", "7d", "Opus · 7d 周限额", "Sonnet · 7d 周限额"]),
            ("codex", ["5h", "7d", "30d"]),
            ("antigravity", ["gemini-5h", "gemini-weekly", "3p-5h", "3p-weekly"]),
            ("antigravity", ["5h", "7d"]),
            ("kimi_code", ["5h", "7d", "30d"]),
            ("minimax_code", ["5h · MiniMax-M2.5-highspeed-preview", "5h · MiniMax-Text-01-highspeed"]),
            ("minimax_code", ["5h · MiniMax-M2.5", "5h · MiniMax-M2", "5h · MiniMax-M*"]),
            ("workbuddy", ["5h", "30d"]),
            ("some_custom_tool", ["quota"])
        ]
    }

    func testEveryRegionFitsBesideAndBelowTheCamera() {
        func size(_ view: some View, width: CGFloat, _ type: DynamicTypeSize) -> CGSize {
            let host = UIHostingController(rootView: view.environment(\.dynamicTypeSize, type))
            host.safeAreaRegions = []
            return host.sizeThatFits(in: CGSize(width: width, height: 1000))
        }
        for plan in plans {
            for window in plan.windows {
                let others = plan.windows.filter { $0 != window }
                let states = [
                    content(plan.provider, window, companions: others),
                    content(plan.provider, window, used: 36.8, resetsIn: 9_000, companions: others),
                    content(plan.provider, window, used: 99.6, resetsIn: 500, companions: others),
                    content(plan.provider, window, resetsIn: nil, tokens: nil, cost: "—", device: ""),
                    content(plan.provider, window, companions: others, stale: true)
                ]
                for (index, item) in states.enumerated() {
                    for type in [DynamicTypeSize.xSmall, .large, .xLarge, .xxxLarge, .accessibility5] {
                        let name = "\(plan.provider) \(window) #\(index) \(type)"
                        for (side, view) in [("leading", AnyView(IslandCompactLeading(item))),
                                             ("trailing", AnyView(IslandCompactTrailing(item)))] {
                            let compact = size(view, width: 90, type)
                            XCTAssertLessThanOrEqual(compact.width, 52, "\(name) \(side)")
                            XCTAssertLessThanOrEqual(compact.height, 36, "\(name) \(side)")
                        }
                        let minimal = size(IslandMinimal(item), width: 45, type)
                        XCTAssertLessThanOrEqual(max(minimal.width, minimal.height), 36, name)
                        XCTAssertLessThanOrEqual(size(IslandExpandedLeading(item), width: 331, type).width, 104, name)
                        XCTAssertLessThanOrEqual(size(IslandExpandedTrailing(item), width: 331, type).width, 110, name)
                        let bottom = size(IslandExpandedBottom(item), width: 331, type)
                        XCTAssertLessThanOrEqual(bottom.width, 331.5, name)
                        XCTAssertLessThanOrEqual(bottom.height, 88.5, name)
                    }
                }
            }
        }
    }

    func testWindowIdsNameTheirDurationPoolAndModel() {
        func check(_ id: String, _ duration: String?, _ pool: IslandWindow.Pool? = nil, _ model: String? = nil) {
            let window = IslandWindow(windowId: id)
            XCTAssertEqual(window.duration, duration, id)
            XCTAssertEqual(window.pool, pool, id)
            XCTAssertEqual(window.model, model, id)
        }
        check("5h", "5h")
        check("24h", "24h")
        check("15m", "15m")
        check("gemini-weekly", "7d", .gemini)
        check("3p-5h", "5h", .thirdParty)
        check("Opus · 7d 周限额", "7d", nil, "Opus")
        check("5h · MiniMax-M2.5", "5h", nil, "M2.5")
        check("quota", nil)
    }

    func testPercentagesKeepTheLastBitOfQuota() {
        func reading(_ used: Double, stale: Bool = false) -> IslandReading {
            IslandReading(windowId: "5h", usedPercent: used, resetsAt: nil, isStale: stale)
        }
        XCTAssertEqual(reading(0).shortPercent, "100%")
        XCTAssertEqual(reading(0).exactPercent, "100%")
        XCTAssertEqual(reading(36.8).exactPercent, "63.2%")
        XCTAssertEqual(reading(99.6).shortPercent, "<1%")
        XCTAssertEqual(reading(99.97).exactPercent, "<0.1%")
        XCTAssertEqual(reading(100).shortPercent, "0%")
        XCTAssertEqual(reading(10, stale: true).shortPercent, "—")
        XCTAssertEqual(reading(10, stale: true).fraction, 0)
    }

    /// A running clock within the day; further off a moment, which stays right between updates.
    func testResetIsAClockWithinTheDayAndAMomentBeyond() {
        let locale = Locale(identifier: "zh_Hans_CN")
        let zone = TimeZone(identifier: "Asia/Shanghai")!
        func reset(_ seconds: TimeInterval?) -> IslandReset {
            IslandReset(resetsAt: seconds.map(now.addingTimeInterval), now: now, locale: locale, timeZone: zone)
        }
        XCTAssertEqual(reset(3_600), .countdown(now...now.addingTimeInterval(3_600)))
        XCTAssertEqual(reset(nil), .newCycle)
        XCTAssertEqual(reset(-1), .resetting)
        guard case .moment(let weekly) = reset(3 * 86_400), case .moment(let monthly) = reset(20 * 86_400) else {
            return XCTFail("Expected a moment")
        }
        XCTAssertTrue(weekly.contains(":"), weekly)
        XCTAssertEqual(monthly, "1月10日")
    }

    func testCompanionsAreTheOtherWindowsOfTheSameAccount() throws {
        func row(_ device: String, _ window: String, plan: String = "max", members: [String] = [], key: String? = nil)
        -> RemoteSubscriptionSnapshotDTO {
            RemoteSubscriptionSnapshotDTO(
                deviceId: device, deviceDisplayName: device, planId: plan, windowId: window, providerId: "claude_code",
                planName: "Claude Max", windowLabel: window, usedPercent: 40, resetsAtMs: 0, source: "official_cli",
                updatedAtMs: 0, memberIds: members, accountKey: key
            )
        }
        let tracked = row("mac", "7d", members: ["mac::max::7d", "pc::max::7d"], key: "a")
        let rows = [
            tracked,
            row("pc", "5h", key: "a"),
            row("mac", "Opus · 7d 周限额", key: "a"),
            row("mac", "30d", key: "b"),
            row("other", "24h", key: "a"),
            row("mac", "5h", plan: "team")
        ]
        let state = LiveActivityManager.makeState(for: tracked, among: rows, snapshot: nil, previous: nil, now: now)
        XCTAssertEqual(state.companions?.map(\.windowId), ["5h", "Opus · 7d 周限额"])
        XCTAssertNil(state.companions?.first?.resetsAtEpochSeconds)

        // Written by a version that followed a single window.
        let old = #"{"usedPercent":40,"todayCostFormatted":"$9.60","updatedAtEpochSeconds":0}"#
        XCTAssertNil(try JSONDecoder().decode(State.self, from: Data(old.utf8)).companions)
    }
}
