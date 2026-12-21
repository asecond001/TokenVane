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
            let tabButton = app.tabBars.buttons[label]
            if tabButton.exists {
                tabButton.tap()
            } else {
                let sidebarMatch = app.buttons[label]
                if sidebarMatch.exists {
                    sidebarMatch.tap()
                }
            }
        }
        XCTAssertTrue(totalTokens.waitForExistence(timeout: 4))
    }

    @MainActor
    func testOverviewGroupingAndAppearanceShortcut() {
        let app = makeApp(extraArguments: ["--uitest-seed-demo"])
        app.launch()
        let group = app.buttons["overview.pulseGroup"]
        XCTAssertTrue(group.waitForExistence(timeout: 8))
        group.tap()
        app.buttons["类型"].firstMatch.tap()
        XCTAssertTrue(group.waitForExistence(timeout: 3))
        if app.tabBars.buttons["设置"].exists {
            app.tabBars.buttons["设置"].tap()
        } else {
            app.buttons["同步与设置"].firstMatch.tap()
        }
        app.buttons["settings.jump"].tap()
        app.buttons["外观与通知"].firstMatch.tap()
        let picker = app.buttons["settings.chooseWallpaper"]
        XCTAssertTrue(picker.waitForExistence(timeout: 4))
        XCTAssertTrue(picker.isHittable)
        XCTAssertTrue(app.switches["settings.translucent"].exists)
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

        let settingsTab = app.tabBars.buttons["设置"]
        if settingsTab.exists {
            settingsTab.tap()
        } else {
            let sidebarSettings = app.buttons["设置"]
            if sidebarSettings.exists {
                sidebarSettings.tap()
            }
        }

        let workerField = app.textFields["settings.workerURLField"]
        XCTAssertTrue(workerField.waitForExistence(timeout: 4))
        let predicate = NSPredicate(format: "value == %@", "https://uitest-sync.tokenvane.local")
        let expectation = XCTNSPredicateExpectation(predicate: predicate, object: workerField)
        XCTAssertEqual(XCTWaiter().wait(for: [expectation], timeout: 5.0), .completed)
    }
}
