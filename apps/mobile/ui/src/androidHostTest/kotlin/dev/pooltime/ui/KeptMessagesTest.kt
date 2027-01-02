package dev.pooltime.ui

import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshots.Snapshot as ComposeSnapshot
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import com.github.takahirom.roborazzi.captureRoboImage
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.HeldBy
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.WaitsOn
import dev.pooltime.core.outbox.Why
import dev.pooltime.core.proto.AskedOption
import dev.pooltime.core.proto.AskedQuestion
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.OpenQuestion
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.KeptUi
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.screens.KEPT_BAR
import dev.pooltime.ui.screens.transcript.KEPT_BUBBLE
import dev.pooltime.ui.screens.transcript.KEPT_LINE
import dev.pooltime.ui.screens.transcript.KeptActions
import dev.pooltime.ui.screens.transcript.KeptBubble
import dev.pooltime.ui.screens.transcript.LocalKeptActions
import dev.pooltime.ui.screens.transcript.QUESTION_CARD
import dev.pooltime.ui.screens.transcript.QUESTION_SUBMIT
import dev.pooltime.ui.screens.transcript.keptWords
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinIsolatedContext
import org.koin.core.KoinApplication
import org.koin.dsl.koinApplication
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * A message sent from the phone stays on screen and says where it is until the conversation shows
 * it (#451). Screenshots go to `ui/build/outputs/roborazzi/kept/` with
 * `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h914dp-xxhdpi")
class KeptMessagesTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()
    private var app: KoinApplication? = null
    private val did = ArrayList<String>()

    @After
    fun tearDown() {
        rule.endApp(app)
    }

    private fun kept(text: String, d: Delivery, id: String = text, answer: Boolean = false, count: Int = 1) =
        Item.UserText("pending:$id", text, 0, null, pending = true, kept = KeptUi(id, d, answer = answer, count = count, machine = "mini-2"))

    private fun bubbles(vararg items: Item.UserText, theme: ThemeMode = ThemeMode.Light) = rule.activity.setContent {
        PooltimeTheme(theme) { Bubbles(items.toList()) }
    }

    @Composable
    private fun Bubbles(items: List<Item.UserText>) {
        CompositionLocalProvider(LocalKeptActions provides KeptActions({ did += "again $it" }, { did += "edit $it" }, { did += "delete $it" }, onQuestion = { did += "question" }, onHeld = { id, answer -> did += "held $id $answer" })) {
            Column(Modifier.background(MaterialTheme.colorScheme.background).fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
                for (i in items) KeptBubble(i, i.kept!!, LinkHandler { })
            }
        }
    }

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/kept/$name.png")
    private fun screen(name: String) = captureScreenRoboImage("build/outputs/roborazzi/kept/$name.png")

    private val calm = arrayOf(
        kept("Use the staging database", Delivery.Sending),
        kept("Skip the slow tests", Delivery.Waiting(WaitsOn.Connection)),
        kept("Rebase it first", Delivery.Waiting(WaitsOn.Machine("mini-2"))),
        kept("Then open a PR", Delivery.Waiting(WaitsOn.Another(null))),
        kept("Update the notes too", Delivery.Waiting(WaitsOn.Another("mini-2 did not answer in time"), maybe = true)),
        kept("Also rename the tab", Delivery.Held(HeldBy.Work)),
        kept("And bump the version", Delivery.Held(HeldBy.Question)),
        kept("Start with the login page", Delivery.Held(HeldBy.Approval("approve Bash"))),
        kept("Keep the old endpoint", Delivery.Waiting(WaitsOn.Question())),
    )
    private val long = "Before you merge, three things. First, rename the flag to match the docs. Second, the migration has to run before the deploy, not after, " +
        "so move that step up. Third, leave the old endpoint in for one more release and log a warning when it is called."
    private val stuck = arrayOf(
        kept("Rebase onto main", Delivery.Refused(Why.QuestionOver), answer = true),
        kept("Ship it", Delivery.Refused(Why.Gone)),
        kept("Here are the logs", Delivery.Refused(Why.Said("the message is too long"))),
        kept(long, Delivery.Unsure(), id = "long"),
        kept("Are you done?", Delivery.NotSeen),
    )

    private val branch = "Which branch should this go on?"
    private val endpoint = "The migration has to run before the deploy, and the old endpoint still has callers. Should it stay for one more release, or go now?"
    private val held = arrayOf(
        kept("Keep the old endpoint", Delivery.Waiting(WaitsOn.Question(branch))),
        kept("And bump the version", Delivery.Waiting(WaitsOn.Question(branch, refused = true))),
        kept("Skip the slow tests", Delivery.Waiting(WaitsOn.Question(endpoint))),
    )

    @Test
    fun aMessageThatWaitsForAQuestionNamesItAndCanGo() {
        bubbles(*held)
        shot("question")
        rule.onNodeWithContentDescription("Send now: Keep the old endpoint").performClick()
        assertEquals(listOf("held Keep the old endpoint false"), did)
    }

    /** With the clock held: the change, and the frames that draw it. */
    private fun shows(d: Delivery.Waiting, set: (Delivery.Waiting) -> Unit) {
        rule.runOnUiThread {
            set(d)
            ComposeSnapshot.sendApplyNotifications()
        }
        repeat(3) {
            rule.mainClock.advanceTimeByFrame()
            rule.waitForIdle()
        }
    }

    /** "Send as my answer" comes where "Send now" was: a second tap on that must not answer. */
    @Test
    fun theAnswerButtonTakesNoTapAtFirst() {
        var d by mutableStateOf(Delivery.Waiting(WaitsOn.Question(branch)))
        rule.activity.setContent { PooltimeTheme(ThemeMode.Light) { Bubbles(listOf(kept("Ship it", d, id = "m"))) } }
        rule.onNodeWithContentDescription("Send now: Ship it").performClick()
        rule.mainClock.autoAdvance = false
        shows(Delivery.Waiting(WaitsOn.Question(branch, checking = true))) { d = it }
        rule.onNodeWithContentDescription("Checking…: Ship it").assertIsNotEnabled()
        shows(Delivery.Waiting(WaitsOn.Question(branch, refused = true))) { d = it }
        rule.onNodeWithContentDescription("Send as my answer: Ship it").performClick()
        rule.mainClock.advanceTimeBy(1_100)
        assertEquals(listOf("held m false"), did)
        rule.onNodeWithContentDescription("Send as my answer: Ship it").performClick()
        assertEquals(listOf("held m false", "held m true"), did)
        // Another question under the same words: not what the finger was going for.
        shows(Delivery.Waiting(WaitsOn.Question("Delete the branch?", refused = true))) { d = it }
        rule.onNodeWithContentDescription("Send as my answer: Ship it").performClick()
        assertEquals(listOf("held m false", "held m true"), did)
    }

    @Test
    fun noQuestionIsNamedWhereNoneIsKnown() {
        val unknown = KeptUi("m", Delivery.Waiting(WaitsOn.Question(refused = true)))
        assertEquals("Not sent yet" to "Claude would take it as your answer to its open question", keptWords(unknown))
        val long = KeptUi("m", Delivery.Waiting(WaitsOn.Question("Should the migration that moves every old row into the new table run before the deploy or after it?")))
        assertEquals("sends after you answer “Should the migration that moves every old row into the new…”", keptWords(long).second)
    }

    @Test
    fun whileItsMachineLooks() {
        bubbles(kept("Keep the old endpoint", Delivery.Waiting(WaitsOn.Question(branch, checking = true))))
        shot("question-checking")
    }

    @Test
    fun aQuestionWaitInTheDark() {
        bubbles(*held, theme = ThemeMode.Dark)
        shot("question-dark")
    }

    @Test
    @Config(sdk = [35], qualifiers = "w360dp-h780dp-xxhdpi", fontScale = 2.0f)
    fun aQuestionWaitAtFontScale2() {
        bubbles(*held)
        shot("question-font-2")
    }

    /** The session's machine keeps it, as the session didn't start: nothing says that it was sent. */
    @Test
    fun whatItsMachineKeepsIsNotCalledSent() {
        val d = Delivery.Held(HeldBy.Machine("the reply is queued: the session could not be started. Open it in pooltime view to see why; it gets the reply when it starts"))
        bubbles(kept("Start with the login page", d))
        rule.onNodeWithText("Not delivered yet · the reply is queued: the session could not be started. Open it in pooltime view to see why; it gets the reply when it starts").assertIsDisplayed()
        shot("machine-keeps")
        assertEquals("2 messages not delivered yet", keptWords(KeptUi("m", d, count = 2, machine = "mini-2")).first)
        assertEquals("Sent", keptWords(KeptUi("m", Delivery.Held(HeldBy.Work), machine = "mini-2")).first)
    }

    @Test
    fun whereAMessageIsWhenItGoesByItself() {
        bubbles(*calm)
        for (t in listOf(
            "Sending…", "Not sent yet · no connection, sends when you're back online", "Not sent yet · sends when mini-2 is back online",
            "Not sent yet · couldn't reach mini-2, trying again", "Sent · Claude reads it at its next step", "Sent · Claude reads it after you answer its question",
            "Sent · Claude reads it after you answer in a terminal: “approve Bash”",
        )) rule.onNodeWithText(t).assertIsDisplayed()
        // Nothing to do, so no buttons but the one under what waits for a question.
        rule.onAllNodesWithText("Delete").fetchSemanticsNodes().let { assertEquals(0, it.size) }
        shot("by-itself")
        // What can be done is a long press away.
        rule.onNodeWithText("Then open a PR").performTouchInput { longClick() }
        assertEquals(2, rule.onAllNodesWithText("Send now").fetchSemanticsNodes().size)
        screen("menu")
        rule.onNodeWithText("Edit").performClick()
        // One that waits for the question's answer can't go before it; its line shows the question.
        rule.onNodeWithText("Keep the old endpoint").performTouchInput { longClick() }
        rule.onNodeWithText("Copy").assertIsDisplayed()
        assertEquals(1, rule.onAllNodesWithText("Send now").fetchSemanticsNodes().size)
        rule.onNodeWithText("Edit").performClick()
        // One that may have arrived isn't edited: it could come twice.
        rule.onNodeWithText("Not confirmed yet · mini-2 did not answer in time, trying again").assertIsDisplayed()
        rule.onNodeWithText("Update the notes too").performTouchInput { longClick() }
        assertEquals(2, rule.onAllNodesWithText("Send now").fetchSemanticsNodes().size)
        rule.onNodeWithText("Edit").assertDoesNotExist()
        rule.onNodeWithText("Copy").performClick()
        // A screen reader hears a button by what it does; the bubble says the sentence.
        rule.onNodeWithContentDescription("Show the question").performClick()
        assertEquals(listOf("edit Then open a PR", "edit Keep the old endpoint", "question"), did)
    }

    @Test
    fun whatNeedsItsOwnerHasItsButtons() {
        bubbles(*stuck)
        rule.onNodeWithText("Not delivered · that question was already answered").assertIsDisplayed()
        shot("your-call")
        rule.onNodeWithContentDescription("Send as a message: Rebase onto main").performClick()
        rule.onNodeWithContentDescription("Delete: Ship it").performClick()
        rule.onNodeWithContentDescription("Edit: Here are the logs").performClick()
        rule.onNodeWithContentDescription("Send again: Are you done?").performClick()
        assertEquals(listOf("again Rebase onto main", "delete Ship it", "edit Here are the logs", "again Are you done?"), did)
        // A screen reader hears where it is with the message itself.
        val said = rule.onAllNodesWithTag(KEPT_BUBBLE).fetchSemanticsNodes().map { it.config.getOrNull(SemanticsProperties.StateDescription) }
        assertTrue("$said", said.contains("Your message: Can't tell if it arrived · not sent again, so Claude doesn't get it twice"))
    }

    @Test
    fun inTheDark() {
        bubbles(calm[1], calm[5], calm[7], stuck[0], stuck[4], theme = ThemeMode.Dark)
        shot("dark")
    }

    @Test
    @Config(sdk = [35], qualifiers = "w360dp-h780dp-xxhdpi", fontScale = 2.0f)
    fun atFontScale2() {
        bubbles(kept("Rebase it", Delivery.Waiting(WaitsOn.Machine("mini-2"))), stuck[0])
        rule.onNodeWithText("Send as a message").assertIsDisplayed()
        shot("font-2")
    }

    @Test
    fun aRunAtTheSamePointSaysItOnce() {
        val d = Delivery.Waiting(WaitsOn.Machine("mini-2"))
        bubbles(kept("Use the staging database", d, count = 0), kept("And skip the slow tests", d, count = 0), kept("Then open a PR", d, count = 3))
        assertEquals(1, rule.onAllNodesWithTag(KEPT_LINE).fetchSemanticsNodes().size)
        rule.onNodeWithText("3 messages not sent yet · send when mini-2 is back online").assertIsDisplayed()
        shot("run")
    }

    // --- The whole app, over a fake server.

    private val asks = """{"questions":[{"question":"Which branch should this go on?","header":"Branch","multiSelect":false,
        "options":[{"label":"Onto main","description":"Rebase first"},{"label":"A new one","description":"Leave main alone"}]}]}"""
    private val now = System.currentTimeMillis()

    private fun sess(id: String, name: String, state: SessionState, machine: String = "mini-1", needs: String? = null) = FleetSession(
        machine = machine, sessionId = id, jobId = "j-$id", name = name, cwd = "/home/user/git/shop-app", projectDir = "/home/user/git/shop-app",
        state = state, status = if (state == SessionState.Blocked) SessionStatus.Waiting else SessionStatus.Busy,
        needs = needs, detail = if (needs == null) "Tidying up the tests" else null, createdAt = now - 600_000,
    )

    private val caps = listOf("reply", "reply_once")
    private val fleet = Snapshot(
        machines = listOf(MachineInfo("mini-1", online = true, capabilities = caps), MachineInfo("mini-2", online = false, capabilities = caps)),
        sessions = listOf(
            sess("ask", "release branch", SessionState.Blocked, needs = "approve Bash"),
            sess("done", "api refactor", SessionState.Done),
            sess("docs", "docs cleanup", SessionState.Working),
        ),
        offlineSessions = listOf(sess("away", "nightly report", SessionState.Working, "mini-2").copy(offlineSince = now - 3_600_000)),
        serverCapabilities = caps,
    )
    private val server = FakeServer(
        fleet,
        mapOf(
            "ask" to listOf(
                TranscriptEntry(1, "u1", role = "user", blocks = listOf(Block("text", "Get the release ready"))),
                TranscriptEntry(2, "a1", role = "assistant", blocks = listOf(Block("text", "The changelog is written. One thing before I push."), Block("tool_use", id = "t1", name = "AskUserQuestion", input = Json.decodeFromString<JsonObject>(asks)))),
            ),
            "done" to listOf(TranscriptEntry(1, "a1", role = "assistant", blocks = listOf(Block("text", "Done. The retry logic is in a module of its own.")))),
        ),
    )

    private fun start(open: String? = null, before: (Outbox) -> Unit = {}) {
        val koin = koinApplication { modules(server.modules()) }.also { app = it }
        rule.runOnUiThread { before(koin.koin.get()) }
        rule.activity.setContent { KoinIsolatedContext(koin) { PooltimeApp() } }
        if (open != null) {
            until(open) { rule.onAllNodesWithText(open).fetchSemanticsNodes().isNotEmpty() }
            rule.onNodeWithText(open).performClick()
        }
    }

    private fun until(what: String, done: () -> Boolean) = rule.waitUntil("$what shows", 10_000) { done() }
    private fun shown(text: String) = until(text) { rule.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty() }

    /** #451: the session asks, an approval is in front, and the answer must not be lost to its owner. */
    @Test
    fun anAnswerStaysInViewWhileTheSessionWaits() {
        start(open = "release branch")
        until("the card") { rule.onAllNodesWithTag(QUESTION_CARD).fetchSemanticsNodes().isNotEmpty() }
        rule.onNodeWithText("Onto main").performClick()
        rule.onNodeWithTag(QUESTION_SUBMIT).performClick()
        shown("Your answer")
        until("the answer sent") { server.sent.isNotEmpty() }
        assertTrue("${server.sent}", server.sent.single().let { "\"dialog\":\"t1\"" in it && "\"picked\":[\"Onto main\"]" in it && "\"send_id\"" in it })
        server.push(fleet)
        rule.onNodeWithTag(KEPT_BUBBLE).assertIsDisplayed()
        assertEquals(0, rule.onAllNodesWithText("after you answer its question", substring = true).fetchSemanticsNodes().size)
        screen("answer-sent")
        // Once the server's own word is back.
        rule.waitUntil("what it waits for shows", 30_000) {
            server.push(fleet)
            rule.onAllNodesWithText("Sent · Claude reads it after you answer in a terminal: “approve Bash”").fetchSemanticsNodes().isNotEmpty()
        }
        rule.onNodeWithText("Message · read after the approval in a terminal").assertIsDisplayed()
        screen("answer-kept")
    }

    /** "Send as the answer" is for the question that was open then. */
    @Test
    fun aMessageMeantForOneQuestionDoesNotAnswerTheNext() {
        fun asking(id: String, question: String) = fleet.copy(
            sessions = fleet.sessions.map { s -> if (s.sessionId == "done") s.copy(state = SessionState.Blocked, status = SessionStatus.Waiting, question = OpenQuestion(id, listOf(AskedQuestion(question, options = listOf(AskedOption("Yes"), AskedOption("No")))))) else s },
        )
        server.push(asking("unwritten:1", "Keep the old endpoint?"))
        start(open = "api refactor")
        shown("Keep the old endpoint?")
        rule.onNodeWithText("Reply in chat").performClick()
        rule.onNode(hasSetTextAction()).performTextInput("Yes, until spring")
        rule.onNodeWithContentDescription("Send").performClick()
        shown("Send as the answer")
        server.push(asking("unwritten:2", "Delete the backups?"))
        rule.waitUntil("it is asked no more", 10_000) { rule.onAllNodesWithText("Send as the answer").fetchSemanticsNodes().isEmpty() }
        assertEquals(emptyList<String>(), server.sent.toList())
        // It is asked again, for the new one (folded, as they are typing), and then goes to that.
        rule.onNode(hasSetTextAction()).assertTextContains("Yes, until spring")
        rule.onNodeWithContentDescription("Send").performClick()
        rule.onNodeWithText("Send as the answer").performClick()
        shown("Your answer")
        until("the answer sent") { server.sent.isNotEmpty() }
        assertTrue("${server.sent}", "\"dialog\":\"unwritten:2\"" in server.sent.single())
    }

    @Test
    fun aMessageToASessionThatIsAwayWaitsForIt() {
        start(open = "nightly report")
        val field = hasSetTextAction()
        until("the composer") { rule.onAllNodes(field).fetchSemanticsNodes().isNotEmpty() }
        rule.onNode(field).performTextInput("Add last week's numbers too")
        rule.onNodeWithContentDescription("Send").performClick()
        shown("Not sent yet · sends when mini-2 is back online")
        assertEquals(0, server.sent.size)
        screen("away")
    }

    private fun message(session: String, name: String, text: String, state: OutState, why: String? = null) =
        OutMessage("m-$session", session, "j-$session", name, text, createdAt = now - 60_000, state = state, tries = 1, why = why)

    @Test
    fun theListSaysWhichMessagesDidNotArrive() {
        start {
            it.add(message("done", "api refactor", "Use the staging database", OutState.Refused, "the message is too long"))
            it.add(message("docs", "docs cleanup", "Skip the old pages", OutState.Unsure))
            it.add(message("away", "nightly report", "Add last week's numbers too", OutState.Waiting))
        }
        shown("Your message wasn't delivered")
        shown("Check your message: it may not have arrived")
        shown("Your message is waiting to send")
        rule.onNodeWithTag(KEPT_BAR).assertIsDisplayed()
        rule.onNodeWithText("Messages to api refactor and 1 other session may not have arrived").assertIsDisplayed()
        screen("list")
    }

    @Test
    fun aRemovedSessionsMessageCanStillBeReadAndCopied() {
        start { it.add(message("old", "old session", "Use the staging database", OutState.Refused, Outbox.GONE)) }
        shown("Your message to old session wasn't delivered")
        rule.onNodeWithText("Open").performClick()
        shown("Not delivered · this session was removed")
        rule.onNodeWithText("Session gone").assertIsDisplayed()
        rule.onNodeWithText("old session").assertIsDisplayed()
        rule.onNodeWithText("Copy").assertIsDisplayed()
        screen("removed")
        rule.onNodeWithText("Delete").performClick()
        shown("Message deleted")
        assertEquals(0, rule.onAllNodesWithTag(KEPT_BUBBLE).fetchSemanticsNodes().size)
        rule.onNodeWithText("Undo").performClick()
        shown("Not delivered · this session was removed")
    }
}
