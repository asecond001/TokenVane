import XCTest

final class TokenVaneUITests: XCTestCase {
    override func setUpWithError() throws {
        continueAfterFailure = false
    }

    @MainActor
    private func makeApp(extraArguments: [String] = []) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = [
            "-AppleLanguages", "(zh-Hans)",
            "-AppleLocale", "zh_Hans_CN"
        ] + extraArguments
        return app
    }

    /// iPhone has a tab bar; iPad lists the same tabs in the sidebar.
    @MainActor
    private func openTab(_ label: String, in app: XCUIApplication) {
        let tab = app.tabBars.buttons[label]
        if tab.exists {
            tab.tap()
            return
        }
        let row = app.collectionViews.cells.containing(.staticText, identifier: label).firstMatch
        if !row.waitForExistence(timeout: 2) || !row.isHittable {
            // The sidebar starts collapsed in portrait.
            app.navigationBars.buttons.firstMatch.tap()
        }
        XCTAssertTrue(row.waitForExistence(timeout: 3), "No tab named \(label)")
        row.tap()
    }

    @MainActor
    func testUnpairedOnboardingStateAllowsNavigatingToSettings() {
        let app = makeApp()
        app.launch()

        let pairButton = app.buttons["overview.pairActionButton"]
        if pairButton.waitForExistence(timeout: 5) {
            pairButton.tap()
            XCTAssertTrue(app.buttons["settings.scanQRButton"].waitForExistence(timeout: 4))
        }
    }

    @MainActor
    func testSeededDemoNavigationCurrencyAndDeviceFiltering() {
        let app = makeApp(extraArguments: ["--uitest-seed-demo"])
        app.launch()

        let totalTokens = app.staticTexts["overview.totalTokens"]
        XCTAssertTrue(totalTokens.waitForExistence(timeout: 6))

        let filterPill = app.buttons["global.filterPill"]
        XCTAssertTrue(filterPill.waitForExistence(timeout: 3))
        filterPill.tap()

        let currencyToggle = app.buttons["global.currencyToggle"]
        XCTAssertTrue(currencyToggle.waitForExistence(timeout: 4))
        currencyToggle.tap()
        XCTAssertTrue(app.buttons["global.currencyToggle"].waitForExistence(timeout: 3))

        let filterDone = app.buttons["global.filterDoneButton"]
        if filterDone.waitForExistence(timeout: 3) {
            filterDone.tap()
        }

        // Switch across main sections (works on iPhone TabBar or iPad Sidebar)
        for label in ["趋势", "模型", "订阅", "设置", "概览"] {
            openTab(label, in: app)
        }
        XCTAssertTrue(totalTokens.waitForExistence(timeout: 4))
    }

    @MainActor
    func testOverviewGroupingAndAppearanceShortcut() {
        let app = makeApp(extraArguments: ["--uitest-seed-demo"])
        app.launch()
        let today = app.buttons["overview.todayDetail"]
        XCTAssertTrue(today.waitForExistence(timeout: 8))
        today.tap()
        let group = app.buttons["overview.pulseGroup"]
        XCTAssertTrue(group.waitForExistence(timeout: 4))
        group.tap()
        app.buttons["类型"].firstMatch.tap()
        XCTAssertTrue(group.waitForExistence(timeout: 3))

        openTab("设置", in: app)
        let appearance = app.buttons["settings.appearance"]
        XCTAssertTrue(appearance.waitForExistence(timeout: 4))
        appearance.tap()
        let picker = app.buttons["settings.chooseWallpaper"]
        XCTAssertTrue(picker.waitForExistence(timeout: 4))
        XCTAssertTrue(app.switches["settings.translucent"].exists)
    }

    @MainActor
    func testStatsAndModelDetailOpenFromTheirTabs() {
        let app = makeApp(extraArguments: ["--uitest-seed-demo"])
        app.launch()
        XCTAssertTrue(app.staticTexts["overview.totalTokens"].waitForExistence(timeout: 8))

        openTab("趋势", in: app)
        XCTAssertTrue(app.staticTexts["analytics.headline"].waitForExistence(timeout: 4))
        let stats = app.buttons["analytics.stats"]
        for _ in 0..<4 where !stats.isHittable { app.swipeUp() }
        stats.tap()
        XCTAssertTrue(app.buttons["stats.shareMenu"].waitForExistence(timeout: 4))
        XCTAssertTrue(app.descendants(matching: .any)["stats.heatmap"].firstMatch.waitForExistence(timeout: 4))
        // A day looked up on the calendar is let go once the range changes.
        app.descendants(matching: .any)["stats.heatmap"].firstMatch.tap()
        let day = app.descendants(matching: .any)["stats.heatmapSelection"].firstMatch
        XCTAssertTrue(day.waitForExistence(timeout: 2))
        app.buttons["rangeBar.today"].tap()
        XCTAssertTrue(day.waitForNonExistence(timeout: 2))

        openTab("模型", in: app)
        XCTAssertTrue(app.buttons["models.sortMenu"].waitForExistence(timeout: 4))
        let model = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "claude")).firstMatch
        XCTAssertTrue(model.waitForExistence(timeout: 4))
        model.tap()
        XCTAssertTrue(app.buttons["models.editPrice"].waitForExistence(timeout: 4))
    }

    @MainActor
    func testPairingConfirmationAlertFlow() {
        let app = makeApp(extraArguments: ["--uitest-seed-demo", "--uitest-stage-pairing"])
        app.launch()

        let byIdentifier = app.buttons["pairing.confirmButton"]
        let confirmButton: XCUIElement
        if byIdentifier.waitForExistence(timeout: 3) {
            confirmButton = byIdentifier
        } else {
            let byTitle = app.alerts.buttons["连接"]
            XCTAssertTrue(byTitle.waitForExistence(timeout: 4))
            confirmButton = byTitle
        }
        confirmButton.tap()

        openTab("设置", in: app)
        let sync = app.buttons["settings.sync"]
        XCTAssertTrue(sync.waitForExistence(timeout: 4))
        sync.tap()

        let workerField = app.textFields["settings.workerURLField"]
        XCTAssertTrue(workerField.waitForExistence(timeout: 4))
        let predicate = NSPredicate(format: "value == %@", "https://uitest-sync.tokenvane.local")
        let expectation = XCTNSPredicateExpectation(predicate: predicate, object: workerField)
        XCTAssertEqual(XCTWaiter().wait(for: [expectation], timeout: 5.0), .completed)
    }

    @MainActor
    func testAccountEditorNamesInvalidAmountsAndDeletionAsksFirst() {
        let app = makeApp(extraArguments: ["--uitest-seed-demo"])
        app.launch()
        XCTAssertTrue(app.staticTexts["overview.totalTokens"].waitForExistence(timeout: 8))
        openTab("订阅", in: app)
        app.buttons["quotas.addAccountButton"].tap()
        app.buttons["订阅配额计划"].firstMatch.tap()

        let fee = app.textFields["20.00"].firstMatch
        XCTAssertTrue(fee.waitForExistence(timeout: 4))
        fee.tap()
        fee.typeText("..5")
        app.buttons["保存"].tap()
        XCTAssertTrue(app.staticTexts["accounts.editor.problem"].waitForExistence(timeout: 4))
        fee.tap()
        fee.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 12) + "20")
        app.buttons["保存"].tap()

        let plan = app.staticTexts["Claude Pro"].firstMatch
        XCTAssertTrue(plan.waitForExistence(timeout: 4))
        for _ in 0..<3 where !plan.isHittable { app.swipeUp() }
        plan.swipeLeft()
        app.buttons["删除"].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["删除计划「Claude Pro」？"].waitForExistence(timeout: 4))
        XCTAssertTrue(plan.exists)
    }
}
