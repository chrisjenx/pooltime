package dev.pooltime.ui

import androidx.activity.compose.setContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.down
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.moveBy
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.test.up
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.notify.AppForeground
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.screens.board.FOR_YOU_TAB
import dev.pooltime.ui.screens.board.PLACE
import dev.pooltime.ui.screens.board.QUESTIONS_SHEET
import dev.pooltime.ui.screens.prompt.PROMPT_ALLOW
import dev.pooltime.ui.screens.prompt.PROMPT_ANSWERS
import dev.pooltime.ui.screens.prompt.PROMPT_PANEL
import dev.pooltime.ui.screens.prompt.PROMPT_TAKEN
import dev.pooltime.ui.screens.prompt.PROMPT_TEXT
import dev.pooltime.ui.screens.prompt.PROMPT_WORDS
import io.ktor.http.HttpStatusCode
import kotlinx.coroutines.CompletableDeferred
import kotlinx.serialization.json.JsonPrimitive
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
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * Allow and Deny of a permission prompt, in the whole app over a [FakeServer]: in its own session,
 * and first on the list of the session that looks after it.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h914dp-xxhdpi")
class PromptTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val now = System.currentTimeMillis()
    private val folder = "/home/user/git/shop"

    private fun field(name: String, text: String, type: String = "string", more: String = "") =
        """{"name":"$name","type":"$type","text":${JsonPrimitive(text)},"length":${text.length},"lines":${text.lines().size}$more}"""

    private fun prompt(id: String, command: String, minutes: Int = 4, more: String = "", fields: String = "", inCommand: String = "", allowable: Boolean = true, cwd: String = folder) =
        """{"id":"$id","digest":"d-$id","tool":"Bash","input":[${field("command", command, more = inCommand)}$fields],"cwd":"$cwd","asked_at":${now - minutes * 60_000L},"allowable":$allowable$more}"""

    private val tests = "./gradlew :app:testDebugUnitTest --tests '*CardTest*'"
    private val long = (1..60).joinToString("\n") { if (it == 23) "rm -rf dist" else "echo step $it" }

    /** Session `cards` stands still, and `shop` looks after it. */
    private var hooks = listOf("p1")
    private var caps = listOf("reply", Capability.PROMPT_ANSWERS)
    private var serverCaps = listOf(ServerCapability.PROMPT_ANSWERS)
    private var online = true

    /** There is another session that `shop` looks after, and it stands still too. */
    private var third = false
    private fun snapshot(): Snapshot {
        val shop = FleetSession(
            machine = "mini-2", sessionId = "shop", jobId = "shop", name = "Shop assistant", cwd = folder, projectDir = folder,
            state = SessionState.Working, status = SessionStatus.Busy, createdAt = now - 3_600_000, order = 9,
            board = BoardInfo("shop", 1, "1", "$folder/board.json", live = true),
        )
        val cards = shop.copy(sessionId = "cards", jobId = "cards", name = "Shop: cards", board = null, order = 5).let {
            if (hooks.isEmpty()) it else it.copy(state = SessionState.Blocked, status = SessionStatus.Waiting, waitingFor = "permission prompt", needs = "approve Bash", promptHooks = hooks)
        }
        val stock = shop.copy(sessionId = "stock", jobId = "stock", name = "Shop: stock", board = null, order = 1, state = SessionState.Blocked, status = SessionStatus.Waiting, waitingFor = "permission prompt", needs = "approve Bash", promptHooks = listOf("p9"))
        return Snapshot(
            machines = listOf(MachineInfo(name = "mini-2", online = online, capabilities = caps)),
            sessions = if (online) listOfNotNull(shop, cards, stock.takeIf { third }) else emptyList(),
            offlineSessions = if (online) emptyList() else listOf(shop, cards),
            serverCapabilities = serverCaps,
        )
    }

    private val chat = listOf(
        TranscriptEntry(1, "u1", role = "user", blocks = listOf(Block("text", "Add the gift card art and make the card tests pass."))),
        TranscriptEntry(2, "a1", role = "assistant", blocks = listOf(Block("text", "The art is in for all three sizes."))),
    )
    private val server by lazy {
        FakeServer(snapshot(), mapOf("cards" to chat, "shop" to chat)).apply {
            files["$folder/board.json"] = """{"v":1,"title":"shop","manages":["cards","stock"],"questions":[{"id":"Q1","text":"Build the cart card?","options":[{"label":"Yes, build it","send":"Q1: 1","pick":true}]}]}""".encodeToByteArray()
            prompts["cards"] = standing
        }
    }
    private var standing = prompt("p1", tests, fields = "," + field("description", "Run the card tests"), more = ""","asked_before":{"times":2,"allowed_at":${now - 4 * 60_000}}""")

    private lateinit var koin: KoinApplication

    @After
    fun tearDown() {
        koin.close()
        AppForeground.set(false)
    }

    private fun show(session: String = "cards", theme: ThemeMode = ThemeMode.Light) {
        koin = koinApplication { modules(server.modules(theme)) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        shown("Shop assistant")
        DeepLinks.handle("pooltime://session/$session")
    }

    /** What [cards] stands at now. */
    private fun stands(vararg all: Pair<String, String>) {
        hooks = all.map { it.first }
        server.prompts["cards"] = all.joinToString(",") { it.second }
        server.push(snapshot())
    }

    private fun until(what: String, done: () -> Boolean) {
        rule.waitUntil(what, 10_000) {
            rule.waitForIdle()
            done()
        }
        rule.waitForIdle()
    }

    private fun shown(text: String) = until(text) { rule.onAllNodesWithText(text, substring = true).fetchSemanticsNodes().isNotEmpty() }
    private fun gone(text: String) = until("no $text") { rule.onAllNodesWithText(text, substring = true).fetchSemanticsNodes().isEmpty() }
    private fun tagged(tag: String) = until(tag) { rule.onAllNodesWithTag(tag).fetchSemanticsNodes().isNotEmpty() }

    /** What the button for Allow reads: a screen reader hears more ([SemanticsProperties.ContentDescription]). */
    private fun offers(label: String) = until(label) { rule.onAllNodes(hasText(label) and hasAnyAncestor(hasTestTag(PROMPT_ALLOW)), useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty() }
    private val allowButton get() = rule.onNodeWithTag(PROMPT_ALLOW)
    private fun noAllow() = assertTrue(rule.onAllNodesWithTag(PROMPT_ALLOW).fetchSemanticsNodes().isEmpty())
    private fun ready(label: String = allow) {
        offers(label)
        until("$label is on") {
            rule.onAllNodesWithTag(PROMPT_ALLOW).fetchSemanticsNodes().singleOrNull()?.config?.contains(SemanticsProperties.Disabled) == false
        }
        settle()
    }
    private fun denyReady(label: String = "Deny") {
        until("$label is on") { runCatching { rule.onNodeWithText(label).assertIsEnabled() }.isSuccess }
        settle()
    }

    /** The half second is counted by a real clock, the screen's own runs ahead of it here. */
    private fun settle() = Thread.sleep(550)

    private val allow = "Hold to allow once"
    private fun hold(ms: Long = 700) = allowButton.performTouchInput {
        down(center)
        advanceEventTime(ms)
    }.also { rule.mainClock.advanceTimeBy(ms) }
    private fun release() = rule.onAllNodesWithTag(PROMPT_ALLOW).fetchSemanticsNodes().firstOrNull()?.let { allowButton.performTouchInput { up() } }
    private val answers get() = server.sent.filter { "/prompt " in it }
    private fun allowed(id: String) = """/sessions/cards/prompt {"id":"$id","digest":"d-$id","decision":"allow"}"""
    private fun shot(name: String) = captureScreenRoboImage("build/outputs/roborazzi/prompt/$name.png")

    @Test
    fun aHoldAllowsItOnceAndATapDoesNothing() {
        show()
        shown(tests)
        rule.onNodeWithText("Claude Code asks", substring = true).assertIsDisplayed()
        rule.onNodeWithText("It says: Run the card tests").assertIsDisplayed()
        rule.onNodeWithText("3rd time in 10 min, the same as you allowed 4 min ago.").assertIsDisplayed()
        rule.onNodeWithText("Stands still 4m", substring = true).assertExists()
        // In the composer's place.
        rule.onNodeWithTag(COMPOSER_FIELD).assertDoesNotExist()
        ready()
        shot("session")
        allowButton.performTouchInput { down(center); up() }
        shown("Hold until the bar is full. Nothing was sent.")
        // By the finger's time alone: waiting for the screen to rest would hold it to the end.
        rule.mainClock.autoAdvance = false
        fun touch(ms: Long, block: androidx.compose.ui.test.TouchInjectionScope.() -> Unit) {
            allowButton.performTouchInput(block)
            rule.mainClock.advanceTimeBy(ms)
        }
        touch(450) { down(center) }
        rule.onNodeWithText("Keep holding…", useUnmergedTree = true).assertExists()
        shot("holding")
        touch(100) { up() }
        // It slides off, and stays down.
        touch(100) { down(center) }
        touch(2_000) { moveBy(Offset(0f, -600f)) }
        touch(100) { up() }
        rule.mainClock.autoAdvance = true
        rule.waitForIdle()
        assertEquals(emptyList<String>(), answers)
        server.promptGate = CompletableDeferred()
        hold()
        shown("Sending…")
        shot("sending")
        until("sent") { answers.isNotEmpty() }
        assertEquals(listOf(allowed("p1")), answers)
        server.promptGate!!.complete(Unit)
        shown("Allowed once · taken.")
        rule.onNodeWithText("works again", substring = true).assertDoesNotExist()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        stands()
        shown("Allowed once · taken. Shop: cards works again.")
        shot("taken")
        assertEquals(1, answers.size)
    }

    private fun heard() = allowButton.fetchSemanticsNode().config[SemanticsProperties.ContentDescription].single()

    @Test
    fun aScreenReaderAllowsInTwoSteps() {
        standing = prompt("p1", "ls\nrm -rf dist", inCommand = ""","deletes":[2]""")
        show()
        ready("Hold to allow once, with the delete")
        val what = "Allow once, Bash. 1 line deletes: 2. ls ⏎ rm -rf dist"
        assertEquals(what, heard())
        allowButton.performSemanticsAction(SemanticsActions.OnClick)
        rule.waitForIdle()
        assertEquals("$what. Activate again to allow", heard())
        // A double tap that came twice.
        allowButton.performSemanticsAction(SemanticsActions.OnClick)
        rule.waitForIdle()
        assertEquals(emptyList<String>(), answers)
        settle()
        allowButton.performSemanticsAction(SemanticsActions.OnClick)
        until("sent") { answers.size == 1 }
        assertEquals(listOf(allowed("p1")), answers)
    }

    @Test
    fun aScreenReadersHoldIsOneOfTheTwoSteps() {
        val reader = org.robolectric.Shadows.shadowOf(rule.activity.getSystemService(android.view.accessibility.AccessibilityManager::class.java))
        reader.setTouchExplorationEnabled(true)
        show()
        ready()
        hold()
        release()
        until("asked") { heard().endsWith("Activate again to allow") }
        assertEquals(emptyList<String>(), answers)
        // Too late for the second one: it is asked again.
        rule.mainClock.advanceTimeBy(21_000)
        until("asked no more") { !heard().endsWith("Activate again to allow") }
        hold()
        release()
        settle()
        assertEquals(emptyList<String>(), answers)
        hold()
        until("sent") { answers.size == 1 }
    }

    @Test
    fun aFingerThatWasDownBeforeTheNextOneCameMeansTheFirst() {
        show()
        ready()
        server.prompts["cards"] = standing + "," + prompt("p2", "rm -rf dist")
        hooks = listOf("p1", "p2")
        server.push(snapshot())
        shown("1 of 2")
        hold()
        until("sent") { answers.size == 1 }
        shown("rm -rf dist")
        // Still down, and long enough for another one.
        rule.mainClock.advanceTimeBy(3_000)
        release()
        rule.waitForIdle()
        assertEquals(listOf(allowed("p1")), answers)
    }

    @Test
    fun allowComesOnlyAfterTheLastLine() {
        standing = prompt("p1", long, inCommand = ""","deletes":[23]""")
        show()
        offers("Read to the end to allow")
        allowButton.assertIsNotEnabled()
        rule.onNodeWithText("1 line deletes: 23").assertIsDisplayed()
        rule.onNodeWithText("of 60 seen", substring = true).assertIsDisplayed()
        allowButton.performTouchInput { down(center); up() }
        rule.onNodeWithText("Hold until the bar is full", substring = true).assertDoesNotExist()
        shot("long-top")
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(61)
        // Straight to the end: what lies between was not on screen.
        offers("Read the rest to allow")
        allowButton.assertIsNotEnabled()
        rule.onNodeWithText("of 60 not seen yet", substring = true).assertIsDisplayed()
        shot("long-gap")
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(0)
        rule.onNodeWithText("Go to 23 ›").performClick()
        shown("rm -rf dist")
        val end = "Hold to allow once, with the delete"
        ready(end)
        rule.onNodeWithText("All 60 lines seen").assertIsDisplayed()
        shot("long-end")
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(0)
        hold()
        until("sent") { answers.size == 1 }
    }

    @Test
    fun aJumpToWhatDeletesReadsNothingOnTheWay() {
        standing = prompt("p1", (1..200).joinToString("\n") { if (it == 195) "rm -rf dist" else "echo step $it" }, inCommand = ""","deletes":[195]""")
        show()
        offers("Read to the end to allow")
        rule.onNodeWithText("Go to 195 ›").performClick()
        shown("rm -rf dist")
        offers("Read the rest to allow")
        allowButton.assertIsNotEnabled()
        val said = rule.onNodeWithText("of 200 not seen yet", substring = true).fetchSemanticsNode().config[SemanticsProperties.Text].single().text
        val (from, to) = Regex("""Lines (\d+)–(\d+) of 200 not seen yet""").find(said)!!.destructured
        assertTrue(said, from.toInt() < 60 && to.toInt() > 160)
    }

    @Test
    fun theLinesOfTheCommandAreCountedAndOthersAreNamed() {
        standing = prompt("p1", "ls\nrm -rf dist", inCommand = ""","deletes":[2]""", fields = "," + field("env", (1..80).joinToString("\n") { "KEY_$it=1" }))
        show()
        offers("Read to the end to allow")
        rule.onNodeWithText("env: lines 1–", substring = true).assertIsDisplayed()
        repeat(12) { rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { swipeUp() } }
        offers("Hold to allow once, with the delete")
        rule.onNodeWithText("env: all 80 lines seen").assertIsDisplayed()
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(0)
        rule.onNodeWithText("Go to 2 ›").performClick()
        rule.onNodeWithText("rm -rf dist").assertIsDisplayed()
    }

    @Test
    fun namesAreHeldToTheirOrder() {
        standing = prompt("p1", "ls", cwd = "/home/user/\u05D0\u05D1/x", fields = "," + field("\u05D2\u05D3", "1")).replace(""""tool":"Bash"""", """"tool":"\u05D4\u05D5"""")
        show()
        shown("\u202DIn ~/\u05D0\u05D1/x\u202C")
        rule.onNodeWithText("\u202D\u05D2\u05D3\u202C", substring = true).assertIsDisplayed()
        rule.onNodeWithText("\u202D\u05D4\u05D5\u202C", substring = true).assertIsDisplayed()
    }

    @Test
    fun aMarkThatMeltsIntoALetterIsSpelledOut() {
        standing = prompt("p1", "test a =\u0338 b", more = ""","hints":["odd_characters"]""", inCommand = ""","odd":[{"at":8,"char":"\u0338"}]""")
        show()
        shown("test a =<U+0338> b")
        rule.onNodeWithText("Spelled out: 1 character that would be drawn on another.").assertIsDisplayed()
        ready()
        shot("melting")
    }

    @Test
    fun aLineLongerThanTheScreenHasAnEndToo() {
        standing = prompt("p1", "echo " + "a".repeat(6000), cwd = "")
        show()
        offers("Read to the end to allow")
        rule.onNodeWithText("There is more to read").assertIsDisplayed()
        repeat(12) { rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { swipeUp() } }
        ready()
    }

    @Test
    fun theMiddleOfALongLineHasToBeSeenToo() {
        standing = prompt("p1", "echo " + "a".repeat(6000))
        show()
        offers("Read to the end to allow")
        // Straight to the folder under it, which is the end.
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(1)
        shown("In ~/git/shop")
        settle()
        rule.waitForIdle()
        offers("Read to the end to allow")
        allowButton.assertIsNotEnabled()
        repeat(14) { rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { swipeDown() } }
        ready()
    }

    @Test
    fun whatCantBeShownWholeHasNoAllow() {
        standing = prompt("p1", "python3 - <<'EOF'\nimport json", more = ""","gap":"cut"""", allowable = false)
        show(theme = ThemeMode.Dark)
        shown("Too long to show whole here, so it can’t be allowed from here.")
        denyReady()
        noAllow()
        shot("not-whole")
        rule.onNodeWithText("Deny").performClick()
        until("sent") { answers.size == 1 }
        assertTrue(answers.single().endsWith(""""decision":"deny"}"""))
        shown("Denied · taken.")
    }

    @Test
    fun whatIsEasilyOverlookedIsMarked() {
        val command = "ls" + " ".repeat(200) + "; cat /tmp/n\u043Etes"
        standing = prompt("p1", command, more = ""","hints":["odd_characters","blank_run","new_one"],"odd_in":["cwd"]""", inCommand = ""","odd":[{"at":214,"char":"\u043E"}],"odd_more":true""")
        show()
        shown("Some characters may only look like others: marked, and more, not marked.")
        rule.onNodeWithText("It has long blanks. Read on after them.").assertIsDisplayed()
        rule.onNodeWithText("Look closely: new one.").assertIsDisplayed()
        rule.onNodeWithText("ls⟨200 spaces⟩; cat /tmp/n\u043Etes").assertIsDisplayed()
        ready()
        shot("marks")
    }

    @Test
    fun wordsForADenyTakeAllowOffTheScreen() {
        show()
        ready()
        rule.onNodeWithText("Deny with a few words…").performClick()
        tagged(PROMPT_WORDS)
        noAllow()
        rule.onNodeWithTag(PROMPT_WORDS).performTextInput("only the card tests")
        rule.onNodeWithText("Deny with these words").assertIsEnabled()
        shot("deny-words")
        // They stay on the way out and back.
        rule.onNodeWithContentDescription("Back").performClick()
        shown("Shop assistant")
        DeepLinks.handle("pooltime://session/cards")
        shown("only the card tests")
        server.promptReply = HttpStatusCode.Conflict to """{"error":"x","code":"offline"}"""
        denyReady("Deny with these words")
        rule.onNodeWithText("Deny with these words").performClick()
        shown("Not taken: mini-2 can’t be reached.")
        rule.onNodeWithText("only the card tests").assertIsDisplayed()
        shot("away")
        server.promptReply = HttpStatusCode.OK to """{"ok":true}"""
        denyReady("Deny with these words")
        rule.onNodeWithText("Deny with these words").performClick()
        shown("Denied, with your words · taken.")
        assertTrue(answers.last().endsWith(""""decision":"deny","words":"only the card tests"}"""))
    }

    @Test
    fun answeredElsewhereStaysWithoutItsChoices() {
        show()
        ready()
        stands()
        shown("It was answered already.")
        rule.onNodeWithText("Nothing was sent from here.").assertIsDisplayed()
        rule.onNodeWithText(tests).assertIsDisplayed()
        rule.onNodeWithText("Deny").assertDoesNotExist()
        noAllow()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        shot("answered")
        rule.onNodeWithText("Close").performClick()
        until("no panel") { rule.onAllNodesWithTag(PROMPT_PANEL).fetchSemanticsNodes().isEmpty() }
        assertEquals(emptyList<String>(), answers)
    }

    @Test
    fun offlineTheButtonsAreOff() {
        show()
        ready()
        online = false
        server.push(snapshot())
        offers("No connection")
        allowButton.assertIsNotEnabled()
        rule.onNodeWithText("Deny").assertIsNotEnabled()
        shot("offline")
        online = true
        server.push(snapshot())
        ready()
        // Now the phone itself.
        server.cut()
        offers("No connection")
        allowButton.assertIsNotEnabled()
        rule.onNodeWithText("Deny").assertIsNotEnabled()
    }

    @Test
    fun noReplySaysOnlyWhatIsKnown() {
        show()
        ready()
        server.promptReply = null
        hold()
        shown("No reply came, and it still waits there.")
        ready()
        shot("no-reply")
        stands()
        shown("It may have been your answer. You sent an Allow.")
        shot("unknown")
        assertEquals(1, answers.size)
    }

    @Test
    fun withoutTheCapabilityThereIsTheWayToTheSession() {
        serverCaps = listOf("prompt_answers")
        show()
        shown("Answer it there, at a terminal")
        rule.onNodeWithText("Deny").assertDoesNotExist()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        shot("no-buttons")
    }

    @Test
    fun hiddenTheComposerIsBack() {
        show()
        ready()
        rule.onNodeWithText("Hide").performClick()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        noAllow()
        shot("hidden")
        rule.onNodeWithText("Show").performClick()
        ready()
        // Answered while it isn't on screen, there is nothing to say of it.
        rule.onNodeWithText("Hide").performClick()
        rule.mainClock.advanceTimeBy(1_000)
        rule.waitForIdle()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        stands()
        until("no panel") { rule.onAllNodesWithTag(PROMPT_PANEL).fetchSemanticsNodes().isEmpty() }
    }

    @Test
    fun anAssistantHasThemFirst() {
        show("shop")
        shown("Stands still: wants to run a command")
        rule.onNodeWithTag(FOR_YOU_TAB).assertExists()
        rule.onNodeWithText("2 for you").assertIsDisplayed()
        rule.onNodeWithText("1 of 2").assertIsDisplayed()
        rule.onNodeWithText("Shop: cards").assertIsDisplayed()
        ready()
        shot("assistant")
        rule.onNodeWithTag(PLACE).performClick()
        tagged(QUESTIONS_SHEET)
        rule.onNodeWithText("Shop: cards stands still: wants to run a command").assertIsDisplayed()
        shot("assistant-list")
        rule.onNode(hasText("Shop: cards stands still", substring = true) and hasAnyAncestor(hasTestTag(QUESTIONS_SHEET))).performClick()
        until("no sheet") { rule.onAllNodesWithTag(QUESTIONS_SHEET).fetchSemanticsNodes().isEmpty() }
        ready()
        hold()
        shown("Build the cart card?")
        rule.onNodeWithTag(PROMPT_TAKEN).assertIsDisplayed()
        rule.onNodeWithText("1 for you").assertIsDisplayed()
        shot("assistant-next")
        assertEquals(listOf(allowed("p1")), answers)
        assertTrue("the owner answers, not the assistant", server.sent.none { "/reply" in it })
    }

    @Test
    fun openedByItsNameTheButtonsWork() {
        show("shop")
        ready()
        rule.onNodeWithText("Shop: cards").performClick()
        tagged(PROMPT_PANEL)
        ready()
        hold()
        until("sent") { answers.size == 1 }
        shown("Allowed once · taken.")
    }

    @Test
    fun underAnotherScreenTheAssistantForgetsTheCalls() {
        third = true
        server.prompts["stock"] = prompt("p9", "ls stock", minutes = 1)
        show("shop")
        shown("3 for you")
        ready()
        val prompts = koin.koin.get<Prompts>()
        fun known() = prompts.of("stock").value.items.size
        assertEquals(1, known())
        rule.onNodeWithText("Shop: cards").performClick()
        tagged(PROMPT_PANEL)
        rule.waitUntil("forgotten", 10_000) {
            org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(100))
            known() == 0
        }
        rule.onNodeWithContentDescription("Back").performClick()
        until("read again") { known() == 1 }
        ready()
    }

    @Test
    fun andBackAtTheAssistantToo() {
        show("shop")
        ready()
        rule.onNodeWithText("Shop: cards").performClick()
        tagged(PROMPT_PANEL)
        ready()
        rule.onNodeWithContentDescription("Back").performClick()
        until("no panel") { rule.onAllNodesWithTag(PROMPT_PANEL).fetchSemanticsNodes().isEmpty() }
        ready()
        hold()
        until("sent") { answers.size == 1 }
    }

    @Test
    fun anAssistantsPromptAnsweredElsewhereLeavesNothingUnderTheFinger() {
        show("shop")
        ready()
        stands()
        shown("It was answered already.")
        rule.onNodeWithText("1 for you").assertIsDisplayed()
        shot("assistant-answered")
        rule.onNodeWithTag(PROMPT_ANSWERS).assertExists()
        rule.onNodeWithText("Next").performClick()
        shown("Build the cart card?")
        gone("It was answered already.")
    }

    @Test
    fun anAssistantWithoutTheCapabilityOpensTheSession() {
        caps = listOf("reply")
        show("shop")
        shown("Stands still: asks for a permission")
        rule.onNodeWithText("Open the session").performClick()
        shown("The art is in for all three sizes.")
        rule.onNodeWithTag(PROMPT_PANEL).assertExists()
    }
}
