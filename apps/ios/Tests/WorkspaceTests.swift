import UIKit
import XCTest
@testable import TokenVane

final class WorkspaceTests: XCTestCase {
    func testCropCoversFrameAndLimitsPanAtEveryRotation() {
        let input = CGSize(width: 640, height: 480)
        for frame in [CGSize(width: 390, height: 844), CGSize(width: 1024, height: 768)] {
            for turn in 0..<4 {
                let crop = WallpaperCrop(turns: turn, flipped: turn > 1, zoom: 1.25,
                                         pan: CGSize(width: 2, height: -2))
                let result = crop.placement(image: input, frame: frame)
                let rotated = !turn.isMultiple(of: 2)
                let width = rotated ? result.size.height : result.size.width
                let height = rotated ? result.size.width : result.size.height
                XCTAssertGreaterThanOrEqual(width, frame.width)
                XCTAssertGreaterThanOrEqual(height, frame.height)
                XCTAssertEqual(result.offset.width, (width - frame.width) / 2, accuracy: 0.01)
                XCTAssertEqual(result.offset.height, -(height - frame.height) / 2, accuracy: 0.01)
            }
        }
    }

    @MainActor
    func testWallpaperPersistenceAndRemoval() async throws {
        let id = UUID().uuidString
        let folder = FileManager.default.temporaryDirectory.appending(path: id)
        let url = folder.appending(path: "workspace.jpg")
        let defaults = try XCTUnwrap(UserDefaults(suiteName: id))
        defer {
            try? FileManager.default.removeItem(at: folder)
            defaults.removePersistentDomain(forName: id)
        }
        let data = UIGraphicsImageRenderer(size: CGSize(width: 100, height: 50)).pngData { ctx in
            UIColor.black.setFill()
            ctx.fill(CGRect(x: 0, y: 0, width: 100, height: 50))
            UIColor.white.setFill()
            ctx.fill(CGRect(x: 50, y: 0, width: 50, height: 50))
        }
        let source = try Wallpaper(data: data)
        let appearance = WorkspaceAppearance(defaults: defaults, file: url)
        appearance.translucent = false
        // Right half of a landscape image fills the portrait crop.
        let crop = WallpaperCrop(pan: CGSize(width: -1, height: 0))
        try await appearance.save(source, crop: crop, aspect: 0.5)
        let restored = WorkspaceAppearance(defaults: defaults, file: url)
        await restored.load()
        XCTAssertFalse(restored.translucent)
        let saved = try XCTUnwrap(restored.wallpaper)
        XCTAssertEqual(saved.image.size, CGSize(width: 1200, height: 2400))
        XCTAssertGreaterThan(saved.brightness, 0.95)
        XCTAssertThrowsError(try Wallpaper(data: Data([0, 1, 2])))
        try await restored.save(source, crop: WallpaperCrop(flipped: true, pan: crop.pan), aspect: 0.5)
        XCTAssertLessThan(try XCTUnwrap(restored.wallpaper).brightness, 0.05)
        try restored.remove()
        XCTAssertNil(restored.wallpaper)
        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path))
    }

    @MainActor
    func testWallpaperStylePresetAndDimmingPersistence() throws {
        let id = UUID().uuidString
        let folder = FileManager.default.temporaryDirectory.appending(path: id)
        let url = folder.appending(path: "workspace.jpg")
        let defaults = try XCTUnwrap(UserDefaults(suiteName: id))
        defer {
            try? FileManager.default.removeItem(at: folder)
            defaults.removePersistentDomain(forName: id)
        }

        let appearance = WorkspaceAppearance(defaults: defaults, file: url)
        XCTAssertFalse(appearance.hasCustomBackground)
        try appearance.selectPreset(.aurora, style: WallpaperStyle(opacity: 0.86, blur: 10, cardOpacity: 0.64, dimInDark: false))
        XCTAssertTrue(appearance.hasCustomBackground)
        XCTAssertEqual(appearance.preset, .aurora)

        let restored = WorkspaceAppearance(defaults: defaults, file: url)
        XCTAssertEqual(restored.preset, .aurora)
        XCTAssertEqual(restored.wallpaperOpacity, 0.86, accuracy: 0.001)
        XCTAssertEqual(restored.wallpaperBlur, 10, accuracy: 0.001)
        XCTAssertEqual(restored.cardOpacity, 0.64, accuracy: 0.001)
        XCTAssertFalse(restored.dimInDark)

        let brightDimOn = WorkspaceAppearance.effectiveImageOpacity(
            style: WallpaperStyle(opacity: 0.8, blur: 0, cardOpacity: 0.76, dimInDark: true),
            brightness: 0.95,
            isDark: true,
            reduceTransparency: false,
            increasedContrast: false
        )
        let brightDimOff = WorkspaceAppearance.effectiveImageOpacity(
            style: WallpaperStyle(opacity: 0.8, blur: 0, cardOpacity: 0.76, dimInDark: false),
            brightness: 0.95,
            isDark: true,
            reduceTransparency: false,
            increasedContrast: false
        )
        XCTAssertLessThan(brightDimOn, brightDimOff)

        restored.resetEffects()
        XCTAssertTrue(restored.style.isDefault)
        try restored.remove()
        XCTAssertFalse(restored.hasCustomBackground)
    }

    @MainActor
    func testSelectingPresetBeforeLoadFinishesRemovesStoredPhoto() async throws {
        let id = UUID().uuidString
        let folder = FileManager.default.temporaryDirectory.appending(path: id)
        let url = folder.appending(path: "workspace.jpg")
        let defaults = try XCTUnwrap(UserDefaults(suiteName: id))
        defer {
            try? FileManager.default.removeItem(at: folder)
            defaults.removePersistentDomain(forName: id)
        }
        let data = UIGraphicsImageRenderer(size: CGSize(width: 40, height: 40)).jpegData(withCompressionQuality: 0.9) { ctx in
            UIColor.systemBlue.setFill()
            ctx.fill(CGRect(x: 0, y: 0, width: 40, height: 40))
        }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try data.write(to: url)

        let appearance = WorkspaceAppearance(defaults: defaults, file: url)
        // Before `load()` finishes, wallpaper is still nil; selecting a preset must still delete the file.
        try appearance.selectPreset(.ocean)
        await appearance.load()
        XCTAssertNil(appearance.wallpaper)
        XCTAssertEqual(appearance.preset, .ocean)
        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path))
    }

    func testActivityTitlesAndFreshness() throws {
        let json = #"{"session_key":"abc","session_title":" Test ","provider_id":"codex","model_id":"gpt","project_label":"workspace","activity_state":"active","started_at_ms":0,"last_active_at_ms":1000,"request_count":1,"total_tokens":42,"input_tokens":40,"output_tokens":2,"cache_read_tokens":0,"estimated_cost_micro_usd":1}"#
        let decoder = JSONDecoder()
        let local = try decoder.decode(ActiveSessionSummaryDTO.self, from: Data(json.utf8))
        XCTAssertEqual(local.displayName, "Test")
        XCTAssertEqual(local.status(at: Date(timeIntervalSince1970: 121)), "active")
        XCTAssertEqual(local.status(at: Date(timeIntervalSince1970: 122)), "recent")
        XCTAssertNil(local.status(at: Date(timeIntervalSince1970: 902)))
        let remote = json.dropLast() + #","device_name":"Studio"}"#
        let synced = try decoder.decode(ActiveSessionSummaryDTO.self, from: Data(remote.utf8))
        XCTAssertEqual(synced.displayName, "Studio")
    }

    @MainActor
    func testSyncedActivityAndHourlyBreakdownsFollowDeviceFilter() async throws {
        let store = AppStore(demoMode: true)
        await store.bootstrapAndSeedIfNeeded()
        let overview = try XCTUnwrap(store.overview)
        XCTAssertTrue(overview.activeSessions.contains { $0.deviceName == "Windows-Workstation" })
        for series in [overview.todayHourlyModelSeries, overview.todayHourlyProviderSeries] {
            XCTAssertFalse(series.isEmpty)
            XCTAssertEqual(series.reduce(0) { $0 + $1.totalTokens }, overview.todayTokens)
        }
        store.selectedDeviceId = "demo-win-ws"
        await store.reloadAllData()
        let filtered = try XCTUnwrap(store.overview)
        XCTAssertFalse(filtered.activeSessions.isEmpty)
        XCTAssertTrue(filtered.activeSessions.allSatisfy { $0.deviceName == "Windows-Workstation" })
        XCTAssertLessThan(filtered.todayTokens, overview.todayTokens)
    }

    @MainActor
    func testDelayedFullReloadCannotReplaceNewerScope() async throws {
        let store = AppStore(demoMode: true)
        await store.bootstrapAndSeedIfNeeded()
        let all = try XCTUnwrap(store.overview)
        // Finish the filter requests before returning the older, unfiltered report.
        await store.reloadAllData(includingWidgets: false) { core, filter in
            let delayed = try await core.queryOverview(filter: filter)
            await store.selectDevice("demo-win-ws")
            await store.selectProvider("codex")
            return delayed
        }
        let filtered = try XCTUnwrap(store.overview)
        XCTAssertLessThan(filtered.todayTokens, all.todayTokens)
        XCTAssertEqual(filtered.todayHourlyProviderSeries.map(\.key), ["codex"])
        XCTAssertFalse(filtered.activeSessions.isEmpty)
        XCTAssertTrue(filtered.activeSessions.allSatisfy {
            $0.deviceName == "Windows-Workstation" && $0.providerId == "codex"
        })
        XCTAssertFalse(store.isLoading)
    }

    @MainActor
    func testPreferencePatchDuringDelayedReloadIsNotOverwritten() async throws {
        let store = AppStore(demoMode: true)
        await store.bootstrapAndSeedIfNeeded()
        XCTAssertEqual(store.currency, "USD")

        // Simulate a slow reload that fetched the old bootstrap before the user changed currency.
        await store.reloadAllData(includingWidgets: false) { core, filter in
            let report = try await core.queryOverview(filter: filter)
            await store.applyPreferencesPatch(MobilePreferencesPatchDTO(currency: "CNY"))
            return report
        }
        XCTAssertEqual(store.currency, "CNY")
    }

    @MainActor
    func testOlderReloadKeepsNewerError() async throws {
        struct Failure: LocalizedError { var errorDescription: String? { "newer failure" } }
        let store = AppStore(demoMode: true)
        await store.bootstrapAndSeedIfNeeded()
        XCTAssertNil(store.lastErrorMessage)

        // The overview of a new scope fails while an older sync is still running and then succeeds.
        await store.reloadAllData(includingWidgets: false) { core, filter in
            let delayed = try await core.queryOverview(filter: filter)
            await store.reloadOverviewOnly { _, _ in throw Failure() }
            return delayed
        }
        XCTAssertEqual(store.lastErrorMessage, "newer failure")
        // A refresh that starts after the failure clears it.
        await store.reloadOverviewOnly()
        XCTAssertNil(store.lastErrorMessage)

        // The same holds when a single report succeeds after something else failed.
        await store.reloadOverviewOnly { core, filter in
            await MainActor.run { store.lastErrorMessage = "newer failure" }
            return try await core.queryOverview(filter: filter)
        }
        XCTAssertEqual(store.lastErrorMessage, "newer failure")
        await store.reloadAllData(includingWidgets: false)
        XCTAssertNil(store.lastErrorMessage)
    }

    func testOverviewQuotaRankingPrefersRecentlyChangedOverStagnantExhausted() {
        let nowMs: Int64 = 1_770_000_000_000
        let hourMs: Int64 = 3_600_000
        let futureReset = nowMs + 4 * hourMs

        func row(
            id: String,
            used: Double,
            observedAgoMs: Int64 = 60_000,
            changedAgoMs: Int64? = nil,
            resetsAtMs: Int64? = futureReset
        ) -> RemoteSubscriptionSnapshotDTO {
            RemoteSubscriptionSnapshotDTO(
                deviceId: "dev",
                deviceDisplayName: "Mac",
                planId: id,
                windowId: "5h",
                providerId: id,
                planName: id,
                windowLabel: "5h",
                usedPercent: used,
                resetsAtMs: resetsAtMs,
                source: "official_cli",
                updatedAtMs: nowMs - observedAgoMs,
                observedAtMs: nowMs - observedAgoMs,
                changedAtMs: changedAgoMs.map { nowMs - $0 }
            )
        }

        let items = [
            row(id: "exhausted-old", used: 100.0, observedAgoMs: 10_000, changedAgoMs: 4 * hourMs),
            row(id: "exhausted-cold", used: 100.0, observedAgoMs: 10_000, changedAgoMs: nil),
            row(id: "unused-cold", used: 0.0, observedAgoMs: 30_000, changedAgoMs: nil),
            row(id: "in-use-cold", used: 42.0, observedAgoMs: 20_000, changedAgoMs: nil),
            row(id: "active-older", used: 65.0, observedAgoMs: 60_000, changedAgoMs: 15 * 60_000),
            row(id: "active-newest", used: 18.0, observedAgoMs: 30_000, changedAgoMs: 2 * 60_000),
            row(id: "expired", used: 90.0, observedAgoMs: 5_000, changedAgoMs: 60_000, resetsAtMs: nowMs - 1_000),
            row(id: "stale-resetless", used: 0.0, observedAgoMs: 48 * hourMs, changedAgoMs: 48 * hourMs, resetsAtMs: nil)
        ]

        let ranked = OverviewQuotaRanking.rank(items, nowMs: nowMs).map(\.planId)
        XCTAssertEqual(ranked, [
            "active-newest",
            "active-older",
            "in-use-cold",
            "exhausted-old",
            "unused-cold",
            "exhausted-cold",
            "expired",
            "stale-resetless"
        ])
    }

    func testOverviewKeepsTheWindowsOfOneSubscriptionTogether() {
        let nowMs: Int64 = 1_770_000_000_000
        func row(_ plan: String, _ window: String, label: String? = nil, device: String = "mac", used: Double,
                 changedAgoMs: Int64?) -> RemoteSubscriptionSnapshotDTO {
            RemoteSubscriptionSnapshotDTO(
                deviceId: device, deviceDisplayName: device, planId: plan, windowId: window, providerId: plan,
                planName: plan, windowLabel: label ?? window, usedPercent: used, resetsAtMs: nowMs + 3_600_000,
                source: "official_cli", updatedAtMs: nowMs, observedAtMs: nowMs,
                changedAtMs: changedAgoMs.map { nowMs - $0 }
            )
        }

        let groups = OverviewQuotaRanking.groups([
            row("claude", "7d", used: 60, changedAgoMs: 1_000),
            row("codex", "primary", used: 20, changedAgoMs: 2_000),
            row("claude", "5h", used: 10, changedAgoMs: 9_000),
            row("codex", "secondary", used: 30, changedAgoMs: 8_000),
            row("antigravity", "gemini-weekly", label: "Gemini 模型池 · 7d 周限额", used: 5, changedAgoMs: 20_000),
            row("antigravity", "3p-5h", label: "Claude / GPT 模型池 · 5h 限额", used: 5, changedAgoMs: 21_000),
            row("antigravity", "gemini-5h", label: "Gemini 模型池 · 5h 限额", used: 5, changedAgoMs: 22_000),
            row("antigravity", "3p-weekly", label: "Claude / GPT 模型池 · 7d 周限额", used: 5, changedAgoMs: 23_000),
            row("claude", "7d", device: "pc", used: 5, changedAgoMs: nil)
        ], nowMs: nowMs)

        XCTAssertEqual(groups.map(\.id), ["mac::claude", "mac::codex", "mac::antigravity", "pc::claude"])
        XCTAssertEqual(groups.map { $0.pools.map { $0.windows.map(\.windowId) } }, [
            [["5h", "7d"]],
            [["primary", "secondary"]],
            [["3p-5h", "3p-weekly"], ["gemini-5h", "gemini-weekly"]],
            [["7d"]]
        ])
        XCTAssertEqual(groups[2].pools.map(\.name), ["Claude / GPT 模型池", "Gemini 模型池"])
        XCTAssertEqual(groups.map(\.lastChangedAtMs), [nowMs - 1_000, nowMs - 2_000, nowMs - 20_000, nil])
    }
}
