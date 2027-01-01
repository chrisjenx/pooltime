package dev.pooltime.ui

import android.view.View
import androidx.activity.compose.setContent
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.Lifecycle
import com.github.takahirom.roborazzi.captureRoboImage
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.FlagSource
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.PrInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionState.Blocked
import dev.pooltime.core.proto.SessionState.Done
import dev.pooltime.core.proto.SessionState.Working
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.components.FLAG_TEXT
import dev.pooltime.ui.components.NEEDS_YOU_BAR
import dev.pooltime.ui.screens.PROFILE_CHIP
import dev.pooltime.ui.screens.transcript.QUESTION_CARD
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.test.TestCoroutineScheduler
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.After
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

/**
 * Sessions with a needs-you flag in the whole app, over a [FakeServer]: the list, the session's bar
 * and dismissing one. Screenshots go to `ui/build/outputs/roborazzi/needs-you/` with
 * `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h914dp-xxhdpi")
class NeedsYouTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val min = 60_000L
    private val now = System.currentTimeMillis()
    private val phone = NeedsYou("Plug in your iPhone", source = FlagSource.Agent, since = now - 7 * 60 * min - 5_000)
    private val mock = NeedsYou("Send feedback on the cart mock", blocked = true, FlagSource.Shell, "b1", since = now - 40 * min - 5_000)
    private val long = "Unlock the iPhone, tap Trust on the dialog and keep it plugged in until the device tests have run on both devices"

    private var order = 100L

    private fun sess(id: String, name: String, state: SessionState, mins: Long, detail: String?, machine: String = "mini-1", pr: Long = 0, activity: Activity? = Activity(ActivityKind.Active)) =
        FleetSession(
            machine = machine,
            sessionId = id,
            name = name,
            cwd = "/home/user/git/shop-app",
            projectDir = "/home/user/git/shop-app",
            state = state,
            status = if (state == Blocked) SessionStatus.Waiting else SessionStatus.Busy,
            detail = if (state == Blocked) null else detail,
            needs = if (state == Blocked) detail else null,
            createdAt = now - mins * min - 5_000,
            finishedAt = if (state == Done) now - mins * min - 5_000 else null,
            order = order--,
            prs = if (pr > 0) listOf(PrInfo(number = pr, state = "open", url = "https://example.com/pr/$pr", title = "A change")) else emptyList(),
            activity = activity.takeIf { state == Working },
        )

    private val tests = sess("tests", "device tests", Working, 2 * 24 * 60, "Running the unit tests on the simulator", pr = 412).copy(needsYou = phone)

    /** The design's list. */
    private val fleet = Snapshot(
        machines = listOf("laptop", "mini-1", "mini-2").map { MachineInfo(name = it, online = true, capabilities = listOf("reply")) },
        sessions = listOf(
            sess("notes", "release notes", Working, 24 * 60, "Drafting the 2.4 changelog", "laptop").copy(pinned = true),
            sess("copy", "checkout-copy", Blocked, 180, "Which line should the empty cart show? Keep the short one, or the friendly one with the picture?", pr = 88),
            tests,
            sess("mock", "mock review", Done, 3 * 24 * 60, null, "laptop").copy(needsYou = mock),
            sess("push", "push setup", Blocked, 2 * 24 * 60, "Which bundle id should the test build use?", "mini-2", pr = 415)
                .copy(needsYou = NeedsYou("Add the APNs key to Bitwarden", source = FlagSource.Agent, since = now - 121 * min)),
            sess("coupon", "coupon stacking", Working, 25, "Running the checkout tests", pr = 91),
            sess("index", "search index", Working, 60, "Rebuilding the index", "mini-2"),
            sess("spike", "analytics spike", Working, 300, null, "laptop", activity = Activity(ActivityKind.Idle, "idle", since = now - 300 * min)),
            sess("night", "nightly run", Working, 180, "Waiting for the test iPad", "mini-2").copy(automated = Automated(), needsYou = phone.copy(what = "Plug in the test iPad")),
        ),
    )

    private val asks = """{"questions":[{"question":"Which bundle id should the test build use?","header":"Bundle id","multiSelect":false,
        "options":[{"label":"The store one","description":"One app on the phone"},{"label":"A new one ending in .test","description":"Both side by side"}]}]}"""

    private val server = FakeServer(
        fleet,
        mapOf(
            "tests" to listOf(
                TranscriptEntry(1, "u1", role = "user", blocks = listOf(Block("text", "Run the device tests"))),
                TranscriptEntry(2, "a1", role = "assistant", blocks = listOf(Block("text", "I'll run the device tests as soon as the iPhone shows up. Meanwhile I'm running the unit tests on the simulator."))),
            ),
            "push" to listOf(
                TranscriptEntry(1, "u1", role = "user", blocks = listOf(Block("text", "Set up push"))),
                TranscriptEntry(2, "a1", role = "assistant", blocks = listOf(Block("text", "The app side is done."), Block("tool_use", id = "q1", name = "AskUserQuestion", input = Json.parseToJsonElement(asks)))),
            ),
        ),
    )

    private lateinit var view: View
    private lateinit var koin: KoinApplication

    /** The core module is one object for every test: its instances go with the app that made them. */
    @After
    fun tearDown() {
        rule.endApp(koin)
        AppForeground.set(false)
    }

    /** The 5 seconds in which a dismissal can be taken back never run out: a slow machine took longer to get to Undo. */
    private fun show(theme: ThemeMode = ThemeMode.Light, open: String? = null) {
        koin = koinApplication { modules(server.modules(theme) + module { single { CoroutineScope(SupervisorJob() + UnconfinedTestDispatcher(TestCoroutineScheduler())) } }) }
        compose()
        until("the list") { rule.onAllNodesWithText("Live · 3/3 machines").fetchSemanticsNodes().isNotEmpty() }
        if (open != null) open(open)
    }

    /** As the app's activity does when it is made, again after a rotation. */
    private fun compose() {
        rule.activityRule.scenario.onActivity {
            it.setContent {
                view = LocalView.current
                KoinIsolatedContext(koin) { PooltimeApp() }
            }
        }
    }

    /** As a tapped notification does. */
    private fun open(id: String) {
        DeepLinks.handle("pooltime://session/$id")
        val name = server.snapshot.sessions.first { it.sessionId == id }.name
        until("its screen") { rule.onAllNodesWithTag(dev.pooltime.ui.components.COMPOSER_ACTIONS).fetchSemanticsNodes().isNotEmpty() || rule.onAllNodesWithTag(QUESTION_CARD).fetchSemanticsNodes().isNotEmpty() }
        rule.onAllNodesWithText(name).fetchSemanticsNodes().isNotEmpty()
    }

    private fun until(what: String, done: () -> Boolean) {
        rule.waitUntil(what, 10_000) { done() }
        rule.waitForIdle()
    }

    private fun gone(text: String) = until("no $text") { rule.onAllNodesWithText(text).fetchSemanticsNodes().isEmpty() }

    private fun shown(text: String) = until(text) { rule.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty() }

    private fun shot(name: String) = captureScreenRoboImage("build/outputs/roborazzi/needs-you/$name.png")

    private fun SemanticsNodeInteraction.layout(): TextLayoutResult {
        val out = mutableListOf<TextLayoutResult>()
        fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(out)
        return out.first()
    }

    private fun bounds(matcher: SemanticsMatcher): Rect = rule.onNode(matcher, useUnmergedTree = true).fetchSemanticsNode().boundsInRoot

    /** The state dot on the line of the row called [name]: `working` pulses. */
    private fun dot(name: String): String {
        val y = bounds(hasText(name)).center.y
        val dots = rule.onAllNodes(SemanticsMatcher.keyIsDefined(SemanticsProperties.StateDescription), useUnmergedTree = true).fetchSemanticsNodes()
        return dots.first { it.boundsInRoot.top <= y && y <= it.boundsInRoot.bottom && it.boundsInRoot.width < 60 }.config.getOrNull(SemanticsProperties.StateDescription)!!
    }

    @Test
    fun theListSaysWhatEachNeeds() {
        show()
        rule.onNodeWithText("4 need input").assertIsDisplayed()
        rule.onNodeWithContentDescription("4 need input", useUnmergedTree = true).assertExists()
        rule.onNodeWithText("Plug in your iPhone · still working").assertIsDisplayed()
        rule.onNodeWithText("Send feedback on the cart mock").assertIsDisplayed()
        rule.onNodeWithText("Add the APNs key to Bitwarden · Which bundle id should the test build use?").assertIsDisplayed()
        rule.onNodeWithText("Running the unit tests on the simulator").assertDoesNotExist()
        rule.onNodeWithText("7h").assertIsDisplayed()
        assertEquals("working", dot("device tests"))
        assertEquals("still", dot("mock review"))
        assertEquals("still", dot("push setup"))
        // The words are in the question's colour.
        val question = rule.onNodeWithText("Which line should", substring = true).layout().layoutInput.style.color
        assertEquals(question, rule.onNodeWithText("Send feedback on the cart mock").layout().layoutInput.style.color)
        shot("list-light")
    }

    @Test
    fun theListInTheDark() {
        show(ThemeMode.Dark)
        shot("list-dark")
    }

    @Test
    fun outsideNeedsInputTheRowSaysNeedsYou() {
        server.snapshot = fleet.copy(sessions = fleet.sessions.map { if (it.sessionId == "notes") it.copy(needsYou = phone.copy(what = "Sign the release build")) else it })
        show()
        rule.onNodeWithText("needs you: Sign the release build · still working").assertIsDisplayed()
        rule.onNodeWithText("5 need input").assertIsDisplayed()
        fun scrollTo(text: String) = rule.onNode(hasScrollToNodeAction()).performScrollToNode(hasText(text))
        scrollTo("Automated")
        rule.onNodeWithText("1 waiting").assertIsDisplayed()
        rule.onNodeWithText("Automated").performClick()
        rule.waitForIdle()
        scrollTo("nightly run")
        rule.onNodeWithText("needs you: Plug in the test iPad · still working").assertExists()
        rule.onNodeWithText("By folder").performClick()
        rule.waitForIdle()
        scrollTo("device tests")
        rule.onNodeWithText("needs you: Plug in your iPhone · still working").assertExists()
        shot("by-folder-light")
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun aLongOneKeepsItsEndAtFontScale2() {
        server.snapshot = fleet.copy(sessions = listOf(tests.copy(needsYou = phone.copy(what = long)), fleet.sessions[1]))
        show()
        val row = rule.onNodeWithTag(FLAG_TEXT, useUnmergedTree = true)
        val text = row.layout()
        assertTrue(text.layoutInput.text.text, text.layoutInput.text.text.endsWith("… · still working"))
        assertEquals(2, text.lineCount)
        assertTrue("nothing of it is cut by the row", !text.hasVisualOverflow)
        shot("list-long-fs2")
    }

    @Test
    fun aLongOneKeepsItsEnd() {
        server.snapshot = fleet.copy(sessions = listOf(tests.copy(needsYou = phone.copy(what = long)), fleet.sessions[1]))
        show()
        val text = rule.onNodeWithTag(FLAG_TEXT, useUnmergedTree = true).layout()
        assertTrue(text.layoutInput.text.text, Regex("Unlock the iPhone, tap Trust on .*… · still working").matches(text.layoutInput.text.text))
        assertEquals(2, text.lineCount)
    }

    @Test
    fun theMenuDismissesAndUndoBringsItBack() {
        show()
        rule.onNodeWithText("device tests").performTouchInput { longClick() }
        shown("Dismiss \"Plug in your iPhone\"")
        val first = bounds(hasText("Dismiss \"Plug in your iPhone\""))
        assertTrue("first in the menu", first.bottom <= bounds(hasText("Pin")).top)
        shot("menu-light")
        rule.onNodeWithText("Dismiss \"Plug in your iPhone\"").performClick()
        shown("Dismissed: Plug in your iPhone")
        gone("Plug in your iPhone · still working")
        rule.onNodeWithText("3 need input").assertIsDisplayed()
        shot("list-dismissed-light")
        rule.onNodeWithText("Undo").performClick()
        shown("Plug in your iPhone · still working")
        gone("Dismissed: Plug in your iPhone")
        assertEquals(emptyList<String>(), server.sent.toList())
    }

    @Test
    fun aRowWithoutAFlagHasNothingToDismiss() {
        show()
        rule.onNodeWithText("coupon stacking").performTouchInput { longClick() }
        shown("Pin")
        rule.onAllNodesWithText("Dismiss", substring = true).fetchSemanticsNodes().let { assertTrue(it.isEmpty()) }
    }

    @Test
    fun theSessionsBarSaysWhatInFull() {
        show(open = "tests")
        val bar = rule.onNodeWithTag(NEEDS_YOU_BAR).assertIsDisplayed()
        rule.onNodeWithText("Needs you: Plug in your iPhone").assertIsDisplayed()
        rule.onNodeWithText("for 7h").assertIsDisplayed()
        rule.onNodeWithText("Working · mini-1 · ~/git/shop-app").assertIsDisplayed()
        shown("Run the device tests")
        assertTrue(bar.fetchSemanticsNode().boundsInRoot.bottom <= bounds(hasText("Run the device tests")).top)
        shot("session-light")
        rule.onNodeWithContentDescription("Details").performClick()
        shown("Needs you")
        rule.onNodeWithText("Plug in your iPhone").assertIsDisplayed()
        shot("details-light")
    }

    @Test
    fun theSessionInTheDark() {
        show(ThemeMode.Dark, open = "tests")
        shown("Run the device tests")
        shot("session-dark")
    }

    @Test
    fun aScriptsFlagSaysWhoseReadingItIs() {
        show(open = "mock")
        rule.onNodeWithText("for 40m · read from a waiting script").assertIsDisplayed()
        rule.onNodeWithText("Needs input · laptop · ~/git/shop-app").assertIsDisplayed()
        shot("session-script-light")
    }

    @Test
    fun aQuestionAndAFlagAreBothInView() {
        show(open = "push")
        until("the card") { rule.onAllNodesWithTag(QUESTION_CARD).fetchSemanticsNodes().isNotEmpty() }
        rule.onNodeWithText("Needs you: Add the APNs key to Bitwarden").assertIsDisplayed()
        rule.onNodeWithTag(QUESTION_CARD).assertIsDisplayed()
        shot("question-light")
    }

    @Test
    fun aQuestionAndAFlagInTheDark() {
        show(ThemeMode.Dark, open = "push")
        until("the card") { rule.onAllNodesWithTag(QUESTION_CARD).fetchSemanticsNodes().isNotEmpty() }
        shot("question-dark")
    }

    @Test
    @Config(qualifiers = "w800dp-h360dp-land-xxhdpi", fontScale = 2.0f)
    fun theBarAndTheQuestionFitInLandscapeAtFontScale2() = barOverAQuestion("question-long-landscape-fs2")

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun theBarAndTheQuestionFitAtFontScale2() = barOverAQuestion("question-long-fs2")

    private fun barOverAQuestion(name: String) {
        server.snapshot = fleet.copy(sessions = fleet.sessions.map { if (it.sessionId == "push") it.copy(needsYou = mock.copy(what = long)) else it })
        show(open = "push")
        until("the card") { rule.onAllNodesWithTag(QUESTION_CARD).fetchSemanticsNodes().isNotEmpty() }
        val said = rule.onNodeWithTag(FLAG_TEXT).layout()
        assertTrue("all of it", !said.hasVisualOverflow && said.layoutInput.text.text == "Needs you: $long")
        val dismiss = rule.onNodeWithText("Dismiss").assertIsDisplayed().layout()
        assertEquals("the button's word is whole", 1, dismiss.lineCount)
        val bar = rule.onNodeWithTag(NEEDS_YOU_BAR).fetchSemanticsNode().boundsInRoot
        val card = rule.onNodeWithTag(QUESTION_CARD).fetchSemanticsNode().boundsInRoot
        shot(name)
        assertTrue("the bar $bar ends above the card $card", bar.bottom <= card.top)
        val note = rule.onNodeWithText("for 40m", substring = true).fetchSemanticsNode()
        assertEquals("the age is in view, whole", note.size.height.toFloat(), note.boundsInRoot.height, 1f)
        assertTrue(note.boundsInRoot.bottom <= bar.bottom)
        assertTrue("a line of the text is in view", rule.onNodeWithTag(FLAG_TEXT).fetchSemanticsNode().boundsInRoot.height >= said.getLineBottom(0) - 1)
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun theBarShowsAllOfItAtFontScale2() {
        server.snapshot = fleet.copy(sessions = listOf(tests.copy(needsYou = phone.copy(what = long)), fleet.sessions[1]))
        show(open = "tests")
        val said = rule.onNodeWithTag(FLAG_TEXT).fetchSemanticsNode()
        assertEquals("no line of it is scrolled away", said.size.height.toFloat(), said.boundsInRoot.height, 1f)
        val bar = rule.onNodeWithTag(NEEDS_YOU_BAR).fetchSemanticsNode().boundsInRoot
        val field = rule.onNodeWithTag(COMPOSER_FIELD).fetchSemanticsNode().boundsInRoot
        assertTrue("the bar $bar ends above the composer $field", bar.bottom < field.top)
        shot("session-long-fs2")
    }

    @Test
    fun dismissAsksNothingAndUndoSendsNothing() {
        show(open = "tests")
        rule.onNodeWithText("Dismiss").performClick()
        shown("Dismissed: Plug in your iPhone")
        rule.onNodeWithTag(NEEDS_YOU_BAR).assertDoesNotExist()
        assertTrue(rule.onAllNodes(isDialog()).fetchSemanticsNodes().isEmpty())
        shot("session-dismissed-light")
        rule.onNodeWithText("Undo").performClick()
        until("the bar") { rule.onAllNodesWithTag(NEEDS_YOU_BAR).fetchSemanticsNodes().isNotEmpty() }
        gone("Dismissed: Plug in your iPhone")
        assertEquals(emptyList<String>(), server.sent.toList())
    }

    private val call = "/sessions/tests/needs-you {\"dismiss\":true,\"since\":${phone.since}}"

    @Test
    fun leavingTheScreenSendsItAndARefusalIsSaidWhereTheOwnerIs() {
        server.refusal = "that couldn't be saved"
        show(open = "tests")
        rule.onNodeWithText("Dismiss").performClick()
        shown("Dismissed: Plug in your iPhone")
        val at = System.currentTimeMillis()
        rule.onNodeWithContentDescription("Back").performClick()
        rule.waitForIdle()
        until("sent") { server.sent.toList() == listOf(call) }
        assertTrue("without waiting for the 5 seconds", System.currentTimeMillis() - at < 4_000)
        // Back in the list, with the reason.
        shown("that couldn't be saved")
        rule.onNodeWithText("Plug in your iPhone · still working").assertIsDisplayed()
    }

    @Test
    fun leavingTheAppSendsIt() {
        show()
        rule.onNodeWithText("device tests").performTouchInput { longClick() }
        shown("Dismiss \"Plug in your iPhone\"")
        rule.onNodeWithText("Dismiss \"Plug in your iPhone\"").performClick()
        shown("Dismissed: Plug in your iPhone")
        val at = System.currentTimeMillis()
        rule.activityRule.scenario.moveToState(Lifecycle.State.CREATED)
        while (server.sent.isEmpty() && System.currentTimeMillis() - at < 4_000) Thread.sleep(20)
        assertEquals(listOf(call), server.sent.toList())
    }

    /** Dismisses the flag of device tests from the list. */
    private fun dismissInTheList() {
        rule.onNodeWithText("device tests").performTouchInput { longClick() }
        shown("Dismiss \"Plug in your iPhone\"")
        rule.onNodeWithText("Dismiss \"Plug in your iPhone\"").performClick()
        shown("Dismissed: Plug in your iPhone")
    }

    @Test
    fun turningThePhoneKeepsTheUndo() {
        show()
        dismissInTheList()
        rule.activityRule.scenario.recreate()
        compose()
        shown("Dismissed: Plug in your iPhone")
        assertEquals(emptyList<String>(), server.sent.toList())
        rule.onNodeWithText("Undo").performClick()
        shown("Plug in your iPhone · still working")
        assertEquals(emptyList<String>(), server.sent.toList())
    }

    @Test
    fun switchingTheProfileKeepsTheUndo() {
        server.snapshot = fleet.copy(sessions = fleet.sessions.mapIndexed { i, s -> if (i % 2 == 0) s.copy(profile = "personal", profileLabel = "Personal") else s.copy(profile = "work", profileLabel = "Work") })
        show()
        dismissInTheList()
        rule.onNodeWithTag(PROFILE_CHIP).performClick()
        until("another profile") { rule.onAllNodesWithText("checkout-copy").fetchSemanticsNodes().isEmpty() || rule.onAllNodesWithText("release notes").fetchSemanticsNodes().isEmpty() }
        rule.onNodeWithText("Undo").assertIsDisplayed().performClick()
        gone("Dismissed: Plug in your iPhone")
        // With nothing held a switch is said as before.
        rule.onNodeWithTag(PROFILE_CHIP).performClick()
        until("said") { rule.onAllNodesWithText("Showing", substring = true).fetchSemanticsNodes().isNotEmpty() }
        assertEquals(emptyList<String>(), server.sent.toList())
    }

    @Test
    fun withAnOldAgentThePageAndTheTitleSayTheSameState() {
        server.noTranscripts = true
        show()
        DeepLinks.handle("pooltime://session/mock")
        shown("Update pooltime on laptop to read this session's conversation here.")
        rule.onNodeWithText("Needs input · laptop · ~/git/shop-app").assertIsDisplayed()
        rule.onNodeWithText("Needs input").assertIsDisplayed()
        // The bar has the flag; no card says it again.
        rule.onNodeWithText("Send feedback on the cart mock").assertDoesNotExist()
        rule.onNodeWithText("Needs you: Send feedback on the cart mock").assertIsDisplayed()
    }

    @Test
    fun theBarHidesWhileTyping() {
        show(open = "tests")
        fun keyboard(px: Int) {
            rule.runOnUiThread {
                val insets = WindowInsetsCompat.Builder().setInsets(WindowInsetsCompat.Type.ime(), Insets.of(0, 0, 0, px)).build()
                ViewCompat.dispatchApplyWindowInsets(view, insets)
            }
            rule.waitForIdle()
        }
        keyboard(800)
        rule.onNodeWithTag(NEEDS_YOU_BAR).assertDoesNotExist()
        keyboard(0)
        rule.onNodeWithTag(NEEDS_YOU_BAR).assertIsDisplayed()
    }

    @Test
    fun aNewFlagIsACueOverTheScreen() {
        val quiet = fleet.copy(sessions = fleet.sessions.map { if (it.sessionId == "tests") it.copy(needsYou = null) else it })
        server.snapshot = quiet
        AppForeground.set(true)
        show()
        shown("coupon stacking")
        server.push(fleet)
        shown("device tests needs you: Plug in your iPhone")
        rule.onNode(hasText("Open") and hasAnyAncestor(hasTestTag(WAITING_CUE))).performClick()
        until("the bar") { rule.onAllNodesWithTag(NEEDS_YOU_BAR).fetchSemanticsNodes().isNotEmpty() }
        // Settled: the bar goes by itself.
        server.push(quiet)
        until("no bar") { rule.onAllNodesWithTag(NEEDS_YOU_BAR).fetchSemanticsNodes().isEmpty() }
    }
}
