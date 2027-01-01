package dev.pooltime.ui

import androidx.activity.compose.setContent
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.click
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.font.FontWeight
import androidx.lifecycle.Lifecycle
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.MoveStep
import dev.pooltime.core.proto.Moving
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.PrInfo
import dev.pooltime.core.proto.SessionNews
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionState.Blocked
import dev.pooltime.core.proto.SessionState.Done
import dev.pooltime.core.proto.SessionState.Working
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.NewsReader
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.components.COMPOSER_ACTIONS
import dev.pooltime.ui.components.NEWS_STRIP
import dev.pooltime.ui.components.NEWS_TEXT
import dev.pooltime.ui.screens.SESSIONS_COUNTS
import kotlinx.serialization.json.Json
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinIsolatedContext
import org.koin.core.KoinApplication
import org.koin.dsl.koinApplication
import org.koin.dsl.module
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

private const val BUILD = "The test build is on your phone, you can try it now"
private const val LONG = "The test build is on both devices; page 3 of the checklist: sign in first, then open the cart twice, then turn on airplane mode and pay"

/**
 * What a session last told its owner, in the whole app over a [FakeServer]: its row, the banner over
 * another screen, the strip on its own, and when it counts as seen. Screenshots go to
 * `ui/build/outputs/roborazzi/news/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h1180dp-xxhdpi")
class NewsTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val min = 60_000L
    private val now = System.currentTimeMillis()

    /** What the app takes for the time when it judges how long news has been on screen. */
    @Volatile
    private var clock = now

    private var order = 100L

    private fun told(text: String, minsAgo: Long = 2, seen: Boolean = false) = SessionNews(text, (now - minsAgo * min - 5_000) * 1000, seen)

    private fun sess(id: String, name: String, state: SessionState, mins: Long, detail: String?, machine: String = "mini-1", dir: String = "shop", pr: PrInfo? = null, activity: Activity? = Activity(ActivityKind.Active)) =
        FleetSession(
            machine = machine,
            sessionId = id,
            name = name,
            cwd = "/home/user/$dir",
            projectDir = "/home/user/$dir",
            state = state,
            status = if (state == Blocked) SessionStatus.Waiting else SessionStatus.Busy,
            detail = if (state == Blocked) null else detail,
            needs = if (state == Blocked) detail else null,
            createdAt = now - mins * min - 5_000,
            finishedAt = if (state == Done) now - mins * min - 5_000 else null,
            order = order--,
            prs = listOfNotNull(pr?.copy(url = "https://example.com/pr/${pr.number}", title = "A change")),
            activity = activity.takeIf { state == Working },
        )

    private fun open(n: Long) = PrInfo(number = n, state = "open")
    private fun merged(n: Long) = PrInfo(number = n, state = "merged")

    /** The approved list. */
    private val fleet = Snapshot(
        machines = listOf("laptop", "mini-1", "mini-2").map { MachineInfo(name = it, online = true, capabilities = listOf("reply")) },
        sessions = listOf(
            sess("copy", "checkout-copy", Blocked, 180, "Which line should the empty cart show? Keep the short one, or the friendly one?", pr = open(88)),
            sess("mock", "mock review", Done, 40, null, "laptop").copy(needsYou = NeedsYou("Send feedback on the cart mock", blocked = true, since = now - 40 * min - 5_000)),
            sess("tests", "device tests", Working, 420, "Running", pr = open(412)).copy(needsYou = NeedsYou("Plug in your iPhone", since = now - 420 * min - 5_000), news = told("The Android half passed, 212 of 212")),
            sess("push", "push setup", Blocked, 120, "Which bundle id should the test build use?", "mini-2", pr = open(415)).copy(news = told(BUILD)),
            sess("coupon", "coupon stacking", Working, 25, "Running the checkout tests", pr = open(91)),
            sess("index", "search index", Working, 60, "Rebuilding the index", "mini-2", "search", activity = Activity(ActivityKind.Background, "waiting on 2 subagents")),
            sess("photo", "photo upload", Working, 50, "Writing the upload retry", pr = open(402)).copy(news = told(BUILD)),
            sess("tiles", "map tiles", Working, 12, "Reading the tile cache", "mini-2", "maps"),
            sess("trip", "trip dates fix", Done, 24 * 60, "Fixed the dates", dir = "trips", pr = merged(390)).copy(news = told("The fix is live, the 3 bookings it hit are corrected")),
            sess("readme", "tidy README", Done, 120, "Shortened the install section to five steps", "laptop", pr = merged(395)),
            sess("spike", "analytics spike", Working, 300, null, "laptop", "stats", activity = Activity(ActivityKind.Idle, "idle", since = now - 300 * min)),
        ),
    )

    private fun say(n: Long, text: String) = TranscriptEntry(n, "a$n", role = "assistant", blocks = listOf(Block("text", text)))
    private fun call(n: Long, name: String, input: String) =
        TranscriptEntry(n, "a$n", role = "assistant", blocks = listOf(Block("tool_use", id = "t$n", name = name, input = Json.parseToJsonElement(input))))

    private val server = FakeServer(
        fleet,
        mapOf(
            "coupon" to listOf(say(1, "The three totals now share one column. Running the tests."), call(2, "Bash", """{"command":"npm test -- checkout"}""")),
            "photo" to listOf(
                say(1, "The resize worker handles HEIC now. Writing the upload retry next."),
                call(2, "Edit", """{"file_path":"upload/retry.ts"}"""),
                call(3, "Bash", """{"command":"npm test -- upload"}"""),
                say(4, "12 of 12 pass. Moving on to the progress bar."),
                call(5, "Read", """{"file_path":"upload/progress.tsx"}"""),
            ),
            "trip" to listOf(say(1, "Merged. **The fix is live**, the 3 bookings it hit are corrected.")),
        ),
    )

    private lateinit var koin: KoinApplication

    @After
    fun tearDown() {
        rule.endApp(koin)
        AppForeground.set(false)
    }

    private fun show(theme: ThemeMode = ThemeMode.Dark) {
        koin = koinApplication { modules(server.modules(theme) + module { single { NewsReader(get(), get()) { clock } } }) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        until("the list") { rule.onAllNodesWithText("Live · 3/3 machines").fetchSemanticsNodes().isNotEmpty() }
    }

    private fun openSession(id: String) {
        DeepLinks.handle("pooltime://session/$id")
        until("its screen") { rule.onAllNodesWithTag(COMPOSER_ACTIONS).fetchSemanticsNodes().isNotEmpty() }
    }

    private fun until(what: String, done: () -> Boolean) {
        rule.waitUntil(what, 10_000) { done() }
        rule.waitForIdle()
    }

    private fun shown(text: String) = until(text) { rule.onAllNodesWithText(text, substring = true).fetchSemanticsNodes().isNotEmpty() }
    private fun shot(name: String) = captureScreenRoboImage("build/outputs/roborazzi/news/$name.png")

    /** The list with [news] on the row of `photo upload`, and the others without any. */
    private fun only(news: SessionNews?) = fleet.copy(sessions = fleet.sessions.map { it.copy(news = if (it.sessionId == "photo") news else null) })

    private fun touch() {
        rule.onNodeWithTag(SESSIONS_COUNTS).performTouchInput { click(androidx.compose.ui.geometry.Offset(2f, 2f)) }
        rule.waitForIdle()
    }

    private fun later(ms: Long) {
        clock += ms
    }

    private fun seen(id: String, news: SessionNews) = "/sessions/$id/news {\"seen\":${news.at}}"

    private fun row(text: String) = rule.onNode(hasText(text) and hasTestTag(NEWS_TEXT), useUnmergedTree = true)

    private fun SemanticsNodeInteraction.layout(): TextLayoutResult {
        val out = mutableListOf<TextLayoutResult>()
        fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(out)
        return out.first()
    }

    private fun SemanticsNodeInteraction.color(): Color = layout().layoutInput.style.color
    private fun bounds(n: SemanticsNodeInteraction): Rect = n.fetchSemanticsNode().boundsInRoot
    private fun plain(text: String) = rule.onNodeWithText(text, useUnmergedTree = true)

    // The list

    @Test
    fun theApprovedList() {
        show()
        rule.onNodeWithText("4 news").assertIsDisplayed()
        val counts = listOf("4 need input", "4 news", "4 working").map { bounds(rule.onNodeWithText(it)).left }
        assertEquals("second in the row", counts.sorted(), counts)
        val bright = plain("photo upload").color()
        val grey = plain("Running the checkout tests").color()
        assertTrue(bright != grey)
        for (t in listOf("The Android half passed, 212 of 212", "The fix is live, the 3 bookings it hit are corrected")) assertEquals(t, bright, row(t).color())
        // Under what they ask, which stays.
        assertTrue(bounds(plain("Plug in your iPhone · still working")).bottom <= bounds(row("The Android half passed, 212 of 212")).top)
        assertTrue(plain("Which bundle id should the test build use?").layout().lineCount == 1)
        // In place of what it did before.
        assertTrue(rule.onAllNodesWithText("Writing the upload retry").fetchSemanticsNodes().isEmpty())
        rule.onNode(hasScrollToNodeAction()).performScrollToNode(hasText("analytics spike"))
        assertTrue("no word that the header says", rule.onAllNodesWithText("idle").fetchSemanticsNodes().isEmpty())
        rule.onNode(hasScrollToNodeAction()).performScrollToNode(hasText("checkout-copy"))
        rule.waitForIdle()
        shot("list-dark")
    }

    @Test
    fun theListInTheLight() {
        show(ThemeMode.Light)
        shot("list-light")
    }

    @Test
    fun byFolderTheStateLeadsInGreyAndIdleStays() {
        show()
        rule.onNodeWithText("By folder").performClick()
        rule.waitForIdle()
        row("Working · $BUILD").assertExists()
        rule.onNode(hasScrollToNodeAction()).performScrollToNode(hasText("analytics spike"))
        shown("Idle · idle")
        shot("by-folder-dark")
    }

    @Test
    fun seenItIsGreyOnOneLineAndNotCounted() {
        server.snapshot = only(told(LONG, seen = true))
        show()
        val line = row(LONG)
        assertEquals(1, line.layout().lineCount)
        assertEquals(plain("Running the checkout tests").color(), line.color())
        assertTrue(rule.onAllNodesWithText("news", substring = true).fetchSemanticsNodes().isEmpty())
        shot("list-seen-dark")
    }

    @Test
    fun whileItWaitsTheNewsFollowsThat() {
        server.snapshot = fleet.copy(sessions = fleet.sessions.map { if (it.sessionId == "index") it.copy(news = told("Half of the index is rebuilt, search works again")) else it })
        show()
        val line = row("waiting on 2 subagents · Half of the index is rebuilt, search works again").layout()
        assertEquals(2, line.lineCount)
        assertEquals(plain("Running the checkout tests").color(), line.layoutInput.text.spanStyles.first { it.start == 0 }.item.color)
        shot("list-waits-dark")
    }

    @Test
    fun anOfflineSessionKeepsItsNewsUntilItIsSeen() {
        val news = told(BUILD)
        val photo = fleet.sessions.first { it.sessionId == "photo" }.copy(news = news, offlineSince = now - 5 * min)
        server.snapshot = only(null).copy(sessions = listOf(fleet.sessions.first { it.sessionId == "coupon" }), offlineSessions = listOf(photo))
        show()
        rule.onNodeWithText("1 news").assertIsDisplayed()
        assertTrue(bounds(rule.onNode(hasText("reconnecting", substring = true), useUnmergedTree = true)).bottom <= bounds(row(BUILD)).top)
        shot("list-offline-dark")
        later(5_000)
        touch()
        until("the server hears") { seen("photo", news) in server.sent }
        assertTrue(rule.onAllNodesWithText(BUILD).fetchSemanticsNodes().isEmpty())
    }

    @Test
    fun aMoveKeepsItsLine() {
        server.snapshot = fleet.copy(sessions = fleet.sessions.map { if (it.sessionId == "photo") it.copy(moving = Moving(to = "mini-2", from = "mini-1", step = MoveStep.Uploading)) else it })
        show()
        assertTrue(bounds(plain("photo upload")).bottom < bounds(rule.onAllNodesWithText(BUILD, useUnmergedTree = true)[1]).top)
        shot("list-moving-dark")
    }

    // Seen, in the list

    @Test
    fun aTouchFiveSecondsLaterSeesWhatIsWhole() {
        val news = told(BUILD)
        server.snapshot = only(news)
        show()
        touch()
        later(4_000)
        touch()
        assertEquals(emptyList<String>(), server.sent.toList())
        later(1_500)
        rule.waitForIdle()
        assertEquals("time alone sees nothing", emptyList<String>(), server.sent.toList())
        touch()
        until("sent") { server.sent.toList() == listOf(seen("photo", news)) }
        // Grey at once, though the server lists it as new still.
        until("grey") { row(BUILD).color() == plain("Running the checkout tests").color() }
        assertTrue(rule.onAllNodesWithText("1 news").fetchSemanticsNodes().isEmpty())
    }

    @Test
    fun cutTextNeverCounts() {
        server.snapshot = only(told(LONG))
        show()
        assertEquals(2, row(LONG).layout().lineCount)
        assertTrue(row(LONG).layout().hasVisualOverflow)
        shot("list-long-dark")
        later(60_000)
        touch()
        assertEquals(emptyList<String>(), server.sent.toList())
        rule.onNodeWithText("1 news").assertIsDisplayed()
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun atDoubleTextSizeWhatIsCutNeverCounts() {
        val s = only(told(LONG))
        server.snapshot = s.copy(sessions = s.sessions.filter { it.sessionId == "photo" })
        show()
        shot("list-fs2")
        assertTrue(row(LONG).layout().hasVisualOverflow)
        later(60_000)
        touch()
        assertEquals(emptyList<String>(), server.sent.toList())
    }

    @Test
    @Config(qualifiers = "w411dp-h700dp-xxhdpi")
    fun scrolledAwayItDoesntCountUntilItIsBack() {
        val news = told(BUILD)
        server.snapshot = only(news)
        show()
        later(60_000)
        touch()
        assertEquals("below the screen", emptyList<String>(), server.sent.toList())
        rule.onNode(hasScrollToNodeAction()).performScrollToNode(hasText("trip dates fix"))
        rule.waitForIdle()
        touch()
        assertEquals("only just there", emptyList<String>(), server.sent.toList())
        later(5_000)
        touch()
        until("sent") { server.sent.toList() == listOf(seen("photo", news)) }
    }

    @Test
    fun theAppMustBeInFront() {
        server.snapshot = only(told(BUILD))
        show()
        later(6_000)
        rule.activityRule.scenario.moveToState(Lifecycle.State.STARTED)
        rule.activityRule.scenario.moveToState(Lifecycle.State.RESUMED)
        rule.waitForIdle()
        touch()
        assertEquals("its time starts again", emptyList<String>(), server.sent.toList())
    }

    // Its own screen

    private fun strip() = rule.onAllNodesWithTag(NEWS_STRIP).fetchSemanticsNodes()

    private fun touchChat() {
        rule.onNodeWithText("12 of 12 pass", substring = true).performTouchInput { click() }
        rule.waitForIdle()
    }

    @Test
    fun openingItSeesItAndTheStripStaysUntilItCanBeRead() {
        val news = told(BUILD)
        server.snapshot = only(news)
        show()
        openSession("photo")
        until("sent") { server.sent.toList() == listOf(seen("photo", news)) }
        until("the strip") { strip().isNotEmpty() }
        rule.onNode(hasText("2m") and hasAnyAncestor(hasTestTag(NEWS_STRIP))).assertIsDisplayed()
        assertTrue(strip().single().boundsInRoot.bottom <= bounds(rule.onNodeWithText("The resize worker", substring = true)).top)
        shot("session-dark")
        server.push(only(news.copy(seen = true)))
        touchChat()
        assertEquals(1, strip().size)
        later(5_000)
        touchChat()
        until("no strip") { strip().isEmpty() }
        assertEquals(1, server.sent.size)
    }

    @Test
    fun theStripHasAllOfALongOne() {
        server.snapshot = only(told(LONG))
        show()
        openSession("photo")
        until("the strip") { strip().isNotEmpty() }
        assertFalse(rule.onNodeWithText(LONG).layout().hasVisualOverflow)
        shot("session-long-dark")
    }

    @Test
    fun theStripInTheLight() {
        server.snapshot = only(told(BUILD))
        show(ThemeMode.Light)
        openSession("photo")
        until("the strip") { strip().isNotEmpty() }
        shot("session-light")
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun theStripAtDoubleTextSize() {
        server.snapshot = only(told(LONG))
        show()
        openSession("photo")
        until("the strip") { strip().isNotEmpty() }
        assertTrue(strip().single().boundsInRoot.height < 640 * 3 * 0.4f)
        shot("session-long-fs2")
    }

    @Test
    fun newsThatComesWhileItIsOpenNeedsATouch() {
        server.snapshot = only(null)
        AppForeground.set(true)
        show()
        openSession("photo")
        shown("12 of 12 pass")
        val news = told(BUILD, 0)
        server.push(only(news))
        until("the strip") { strip().isNotEmpty() }
        assertTrue("no banner over its own screen", rule.onAllNodesWithText("Open").fetchSemanticsNodes().isEmpty())
        touchChat()
        assertEquals(emptyList<String>(), server.sent.toList())
        later(5_000)
        touchChat()
        until("sent") { server.sent.toList() == listOf(seen("photo", news)) }
        until("no strip") { strip().isEmpty() }
    }

    @Test
    fun aBannerOverTheStripKeepsItFromBeingSeen() {
        server.snapshot = only(null)
        AppForeground.set(true)
        show()
        openSession("photo")
        shown("12 of 12 pass")
        val news = told(BUILD, 0)
        fun both(other: SessionNews?) = only(news).let { all -> all.copy(sessions = all.sessions.map { if (it.sessionId == "coupon") it.copy(news = other) else it }) }
        server.push(both(null))
        until("the strip") { strip().isNotEmpty() }
        server.push(both(told("The totals share a column", 0)))
        shown("The totals share a column")
        later(5_000)
        touchChat()
        assertEquals(emptyList<String>(), server.sent.toList())
        rule.mainClock.advanceTimeBy(11_000)
        until("no banner") { rule.onAllNodesWithText("The totals share a column").fetchSemanticsNodes().isEmpty() }
        later(5_000)
        touchChat()
        until("sent") { server.sent.toList() == listOf(seen("photo", news)) }
    }

    @Test
    fun noStripWhileTheConversationSaysIt() {
        show()
        openSession("trip")
        shown("the 3 bookings it hit are corrected")
        until("sent") { server.sent.size == 1 }
        assertEquals(0, strip().size)
        shot("session-says-it-dark")
    }

    // Another screen

    private fun other(): SessionNews {
        server.snapshot = only(null)
        AppForeground.set(true)
        show()
        openSession("coupon")
        shown("The three totals")
        val news = told(BUILD, 0)
        server.push(only(news))
        shown(BUILD)
        return news
    }

    private fun inCue(text: String) = rule.onNode(hasText(text) and hasAnyAncestor(hasTestTag(WAITING_CUE)), useUnmergedTree = true)

    @Test
    fun overAnotherScreenABannerWhoseOpenSeesIt() {
        val news = other()
        assertEquals(FontWeight.Bold, inCue("photo upload").layout().layoutInput.style.fontWeight)
        assertTrue(bounds(inCue("photo upload")).bottom <= bounds(inCue(BUILD)).top)
        shot("elsewhere-dark")
        assertEquals(emptyList<String>(), server.sent.toList())
        inCue("Open").performClick()
        until("sent") { server.sent.toList() == listOf(seen("photo", news)) }
        shown("12 of 12 pass")
    }

    @Test
    fun theBannerGoingByItselfOrPutAwaySeesNothing() {
        other()
        rule.mainClock.advanceTimeBy(11_000)
        until("no banner") { rule.onAllNodesWithText(BUILD).fetchSemanticsNodes().isEmpty() }
        later(60_000)
        rule.onNodeWithText("The three totals", substring = true).performTouchInput { click() }
        val next = told("Another build is there", -1)
        server.push(only(next))
        shown("Another build is there")
        rule.onNodeWithContentDescription("Dismiss").performClick()
        until("no banner") { rule.onAllNodesWithText("Another build is there").fetchSemanticsNodes().isEmpty() }
        assertEquals(emptyList<String>(), server.sent.toList())
        rule.onNodeWithContentDescription("Back").performClick()
        shown("1 news")
    }

    @Test
    fun seenElsewhereTheBannerGoes() {
        val news = other()
        server.push(only(news.copy(seen = true)))
        until("no banner") { rule.onAllNodesWithText(BUILD).fetchSemanticsNodes().isEmpty() }
    }

    @Test
    fun overTheListItsRowSaysItAlone() {
        server.snapshot = only(null)
        AppForeground.set(true)
        show()
        server.push(only(told(BUILD, 0)))
        shown(BUILD)
        assertEquals(1, rule.onAllNodesWithText(BUILD, useUnmergedTree = true).fetchSemanticsNodes().size)
        assertTrue(rule.onAllNodesWithText("Open").fetchSemanticsNodes().isEmpty())
    }

    @Test
    @Config(qualifiers = "w851dp-h1180dp-xhdpi")
    fun besideTheListItsRowSaysItAlone() {
        server.snapshot = only(null)
        AppForeground.set(true)
        show()
        openSession("coupon")
        shown("The three totals")
        val news = told(BUILD, 0)
        server.push(only(news))
        shown(BUILD)
        assertTrue(rule.onAllNodesWithText("Open").fetchSemanticsNodes().isEmpty())
        shot("unfolded-dark")
        // A touch beside the list counts too: the app is one window.
        later(5_000)
        rule.onNodeWithText("The three totals", substring = true).performTouchInput { click() }
        until("sent") { server.sent.toList() == listOf(seen("photo", news)) }
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun theBannerAtDoubleTextSize() {
        server.snapshot = only(null)
        AppForeground.set(true)
        show()
        openSession("coupon")
        server.push(only(told(LONG, 0)))
        shown("page 3")
        shot("elsewhere-fs2")
    }

    @Test
    fun theBannerInTheLight() {
        server.snapshot = only(null)
        AppForeground.set(true)
        show(ThemeMode.Light)
        openSession("coupon")
        shown("The three totals")
        server.push(only(told(BUILD, 0)))
        shown(BUILD)
        shot("elsewhere-light")
    }

    @Test
    fun anOlderServerWithoutNewsChangesNothing() {
        server.snapshot = only(null)
        show()
        rule.onNodeWithText("Writing the upload retry").assertIsDisplayed()
        assertTrue(rule.onAllNodesWithTag(NEWS_TEXT).fetchSemanticsNodes().isEmpty())
        openSession("photo")
        shown("12 of 12 pass")
        assertEquals(0, strip().size)
        assertEquals(emptyList<String>(), server.sent.toList())
    }
}
