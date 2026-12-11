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
        shot(app, "ios-onboarding-prefilled")
        let join = app.buttons["Join"]
        XCTAssertTrue(join.waitForExistence(timeout: 5))
        join.tap()

        XCTAssertTrue(live.waitForExistence(timeout: 20))
        sleep(1)
        shot(app, "ios-sessions")
        try openSession(app)
        try chat(app)
        try pool(app)
    }

    /// With `POOLTIME_UITEST_CHAT` (a message) set, open the Chat tab, start a conversation, send
    /// the message and wait for the streamed answer (the server must be inside a pool, or fake one).
    private func chat(_ app: XCUIApplication) throws {
        guard let message = env["POOLTIME_UITEST_CHAT"], !message.isEmpty else { return }
        app.buttons["Chat"].firstMatch.tap()
        sleep(3)
        shot(app, "ios-chat-list")
        // Compose's accessibility tree can lag a navigation; fall back to the FAB's place.
        tapOrAt(app, app.descendants(matching: .any)["New chat"].firstMatch, x: 0.79, y: 0.78)
        sleep(3)
        tapOrAt(app, app.textViews.firstMatch.exists ? app.textViews.firstMatch : app.textFields.firstMatch, x: 0.48, y: 0.93)
        sleep(1)
        app.typeText(message)
        sleep(1)
        tapOrAt(app, app.buttons["Send"].firstMatch, x: 0.92, y: 0.93)
        sleep(2)
        shot(app, "ios-chat-streaming")
        let done = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", "Want me to")).firstMatch
        _ = done.waitForExistence(timeout: 30)
        sleep(1)
        shot(app, "ios-chat")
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
        XCTAssertTrue(app.staticTexts["Claude is asking"].waitForExistence(timeout: 20) || app.staticTexts["Bash"].waitForExistence(timeout: 5))
        sleep(4)
        shot(app, "ios-session-detail")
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
