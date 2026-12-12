import XCTest

/// End-to-end smoke test against a throwaway fleet server (never a real one). Skipped unless
/// `POOLTIME_UITEST_JOIN_CODE` is set, e.g.
///
///     TEST_RUNNER_POOLTIME_UITEST_JOIN_CODE="$(pooltime server add-view phone-ios --admin --url https://127.0.0.1:34710)" \
///     TEST_RUNNER_POOLTIME_UITEST_SHOTS=/tmp/shots \
///     xcodebuild test -project iosApp.xcodeproj -scheme iosApp -destination 'platform=iOS Simulator,name=iPhone 17 Pro'
///
/// The test opens the `pooltime://join/<code>` deep link, confirms the join, and waits for the
/// live sessions list. With `POOLTIME_UITEST_SHOTS` set it saves screenshots there.
final class JoinFlowUITests: XCTestCase {
    private var env: [String: String] { ProcessInfo.processInfo.environment }

    func testJoinAndBrowseSessions() throws {
        guard let code = env["POOLTIME_UITEST_JOIN_CODE"], !code.isEmpty else {
            throw XCTSkip("POOLTIME_UITEST_JOIN_CODE is not set")
        }
        let app = XCUIApplication()
        app.launch()
        let live = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH %@", "Live")).firstMatch
        if code == "joined" {
            // Already joined (a previous run): go straight to the sessions.
            XCTAssertTrue(live.waitForExistence(timeout: 20))
            allowNotifications()
            sleep(2)
            shot(app, env["POOLTIME_UITEST_SESSIONS_SHOT"] ?? "ios-sessions")
            try openSession(app)
            try chat(app)
            try pool(app)
            return
        }
        shot(app, "ios-onboarding")

        app.open(URL(string: "pooltime://join/\(code)")!)
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        let open = springboard.buttons["Open"]
        if open.waitForExistence(timeout: 5) { open.tap() }

        // The prefilled card pushes Join below the fold on smaller screens.
        XCTAssertTrue(app.staticTexts["Certificate"].waitForExistence(timeout: 10))
        app.swipeUp()
        // Let the fling settle: at large text sizes the form is long and a tap during the fling
        // only stops the scroll.
        sleep(2)
        shot(app, "ios-onboarding-prefilled")
        let join = app.buttons["Join"]
        XCTAssertTrue(join.waitForExistence(timeout: 5))
        join.tap()

        XCTAssertTrue(live.waitForExistence(timeout: 20))
        allowNotifications()
        sleep(1)
        shot(app, "ios-sessions")
        try openSession(app)
        try chat(app)
        try pool(app)
    }

    /// With `POOLTIME_UITEST_LINK` set (a `pooltime://` link, an already joined app), open it and
    /// leave the app there (for a screenshot taken outside the test, e.g. an iPad in landscape).
    func testOpenLink() throws {
        guard let link = env["POOLTIME_UITEST_LINK"], !link.isEmpty else { throw XCTSkip("POOLTIME_UITEST_LINK is not set") }
        let app = XCUIApplication()
        app.launch()
        allowNotifications()
        sleep(2)
        app.open(URL(string: link)!)
        let open = XCUIApplication(bundleIdentifier: "com.apple.springboard").buttons["Open"]
        if open.waitForExistence(timeout: 5) { open.tap() }
        sleep(4)
        // The whole screen (an app screenshot of a rotated iPad comes out cropped).
        if let dir = env["POOLTIME_UITEST_SHOTS"], !dir.isEmpty {
            let png = XCUIScreen.main.screenshot().pngRepresentation
            try? png.write(to: URL(fileURLWithPath: dir).appendingPathComponent((env["POOLTIME_UITEST_LINK_SHOT"] ?? "link") + ".png"))
        }
    }

    /// With `POOLTIME_UITEST_QUICK_ACTION` set (an already joined app): the home-screen quick action
    /// "New chat" opens a chat.
    func testQuickActionNewChat() throws {
        guard env["POOLTIME_UITEST_QUICK_ACTION"] != nil else { throw XCTSkip("POOLTIME_UITEST_QUICK_ACTION is not set") }
        let app = XCUIApplication()
        app.launch()
        allowNotifications()
        XCUIDevice.shared.press(.home)
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        // A fresh install may sit only in the App Library (the last page); look page by page.
        func hittableIcon() -> XCUIElement? {
            springboard.descendants(matching: .icon).matching(identifier: "pooltime").allElementsBoundByIndex.first { $0.isHittable }
        }
        var icon = hittableIcon()
        for _ in 0..<4 where icon == nil { springboard.swipeLeft(); sleep(1); icon = hittableIcon() }
        guard let icon else { return XCTFail("pooltime icon not found on the home screen") }
        icon.press(forDuration: 1.5)
        let action = springboard.buttons["New chat"].firstMatch
        XCTAssertTrue(action.waitForExistence(timeout: 5), "no New chat quick action")
        action.tap()
        XCTAssertTrue(app.wait(for: .runningForeground, timeout: 10))
        XCTAssertTrue(app.staticTexts["Ask anything"].waitForExistence(timeout: 10), "the quick action did not open a new chat")
    }

    /// With `POOLTIME_UITEST_CHAT` (a message) set, open the Chat tab, start a conversation, send
    /// the message and wait for the streamed answer (the server must be inside a pool, or fake one).
    private func chat(_ app: XCUIApplication) throws {
        guard let message = env["POOLTIME_UITEST_CHAT"], !message.isEmpty else { return }
        app.buttons["Chat"].firstMatch.tap()
        sleep(3)
        // Compose's accessibility tree can lag a navigation; fall back to the FAB's place.
        tapOrAt(app, app.descendants(matching: .any)["New chat"].firstMatch, x: 0.79, y: 0.82)
        sleep(3)
        tapOrAt(app, app.textViews.firstMatch.exists ? app.textViews.firstMatch : app.textFields.firstMatch, x: 0.48, y: 0.93)
        sleep(1)
        // The keyboard's one-time swipe-typing tip.
        let tip = app.buttons["Continue"]
        if tip.waitForExistence(timeout: 2) { tip.tap(); sleep(1) }
        // One character at a time: fast typing drops characters in a Compose text field.
        for c in message { app.typeText(String(c)) }
        sleep(1)
        tapOrAt(app, app.buttons["Send"].firstMatch, x: 0.92, y: 0.93)
        sleep(1)
        // Back to the list and in again, so the keyboard is down for the shots.
        tapOrAt(app, app.buttons["Back"].firstMatch, x: 0.07, y: 0.1)
        sleep(2)
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.4, dy: 0.15)).tap()
        sleep(3)
        shot(app, "ios-chat-streaming")
        let done = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", env["POOLTIME_UITEST_CHAT_DONE"] ?? "Want me to")).firstMatch
        _ = done.waitForExistence(timeout: 40)
        sleep(1)
        shot(app, "ios-chat")
        tapOrAt(app, app.buttons["Back"].firstMatch, x: 0.07, y: 0.1)
        sleep(2)
        shot(app, "ios-chat-list")
    }

    /// With `POOLTIME_UITEST_POOL` set, open the Pool tab and wait for the accounts (the server must
    /// run inside `pooltime serve`, e.g. with `POOLTIME_FIXTURE_STATE`).
    private func pool(_ app: XCUIApplication) throws {
        guard env["POOLTIME_UITEST_POOL"] != nil else { return }
        app.buttons["Pool"].firstMatch.tap()
        _ = app.staticTexts["Accounts"].waitForExistence(timeout: 20)
        sleep(2)
        shot(app, "ios-pool")
        app.swipeUp()
        sleep(1)
        shot(app, "ios-pool-accounts")
    }

    /// Open `POOLTIME_UITEST_OPEN` (a session name) and wait for its live transcript.
    private func openSession(_ app: XCUIApplication) throws {
        guard let title = env["POOLTIME_UITEST_OPEN"], !title.isEmpty else { return }
        let row = app.staticTexts[title].firstMatch
        XCTAssertTrue(row.waitForExistence(timeout: 5))
        row.tap()
        XCTAssertTrue(app.staticTexts["Claude is asking"].waitForExistence(timeout: 20) || app.staticTexts["Bash"].waitForExistence(timeout: 5) || app.staticTexts["Todos"].waitForExistence(timeout: 5))
        sleep(4)
        shot(app, "ios-session-detail")
        swipeBack(app)
        // A second, working session: its transcript streaming in.
        if let live = env["POOLTIME_UITEST_OPEN_LIVE"], !live.isEmpty {
            let row = app.staticTexts[live].firstMatch
            XCTAssertTrue(row.waitForExistence(timeout: 5))
            row.tap()
            sleep(5)
            shot(app, "ios-session-transcript")
            swipeBack(app)
        }
    }

    /// The iOS back gesture: a swipe in from the left edge returns to the sessions list.
    private func swipeBack(_ app: XCUIApplication) {
        let start = app.coordinate(withNormalizedOffset: CGVector(dx: 0.01, dy: 0.5))
        start.press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.85, dy: 0.5)))
        let live = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH %@", "Live")).firstMatch
        XCTAssertTrue(live.waitForExistence(timeout: 5), "edge swipe did not return to the sessions list")
        sleep(1)
    }

    /// The notification permission prompt (asked once, up front) is answered so it is not in the shots.
    private func allowNotifications() {
        let allow = XCUIApplication(bundleIdentifier: "com.apple.springboard").buttons["Allow"]
        if allow.waitForExistence(timeout: 3) { allow.tap() }
    }

    private func tapOrAt(_ app: XCUIApplication, _ element: XCUIElement, x: CGFloat, y: CGFloat) {
        if element.waitForExistence(timeout: 3) { element.tap() } else { app.coordinate(withNormalizedOffset: CGVector(dx: x, dy: y)).tap() }
    }

    private func shot(_ app: XCUIApplication, _ name: String) {
        guard let dir = env["POOLTIME_UITEST_SHOTS"], !dir.isEmpty else { return }
        let png = app.screenshot().pngRepresentation
        try? png.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name).png"))
    }
}
