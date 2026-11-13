import XCTest

final class MobileAudit: XCTestCase {
    override func setUpWithError() throws {
        continueAfterFailure = false
        XCUIDevice.shared.orientation = .portrait
    }

    func testAppReturnsFromBackgroundAndColdLaunch() throws {
        continueAfterFailure = false
        let app = XCUIApplication(bundleIdentifier: "com.leftshift.anastro")
        app.launch()
        let navigation = app.buttons["Show the sidebar"].firstMatch
        XCTAssertTrue(navigation.waitForExistence(timeout: 60), app.debugDescription)
        for cycle in 1...3 {
            XCUIDevice.shared.press(.home)
            let background = XCTNSPredicateExpectation(predicate: NSPredicate(format: "state == %d", XCUIApplication.State.runningBackground.rawValue), object: app)
            XCTAssertEqual(XCTWaiter.wait(for: [background], timeout: 10), .completed)
            Thread.sleep(forTimeInterval: cycle == 3 ? 20 : 3)
            app.activate()
            XCUIDevice.shared.orientation = .portrait
            XCTAssertTrue(navigation.waitForExistence(timeout: 60), "Resume cycle \(cycle): \(app.debugDescription)")
            navigation.tap()
            let close = app.buttons["Hide the sidebar"].firstMatch
            XCTAssertTrue(close.waitForExistence(timeout: 10))
            close.tap()
        }
        app.terminate()
        app.launch()
        XCTAssertTrue(navigation.waitForExistence(timeout: 60), "Cold launch: \(app.debugDescription)")
        let screenshot = XCTAttachment(screenshot: app.screenshot())
        screenshot.name = "Standalone cold launch after background cycles"
        screenshot.lifetime = .keepAlways
        add(screenshot)
    }

    func testNativeSignInAndMobileControlsStayInTheApp() throws {
        continueAfterFailure = false
        let app = XCUIApplication(bundleIdentifier: "com.leftshift.anastro")
        app.launch()
        let navigation = app.buttons["Show the sidebar"].firstMatch
        XCTAssertTrue(navigation.waitForExistence(timeout: 45), "The signed-in UI should open inside Anastro. State: \(app.state.rawValue)\n\(app.debugDescription)")
        XCTAssertEqual(app.state, .runningForeground)
        let screenshot = XCTAttachment(screenshot: app.screenshot())
        screenshot.name = "Signed-in mobile UI"
        screenshot.lifetime = .keepAlways
        add(screenshot)
        navigation.tap()
        XCTAssertTrue(app.buttons["Hide the sidebar"].firstMatch.waitForExistence(timeout: 5))
        let rowAction = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", "Actions for ")).firstMatch
        if rowAction.waitForExistence(timeout: 5) {
            let title = String(rowAction.label.dropFirst("Actions for ".count))
            let threadLink = app.links.matching(NSPredicate(format: "label BEGINSWITH %@", title)).firstMatch
            XCTAssertTrue(threadLink.exists)
            threadLink.press(forDuration: 0.7)
            let rename = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "Rename thread")).firstMatch
            XCTAssertTrue(rename.waitForExistence(timeout: 5), "A long press should open thread actions. \(app.debugDescription)")
            XCTAssertEqual(app.state, .runningForeground)
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.02, dy: 0.95)).tap()
            threadLink.tap()
        } else {
            app.buttons["New thread"].firstMatch.tap()
        }
        let model = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "Model")).firstMatch
        XCTAssertTrue(model.waitForExistence(timeout: 10))
        model.tap()
        XCTAssertTrue(app.staticTexts["Choose model"].firstMatch.waitForExistence(timeout: 10))
        let keyboardClosed = XCTNSPredicateExpectation(predicate: NSPredicate(format: "count == 0"), object: app.keyboards)
        XCTAssertEqual(XCTWaiter.wait(for: [keyboardClosed], timeout: 5), .completed, "Browsing models should not open the software keyboard")
        let chooser = XCTAttachment(screenshot: app.screenshot())
        chooser.name = "Mobile model chooser"
        chooser.lifetime = .keepAlways
        add(chooser)
        app.buttons["Close"].firstMatch.tap()
        XCTAssertEqual(app.state, .runningForeground)
    }

    func testForegroundReturnKeepsTheOpenModelChooser() throws {
        let app = XCUIApplication(bundleIdentifier: "com.leftshift.anastro")
        app.launch()
        let navigation = app.buttons["Show the sidebar"].firstMatch
        XCTAssertTrue(navigation.waitForExistence(timeout: 60), app.debugDescription)
        navigation.tap()
        app.buttons["New thread"].firstMatch.tap()
        let model = app.descendants(matching: .any).matching(NSPredicate(format: "label == %@", "Model")).firstMatch
        XCTAssertTrue(model.waitForExistence(timeout: 10))
        model.tap()
        let chooser = app.staticTexts["Choose model"].firstMatch
        XCTAssertTrue(chooser.waitForExistence(timeout: 10))
        for cycle in 1...3 {
            XCUIDevice.shared.press(.home)
            let background = XCTNSPredicateExpectation(predicate: NSPredicate(format: "state == %d", XCUIApplication.State.runningBackground.rawValue), object: app)
            XCTAssertEqual(XCTWaiter.wait(for: [background], timeout: 10), .completed)
            Thread.sleep(forTimeInterval: cycle == 3 ? 20 : 3)
            app.activate()
            // A page reload loses the open chooser even if the route returns.
            // Observe beyond activation so a delayed reconnect cannot pass.
            for _ in 0..<12 {
                XCTAssertTrue(chooser.exists, "Resume cycle \(cycle) replaced the open page: \(app.debugDescription)")
                Thread.sleep(forTimeInterval: 0.25)
            }
        }
        let screenshot = XCTAttachment(screenshot: app.screenshot())
        screenshot.name = "Model chooser preserved across foreground returns"
        screenshot.lifetime = .keepAlways
        add(screenshot)
        app.buttons["Close"].firstMatch.tap()
    }
}
