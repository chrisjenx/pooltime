package dev.pooltime.ui

import androidx.compose.ui.test.hasStateDescription
import androidx.compose.ui.test.hasAnyDescendant
import androidx.compose.ui.test.SemanticsMatcher
import dev.pooltime.ui.screens.prompt.CALL_LEAST
import androidx.compose.ui.test.performScrollTo
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.ViewCompat
import androidx.core.graphics.Insets
import androidx.activity.compose.setContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.captureToImage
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
import androidx.compose.ui.test.onRoot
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
import dev.pooltime.core.prompt.lineId
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.SessionNews
import dev.pooltime.core.repo.NewsReader
import org.koin.dsl.module
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.components.NEEDS_YOU_BAR
import dev.pooltime.ui.components.NEWS_STRIP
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
    private val long = (1..100).joinToString("\n") { if (it == 23) "rm -rf dist" else "echo step $it" }

    /** Session `cards` stands still, and `shop` looks after it. */
    private var hooks = listOf("p1")
    private var caps = listOf("reply", Capability.PROMPT_ANSWERS)
    private var serverCaps = listOf(ServerCapability.PROMPT_ANSWERS)
    private var online = true

    /** What the app takes for the time when it judges how long news has been on screen. */
    @Volatile
    private var clock = now

    /** Another session, which `shop` doesn't look after. */
    private var maps: FleetSession? = null
    private var shopHooks = emptyList<String>()
    private var flag: NeedsYou? = null
    private var assistantsFlag: NeedsYou? = null

    /** What `cards` last told its owner. */
    private var news: SessionNews? = null
    private var assistantsNews: SessionNews? = null

    /** Where session `cards` runs now, and where it was started. */
    private var runsIn = folder
    private var startedIn = folder

    /** There is another session that `shop` looks after, and it stands still too. */
    private var third = false
    private fun snapshot(): Snapshot {
        val shop = FleetSession(
            machine = "mini-2", sessionId = "shop", jobId = "shop", name = "Shop assistant", cwd = folder, projectDir = folder,
            state = SessionState.Working, status = SessionStatus.Busy, createdAt = now - 3_600_000, order = 9,
            board = BoardInfo("shop", 1, "1", "$folder/board.json", live = true), news = assistantsNews, needsYou = assistantsFlag,
        ).let { if (shopHooks.isEmpty()) it else it.copy(state = SessionState.Blocked, status = SessionStatus.Waiting, waitingFor = "permission prompt", needs = "approve Bash", promptHooks = shopHooks) }
        val cards = shop.copy(sessionId = "cards", jobId = "cards", name = "Shop: cards", board = null, needsYou = flag, state = SessionState.Working, status = SessionStatus.Busy, waitingFor = null, needs = null, promptHooks = emptyList(), order = 5, cwd = runsIn, projectDir = startedIn, news = news).let {
            if (hooks.isEmpty()) it else it.copy(state = SessionState.Blocked, status = SessionStatus.Waiting, waitingFor = "permission prompt", needs = "approve Bash", promptHooks = hooks)
        }
        val stock = shop.copy(sessionId = "stock", jobId = "stock", name = "Shop: stock", board = null, news = null, needsYou = null, order = 1, state = SessionState.Blocked, status = SessionStatus.Waiting, waitingFor = "permission prompt", needs = "approve Bash", promptHooks = listOf("p9"))
        return Snapshot(
            machines = listOf(MachineInfo(name = "mini-2", online = online, capabilities = caps)),
            sessions = if (online) listOfNotNull(shop, cards, stock.takeIf { third }, maps) else emptyList(),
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
    private var standing = prompt("p1", tests, fields = "," + field("description", "Run the card tests"), more = ""","asked_before":{"times":1,"allowed_at":${now - 4 * 60_000}}""")

    private lateinit var koin: KoinApplication

    @After
    fun tearDown() {
        rule.endApp(koin)
    }

    private fun show(session: String = "cards", theme: ThemeMode = ThemeMode.Light) {
        koin = koinApplication { modules(server.modules(theme) + module { single { NewsReader(get(), get()) { clock } } }) }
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
        rule.onNodeWithText("Same as you allowed 4m ago").assertIsDisplayed()
        rule.onNodeWithText("Stands still 4m", substring = true).assertExists()
        // The bar names the folder already.
        rule.onNodeWithText("In ~/git/shop").assertDoesNotExist()
        // In the composer's place.
        rule.onNodeWithTag(COMPOSER_FIELD).assertDoesNotExist()
        ready()
        assertTrue(filled())
        shot("session")
        allowButton.performTouchInput { down(center); up() }
        shown("Nothing sent: hold until the bar is full.")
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
        shown("Allowed")
        rule.onNodeWithText("it runs", substring = true).assertDoesNotExist()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        stands()
        shown("Allowed, it runs")
        shot("taken")
        assertEquals(1, answers.size)
    }

    /** Allow is filled with its colour, between its edge and its words. */
    private fun filled(): Boolean {
        val b = allowButton.fetchSemanticsNode().boundsInRoot
        val all = rule.onRoot().captureToImage().toPixelMap()
        val inside = all[(b.center.x).toInt(), (b.top + 12).toInt()]
        val beside = all[(b.center.x).toInt(), (b.top - 6).toInt()]
        return inside != beside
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
        // Deny is on: what keeps Allow off is that not all was on screen.
        denyReady()
        allowButton.assertIsNotEnabled()
        rule.onNodeWithText("1 line deletes: 23").assertIsDisplayed()
        allowButton.performTouchInput { down(center); up() }
        rule.onNodeWithText("hold until the bar", substring = true).assertDoesNotExist()
        shot("long-top")
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(100)
        // Straight to the end: what lies between was not on screen.
        until("a gap") { rule.onAllNodes(hasText("Read lines ", substring = true), useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty() }
        allowButton.assertIsNotEnabled()
        shot("long-gap")
        for (row in listOf(20, 40, 60)) {
            rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(row)
            rule.waitForIdle()
        }
        val end = "Hold to allow once, with the delete"
        ready(end)
        shot("long-end")
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(0)
        hold()
        until("sent") { answers.size == 1 }
    }

    @Test
    fun aShortOneThatDeletesSaysSoOnlyWhereItDoes() {
        standing = prompt("p1", "ls\nrm -rf dist", inCommand = ""","deletes":[2]""")
        show()
        ready("Hold to allow once, with the delete")
        rule.onNodeWithText("1 line deletes", substring = true).assertDoesNotExist()
        assertFalse("not filled as one that deletes nothing", filled())
        shot("short-delete")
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
        ready()
        shot("melting")
    }

    @Test
    fun aLineLongerThanTheScreenHasAnEndToo() {
        standing = prompt("p1", "echo " + "a".repeat(6000), cwd = "")
        show()
        offers("Read to the end to allow")
        repeat(12) { rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { swipeUp() } }
        ready()
    }

    @Test
    fun theMiddleOfALongLineHasToBeSeenToo() {
        standing = prompt("p1", "echo " + "a".repeat(6000), cwd = "/home/user/git/other")
        show()
        offers("Read to the end to allow")
        // Straight to the folder under it, which is the end.
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(1)
        shown("In ~/git/other")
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
        shown("Too long to show or check whole: allow it at a terminal.")
        denyReady()
        noAllow()
        shot("not-whole")
        rule.onNodeWithText("Deny").performClick()
        until("sent") { answers.size == 1 }
        assertTrue(answers.single().endsWith(""""decision":"deny"}"""))
        shown("Denied")
    }

    @Test
    fun ofWhatCantBeAllowedOnlyTheStartShows() {
        standing = prompt("p1", (1..30).joinToString("\n") { "echo step $it" }, more = ""","gap":"cut","hints":["blank_run"]""", allowable = false)
        show("shop")
        shown("echo step 8")
        rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { swipeUp() }
        rule.onNodeWithText("echo step 9").assertDoesNotExist()
        rule.onNodeWithText("Look closely", substring = true).assertDoesNotExist()
        noAllow()
        denyReady()
        shot("assistant-not-whole")
        rule.onNodeWithText("Open the session").performClick()
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
    }

    /** Nothing about it looks as if this were all. */
    @Test
    fun ofWhatCantBeAllowedItSaysWhatElseThereIs() {
        standing = prompt(
            "p1", (1..60).joinToString("\n") { if (it == 23) "rm -rf dist" else "echo step $it" }, more = ""","gap":"hidden","agent":"general-purpose"""", allowable = false,
            inCommand = ""","deletes":[23]""", fields = "," + field("timeout", "600", "number") + "," + field("description", "Build it"), cwd = "$folder/.claude/worktrees/art",
        )
        show()
        shown("echo step 8")
        denyReady()
        for (line in listOf("1 line deletes: 23", "Lines 1–8 of 60", "Also: timeout, description", "Asked by its subagent general-purpose", "In ~/git/shop/.claude/worktrees/art")) rule.onNodeWithText(line).assertIsDisplayed()
        noAllow()
        // All of it fits, on the narrow screen too.
        assertEquals(0f, rule.onNodeWithTag(PROMPT_TEXT).fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange].maxValue())
        shot("not-whole-more")
    }

    /** Cut, and something hidden: [gap] is what a newer agent says of it, or an older one. */
    private fun cutAndHidden(gap: String, why: String) {
        standing = prompt(
            "p1", (1..60).joinToString("\n") { if (it == 2) "TOKEN=••• ./sync" else if (it == 23) "rm -rf dist" else "echo step $it" }, more = ""","gap":"$gap"""", allowable = false,
            inCommand = ""","deletes":[23]""", fields = "," + field("content", "x".repeat(32_000)),
        )
        show()
        shown(why)
        rule.onNodeWithText("At least 1 line deletes: 23").assertIsDisplayed()
        rule.onNodeWithText("Lines 1–8 of at least 60").assertIsDisplayed()
        rule.onNodeWithText("Also: content").assertIsDisplayed()
        denyReady()
        noAllow()
        assertFalse(koin.koin.get<Prompts>().allow("cards", "p1", "d-p1"))
        rule.onNodeWithText("Deny").performClick()
        until("sent") { answers.size == 1 }
        assertTrue(answers.single().endsWith(""""decision":"deny"}"""))
    }

    @Test
    fun cutWithSomethingHiddenFromANewerAgent() =
        cutAndHidden("cut", "Too long to show or check whole, and something like a password may be hidden: allow it at a terminal.")

    @Test
    fun cutWithSomethingHiddenFromAnOlderAgent() =
        cutAndHidden("hidden", "Something like a password in it is hidden: allow it at a terminal.")

    @Test
    fun aFieldThatIsntTheMainOneIsNamedAboveItsStart() {
        standing = prompt("p1", "", more = ""","gap":"hidden"""", allowable = false).replace(field("command", ""), field("items", "[1,2]", "array") + "," + field("n", "1", "number"))
        show()
        shown("[1,2]")
        rule.onNodeWithText("items · array").assertIsDisplayed()
        rule.onNodeWithText("Also: n").assertIsDisplayed()
        rule.onNodeWithText("Lines 1", substring = true).assertDoesNotExist()
    }

    private fun withoutInput() = """{"id":"p1","digest":"d-p1","tool":"mcp__shop__sync","input":[],"cwd":"$folder","asked_at":$now,"allowable":true}"""

    @Test
    fun aToolWithoutInputHasSomethingToRead() {
        standing = withoutInput()
        show()
        shown("No input")
        ready()
        shot("no-input")
        hold()
        until("sent") { answers.size == 1 }
        assertEquals(listOf(allowed("p1")), answers)
    }

    @Test
    fun aToolWithoutInputCanBeAllowedOnForYouToo() {
        standing = withoutInput()
        show("shop")
        shown("Wants to use mcp__shop__sync")
        ready()
        hold()
        until("sent") { answers.size == 1 }
        assertEquals(listOf(allowed("p1")), answers)
    }

    /** The session went into a worktree after all of the call was read. */
    @Test
    fun aFolderSaidLaterHasToBeReadToo() {
        standing = prompt("p1", (1..60).joinToString("\n") { "echo step $it" })
        show()
        shown("echo step 1")
        for (row in listOf(15, 30, 45, 59, 0)) {
            rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(row)
            rule.waitForIdle()
        }
        ready()
        runsIn = "$folder/.claude/worktrees/art"
        server.push(snapshot())
        offers("Read to the end to allow")
        denyReady()
        allowButton.assertIsNotEnabled()
        rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(60)
        shown("In ~/git/shop")
        ready()
    }

    @Test
    fun backInTheMainCheckoutTheFolderIsSaid() {
        runsIn = "$folder/.claude/worktrees/art"
        show()
        ready()
        rule.onNodeWithText("In ~/git/shop").assertIsDisplayed()
        assertEquals("Allow once, Bash. $tests. In ~/git/shop", heard())
        // It is in that folder now, too: as ever.
        runsIn = folder
        server.push(snapshot())
        gone("In ~/git/shop")
        assertEquals("Allow once, Bash. $tests", heard())
    }

    /** For you names the folder under the call, which the session's own screen leaves out. */
    @Test
    fun readOnForYouButItsFolderTheSessionsScreenIsEnough() {
        val n = 40
        startedIn = "/home/user/git/cart"
        runsIn = startedIn
        standing = prompt("p1", (1..n).joinToString("\n") { "echo step $it" }, cwd = startedIn)
        show("shop")
        shown("echo step 1")
        val prompts = koin.koin.get<Prompts>()
        fun item() = prompts.of("cards").value.first!!
        val text = rule.onNodeWithTag(PROMPT_TEXT)
        // A little at a time, until the last line was on screen, and no further.
        var steps = 0
        text.performTouchInput { down(center) }
        while (!item().saw(lineId(0, n)) && steps++ < 400) {
            text.performTouchInput { moveBy(Offset(0f, -10f)) }
            rule.waitForIdle()
        }
        text.performTouchInput { up() }
        rule.waitForIdle()
        assertTrue((1..n).all { item().saw(lineId(0, it)) })
        assertFalse("the folder wasn't on screen", item().readAll)
        rule.onNodeWithText("Shop: cards").performClick()
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
        ready()
        rule.onNodeWithText("In ~/git/cart").assertDoesNotExist()
    }

    @Test
    fun whatIsEasilyOverlookedIsMarked() {
        val command = "ls" + " ".repeat(200) + "; cat /tmp/n\u043Etes"
        standing = prompt("p1", command, more = ""","hints":["odd_characters","blank_run","new_one"],"odd_in":["cwd"]""", inCommand = ""","odd":[{"at":214,"char":"\u043E"}],"odd_more":true""")
        show()
        shown("Look closely: possible look-alike letters, marked, and more, not marked; long blanks, more comes after; new one.")
        rule.onNodeWithText("In ~/git/shop").assertIsDisplayed()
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
        shown("Not sent: mini-2 can’t be reached.")
        rule.onNodeWithText("only the card tests").assertIsDisplayed()
        shot("away")
        server.promptReply = HttpStatusCode.OK to """{"ok":true}"""
        denyReady("Deny with these words")
        rule.onNodeWithText("Deny with these words").performClick()
        shown("Denied, with your words")
        assertTrue(answers.last().endsWith(""""decision":"deny","words":"only the card tests"}"""))
    }

    @Test
    fun answeredElsewhereStaysWithoutItsChoices() {
        show()
        ready()
        stands()
        shown("It was answered already.")
        rule.onNodeWithText(tests).assertDoesNotExist()
        rule.onNodeWithText("Claude Code asks", substring = true).assertDoesNotExist()
        rule.onNodeWithText("Deny").assertDoesNotExist()
        noAllow()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        shot("answered")
        rule.onNodeWithContentDescription("Close").performClick()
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
        shown("Allow sent, not confirmed. It still asks.")
        ready()
        shot("no-reply")
        stands()
        shown("It was answered already, maybe by you.")
        shot("unknown")
        assertEquals(1, answers.size)
    }

    @Test
    fun withoutTheCapabilityThereIsTheWayToTheSession() {
        serverCaps = listOf("prompt_answers")
        show()
        shown("Asks for a permission: answer it at a terminal.")
        rule.onNodeWithText("Deny").assertDoesNotExist()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        shot("no-buttons")
    }

    @Test
    fun hiddenTheComposerIsBack() {
        show()
        ready()
        rule.onNodeWithContentDescription("Hide").performClick()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        noAllow()
        shot("hidden")
        rule.onNodeWithText("Show").performClick()
        ready()
        // Answered while it isn't on screen, there is nothing to say of it.
        rule.onNodeWithContentDescription("Hide").performClick()
        rule.mainClock.advanceTimeBy(1_000)
        rule.waitForIdle()
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        stands()
        until("no panel") { rule.onAllNodesWithTag(PROMPT_PANEL).fetchSemanticsNodes().isEmpty() }
    }

    private val told = "The art is on your phone, in all three sizes"
    private fun strip() = rule.onNodeWithTag(NEWS_STRIP).fetchSemanticsNode().boundsInRoot
    private fun panel() = rule.onNodeWithTag(PROMPT_PANEL).fetchSemanticsNode().boundsInRoot

    @Test
    fun withNewsTooThePromptIsWhatWaits() {
        news = SessionNews(told, (now - 120_000) * 1000)
        koin = koinApplication { modules(server.modules(ThemeMode.Light)) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        shown("Shop assistant")
        // On the list: the prompt keeps the row's line, the news goes under it.
        val asks = rule.onNodeWithText("approve Bash", substring = true, useUnmergedTree = true).fetchSemanticsNode().boundsInRoot
        val tells = rule.onNodeWithText(told, useUnmergedTree = true).fetchSemanticsNode().boundsInRoot
        assertTrue(asks.bottom <= tells.top)
        rule.onNodeWithText("2 need input").assertIsDisplayed()
        rule.onNodeWithText("1 news").assertIsDisplayed()
        shot("with-news-list")
        // In the session: once each, and the prompt can be answered.
        DeepLinks.handle("pooltime://session/cards")
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
        tagged(NEWS_STRIP)
        ready()
        assertEquals(1, rule.onAllNodesWithText(told).fetchSemanticsNodes().size)
        assertEquals(1, rule.onAllNodesWithText(tests).fetchSemanticsNodes().size)
        assertTrue(strip().bottom <= panel().top)
        shot("with-news-session")
        hold()
        until("sent") { answers.size == 1 }
        assertEquals(listOf(allowed("p1")), answers)
    }

    /** The assistant's own news stands over it; what the prompt asks can still be read. */
    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun theAssistantsLongNewsLeavesThePromptItsRoom() {
        assistantsNews = SessionNews(List(6) { told }.joinToString(" · "), (now - 120_000) * 1000)
        show("shop")
        tagged(NEWS_STRIP)
        shown("Wants to run a command")
        val text = rule.onNodeWithTag(PROMPT_TEXT).fetchSemanticsNode().boundsInRoot
        assertTrue("$text", text.height >= 100 * 3)
        repeat(8) { rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { swipeUp(durationMillis = 1_000) } }
        shot("with-the-assistants-news")
        ready()
    }

    /** The prompt is what For you shows; what its session told is on that session's row and screen. */
    @Test
    fun onForYouThePromptShowsWithoutItsSessionsNews() {
        news = SessionNews(told, (now - 120_000) * 1000)
        show("shop")
        shown("Wants to run a command")
        ready()
        rule.onNodeWithText(told).assertDoesNotExist()
        rule.onNodeWithTag(NEWS_STRIP).assertDoesNotExist()
        rule.onNode(hasStateDescription("2 waiting")).assertIsDisplayed()
    }

    private fun longWithLongNews() {
        news = SessionNews(List(6) { told }.joinToString(" · "), (now - 120_000) * 1000)
        standing = prompt("p1", long)
        show()
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
        tagged(NEWS_STRIP)
        assertTrue("${strip()} over ${panel()}", strip().bottom <= panel().top)
    }

    @Test
    fun longNewsLeavesALongPromptItsRoom() = longWithLongNews()

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun longNewsLeavesALongPromptItsRoomAtDoubleTextSize() = longWithLongNews()

    @Test
    @Config(qualifiers = "w840dp-h412dp-xxhdpi")
    fun longNewsLeavesALongPromptItsRoomInALowWindow() = longWithLongNews()

    // Nothing may cover it

    private val far = "Another map is ready, with the new colours and all the names in it, and it loads twice as fast as before"
    private fun mapsSession() = FleetSession(
        machine = "mini-2", sessionId = "maps", jobId = "maps", name = "Map tiles", cwd = "/home/user/git/maps", projectDir = "/home/user/git/maps",
        state = SessionState.Working, status = SessionStatus.Busy, createdAt = now - 3_600_000, order = 3,
    )
    private fun mapsTells() {
        maps = mapsSession().copy(news = SessionNews(far, now * 1000))
        server.push(snapshot())
    }
    private fun banners() = rule.onAllNodes(hasAnyAncestor(hasTestTag(WAITING_CUE))).fetchSemanticsNodes().size
    /** To its end, however little of it fits. */
    private fun read(label: String = allow) {
        tagged(PROMPT_TEXT)
        until("$label, all read") {
            rule.onAllNodesWithTag(PROMPT_TEXT).fetchSemanticsNodes().firstOrNull()?.let { rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { swipeUp(durationMillis = 500) } }
            rule.onAllNodes(hasText(label) and hasAnyAncestor(hasTestTag(PROMPT_ALLOW)), useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty()
        }
        ready(label)
    }
    private fun noNewsSeen() = assertTrue(server.sent.filter { "/sessions/maps/news" in it }.toString(), server.sent.none { "/sessions/maps/news" in it })

    /** News of another session comes while the prompt is open: it waits, and is there once that is gone. */
    private fun newsWaits(session: String) {
        maps = mapsSession()
        AppForeground.set(true)
        show(session)
        read()
        mapsTells()
        rule.mainClock.advanceTimeBy(2_000)
        rule.waitForIdle()
        assertEquals(0, banners())
        allowButton.assertIsEnabled()
        hold()
        until("sent") { answers.size == 1 }
        stands()
        shown(far)
        noNewsSeen()
    }

    /** It is there already when the prompt comes: it goes, and comes back. */
    private fun newsGoes(session: String) {
        maps = mapsSession()
        AppForeground.set(true)
        if (session == "shop") {
            // On For you they are at a question, and go back to the prompt.
            show(session)
            until("2 waiting") { rule.onAllNodes(hasStateDescription("2 waiting")).fetchSemanticsNodes().isNotEmpty() }
            rule.onNodeWithContentDescription("Next question").performClick()
            shown("Build the cart card?")
        } else {
            hooks = emptyList()
            show(session)
            shown("The art is in")
        }
        mapsTells()
        shown(far)
        if (session == "shop") rule.onNodeWithContentDescription("Previous question").performSemanticsAction(SemanticsActions.OnClick) else stands("p1" to standing)
        tagged(PROMPT_TEXT)
        assertEquals(0, banners())
        read()
        hold()
        until("sent") { answers.size == 1 }
        stands()
        shown(far)
        noNewsSeen()
    }

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi")
    fun newsWaitsWhileAPromptIsOpenInItsSession() = newsWaits("cards")

    @Test
    fun newsWaitsWhileAPromptIsOpenOnForYou() = newsWaits("shop")

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi")
    fun aBannerGoesWhenAPromptComesInItsSession() = newsGoes("cards")

    @Test
    fun aBannerGoesWhenAPromptComesOnForYou() = newsGoes("shop")

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi")
    fun theCueOfAnotherSessionWaitsToo() {
        maps = mapsSession()
        AppForeground.set(true)
        show()
        read()
        val asks = mapsSession().copy(state = SessionState.Blocked, status = SessionStatus.Waiting, needs = "Which colours?")
        maps = asks
        server.push(snapshot())
        third = true
        server.prompts["stock"] = prompt("p9", "ls stock")
        server.push(snapshot())
        rule.mainClock.advanceTimeBy(2_000)
        rule.waitForIdle()
        assertEquals(0, banners())
        // One is answered elsewhere meanwhile.
        third = false
        server.push(snapshot())
        hold()
        until("sent") { answers.size == 1 }
        stands()
        shown("Map tiles needs you")
        rule.mainClock.advanceTimeBy(11_000)
        rule.waitForIdle()
        rule.onNodeWithText("Shop: stock needs you", substring = true).assertDoesNotExist()
        assertEquals(0, banners())
    }

    /** The screen's own snackbar, over the end of what For you shows. */
    @Test
    fun whatASnackbarCoversWasNotSeen() {
        standing = prompt("p1", (1..60).joinToString("\n") { "echo step $it" }, cwd = "/home/user/git/cart")
        assistantsFlag = NeedsYou("Look at the art", since = now - 60_000)
        show("shop")
        shown("echo step 1")
        rule.onNodeWithText("Dismiss").performClick()
        shown("Dismissed: Look at the art")
        for (row in listOf(20, 40, 61)) {
            rule.onNodeWithTag(PROMPT_TEXT).performScrollToIndex(row)
            rule.waitForIdle()
        }
        offers("A message covers it")
        allowButton.assertIsNotEnabled()
        shot("covered")
        assertFalse("the end is under it", koin.koin.get<Prompts>().of("cards").value.first!!.readAll)
        rule.mainClock.advanceTimeBy(11_000)
        gone("Dismissed: Look at the art")
        ready()
        // All was read, and then something comes over it.
        assistantsFlag = NeedsYou("Look at the sizes", since = now)
        server.push(snapshot())
        shown("Needs you: Look at the sizes")
        ready()
        rule.onNodeWithText("Dismiss").performClick()
        shown("Dismissed: Look at the sizes")
        offers("A message covers it")
        assertTrue(koin.koin.get<Prompts>().of("cards").value.first!!.readAll)
        allowButton.assertIsNotEnabled()
        hold()
        release()
        rule.waitForIdle()
        assertEquals(emptyList<String>(), answers)
    }

    /** What waited is no banner any more where its row says it. */
    @Test
    fun newsThatWaitedIsNoBannerOverItsRow() {
        maps = mapsSession()
        AppForeground.set(true)
        show()
        read()
        mapsTells()
        rule.waitForIdle()
        rule.onNodeWithContentDescription("Back").performClick()
        shown("1 news")
        shown(far)
        rule.mainClock.advanceTimeBy(1_000)
        rule.waitForIdle()
        assertEquals(0, banners())
        noNewsSeen()
    }

    /** The assistant itself stands at a long prompt, with long news: neither the news nor the tabs go under it. */
    private fun assistantsOwn() {
        hooks = emptyList()
        shopHooks = listOf("p1")
        assistantsNews = SessionNews(List(6) { told }.joinToString(" · "), (now - 120_000) * 1000)
        server.prompts["shop"] = prompt("p1", long)
        show("shop")
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
        tagged(NEWS_STRIP)
        assertTrue("${strip()} over ${panel()}", strip().bottom <= panel().top)
        val tab = rule.onNodeWithTag(FOR_YOU_TAB).fetchSemanticsNode().boundsInRoot
        assertTrue("$tab over ${panel()}", tab.bottom <= panel().top)
        assertTrue(rule.onNodeWithTag(PROMPT_TEXT).fetchSemanticsNode().boundsInRoot.height >= 40 * 3)
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi")
    fun anAssistantsOwnPromptLeavesTheBarsTheirRoom() = assistantsOwn()

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun anAssistantsOwnPromptLeavesTheBarsTheirRoomAtDoubleTextSize() = assistantsOwn()

    private fun flagBar() = rule.onNodeWithTag(NEEDS_YOU_BAR).fetchSemanticsNode().boundsInRoot

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun aFlagAndALongPromptAtDoubleTextSize() {
        flag = NeedsYou("Plug in the phone and look at the art in all three sizes, then say which one you like best", since = now - 60_000)
        standing = prompt("p1", (1..12).joinToString("\n") { "echo step $it" })
        show()
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
        tagged(NEEDS_YOU_BAR)
        assertTrue("${flagBar()} over ${panel()}", flagBar().bottom <= panel().top)
        val text = rule.onNodeWithTag(PROMPT_TEXT).fetchSemanticsNode().boundsInRoot
        assertTrue("$text", text.height >= 90 * 3)
        shot("with-a-flag-fs2")
        read()
    }

    /** News that comes while the panel is open, and a touch long after. */
    private lateinit var strips: Pair<androidx.compose.ui.geometry.Rect, androidx.compose.ui.geometry.Rect>
    private fun flagNewsAndPrompt() {
        flag = NeedsYou("Plug in the phone", since = now - 60_000)
        standing = prompt("p1", long)
        show()
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
        news = SessionNews(told, now * 1000)
        server.push(snapshot())
        tagged(NEWS_STRIP)
        rule.waitForIdle()
        strips = strip() to panel()
        clock += 6_000
        rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { down(center); up() }
        rule.waitForIdle()
    }

    @Test
    @Config(qualifiers = "w840dp-h412dp-xxhdpi")
    fun withAFlagTooTheNewsIsInViewAndCountsAsSeen() {
        flagNewsAndPrompt()
        assertTrue("$strips", strips.first.bottom <= strips.second.top)
        until("seen") { server.sent.any { "/sessions/cards/news" in it } }
    }

    /** So low that nothing helps: what has no room over the panel was not seen. */
    @Test
    @Config(qualifiers = "w840dp-h330dp-xxhdpi")
    fun newsUnderThePanelIsNotSeen() {
        flagNewsAndPrompt()
        assertTrue("$strips", strips.first.bottom <= strips.second.top && strips.first.height < 38 * 3)
        // What would be sent goes a moment later.
        settle()
        rule.waitForIdle()
        assertTrue(server.sent.toString(), server.sent.none { "/news" in it })
    }

    @Test
    fun anAssistantHasThemFirst() {
        show("shop")
        shown("Wants to run a command")
        rule.onNodeWithTag(FOR_YOU_TAB).assertExists()
        rule.onNode(hasStateDescription("2 waiting")).assertIsDisplayed()
        rule.onNodeWithText("1 of 2").assertIsDisplayed()
        rule.onNodeWithText("Shop: cards").assertIsDisplayed()
        ready()
        shot("assistant")
        rule.onNodeWithTag(PLACE).performClick()
        tagged(QUESTIONS_SHEET)
        rule.onNodeWithText("Shop: cards wants to run a command").assertIsDisplayed()
        shot("assistant-list")
        rule.onNode(hasText("Shop: cards wants", substring = true) and hasAnyAncestor(hasTestTag(QUESTIONS_SHEET))).performClick()
        until("no sheet") { rule.onAllNodesWithTag(QUESTIONS_SHEET).fetchSemanticsNodes().isEmpty() }
        ready()
        hold()
        shown("Build the cart card?")
        rule.onNodeWithTag(PROMPT_TAKEN).assertIsDisplayed()
        rule.onNode(hasStateDescription("1 waiting")).assertIsDisplayed()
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
        tagged(PROMPT_TEXT)
        ready()
        hold()
        until("sent") { answers.size == 1 }
        shown("Allowed")
    }

    @Test
    fun underAnotherScreenTheAssistantForgetsTheCalls() {
        third = true
        server.prompts["stock"] = prompt("p9", "ls stock", minutes = 1)
        show("shop")
        until("3 waiting") { rule.onAllNodes(hasStateDescription("3 waiting")).fetchSemanticsNodes().isNotEmpty() }
        ready()
        val prompts = koin.koin.get<Prompts>()
        fun known() = prompts.of("stock").value.items.size
        assertEquals(1, known())
        rule.onNodeWithText("Shop: cards").performClick()
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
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
        tagged(PROMPT_TEXT)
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
        rule.onNode(hasStateDescription("1 waiting")).assertIsDisplayed()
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
        shown("Asks for a permission")
        rule.onNodeWithText("Answer it at a terminal.").assertIsDisplayed()
        rule.onNodeWithText("Open the session").performClick()
        shown("The art is in for all three sizes.")
        rule.onNodeWithTag(PROMPT_PANEL).assertExists()
    }

    // The command has its room, whatever stands over it

    private val asked = "Plug in the phone and look at the art in all three sizes, then say which one you like best"
    private val news6 get() = SessionNews(List(6) { told }.joinToString(" · "), (now - 120_000) * 1000)
    private fun dp(tag: String) = rule.onNodeWithTag(tag).fetchSemanticsNode().boundsInRoot.height / rule.density.density
    private fun away(tag: String) = rule.onNodeWithTag(tag).fetchSemanticsNode().boundsInRoot.height == 0f

    /** What the system's own bars take of a phone's window. */
    private fun systemBars() {
        rule.runOnUiThread {
            val px = (24 * rule.density.density).toInt()
            val insets = WindowInsetsCompat.Builder().setInsets(WindowInsetsCompat.Type.statusBars(), Insets.of(0, px, 0, 0)).setInsets(WindowInsetsCompat.Type.navigationBars(), Insets.of(0, 0, 0, px)).build()
            ViewCompat.dispatchApplyWindowInsets(rule.activity.findViewById<android.view.ViewGroup>(android.R.id.content).getChildAt(0), insets)
        }
        rule.waitForIdle()
    }

    /** On For you under the assistant's flag, its long news, or both: the call can be read, and only then allowed. */
    private fun roomOnForYou(flagged: Boolean, told: Boolean, bars: Boolean = false) {
        if (flagged) assistantsFlag = NeedsYou(asked, since = now - 60_000)
        if (told) assistantsNews = news6
        standing = prompt("p1", (1..12).joinToString("\n") { "echo step $it" })
        show("shop")
        tagged(PROMPT_TEXT)
        if (bars) systemBars()
        denyReady()
        assertTrue("${dp(PROMPT_TEXT)} dp", dp(PROMPT_TEXT) >= CALL_LEAST.value - 1)
        assertTrue(rule.onNodeWithTag(PROMPT_TEXT).fetchSemanticsNode().boundsInRoot.bottom <= rule.onNodeWithTag(PROMPT_ANSWERS).fetchSemanticsNode().boundsInRoot.top)
        if (!bars) rule.onNodeWithText("Shop: cards").assertIsDisplayed()
        offers("Read to the end to allow")
        allowButton.assertIsNotEnabled()
        read()
        hold()
        until("sent") { answers.size == 1 }
        assertEquals(listOf(allowed("p1")), answers)
    }

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi", fontScale = 1.0f)
    fun roomOnForYouUnderAFlagInLandscape() = roomOnForYou(flagged = true, told = false)

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi", fontScale = 1.0f)
    fun roomOnForYouUnderAFlagAndNewsInLandscape() = roomOnForYou(flagged = true, told = true)

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi", fontScale = 1.5f)
    fun roomOnForYouUnderAFlagAndNewsInLandscapeAtOneAndAHalf() = roomOnForYou(flagged = true, told = true)

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi", fontScale = 1.5f)
    fun roomOnForYouUnderNewsInLandscapeAtOneAndAHalf() = roomOnForYou(flagged = false, told = true)

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi", fontScale = 2.0f)
    fun roomOnForYouUnderAFlagAndNewsInLandscapeAtDoubleTextSize() = roomOnForYou(flagged = true, told = true)

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi", fontScale = 2.0f)
    fun roomOnForYouUnderNewsInLandscapeAtDoubleTextSize() = roomOnForYou(flagged = false, told = true)

    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi", fontScale = 2.0f)
    fun roomOnForYouBetweenTheSystemsBarsInLandscapeAtDoubleTextSize() = roomOnForYou(flagged = true, told = true, bars = true)

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun roomOnForYouUnderAFlagAtDoubleTextSize() = roomOnForYou(flagged = true, told = false)

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun roomOnForYouUnderAFlagAndNewsAtDoubleTextSize() = roomOnForYou(flagged = true, told = true)

    /** What gave way is a pull away, and what isn't on screen whole was not seen. */
    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi")
    fun aPullBringsTheBarsBack() {
        assistantsFlag = NeedsYou(asked, since = now - 60_000)
        assistantsNews = SessionNews(told, (now - 120_000) * 1000)
        AppForeground.set(true)
        show("shop")
        tagged(PROMPT_TEXT)
        assertTrue(away(NEEDS_YOU_BAR) && away(NEWS_STRIP))
        fun touchLater() {
            clock += 6_000
            rule.onNodeWithText("1 of 2").performTouchInput { down(center); cancel() }
            settle()
            rule.waitForIdle()
        }
        // Opened, it counts as seen; the screen keeps it until it was there long enough to read.
        val reader = koin.koin.get<NewsReader>()
        until("held") { "shop" in reader.held.value }
        touchLater()
        assertTrue("shop" in reader.held.value)
        rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { down(center); repeat(40) { moveBy(Offset(0f, 10f)) }; up() }
        rule.waitForIdle()
        assertEquals("all of it", 56f, dp(NEEDS_YOU_BAR), 1f)
        touchLater()
        until("read") { "shop" !in reader.held.value }
        rule.onNodeWithText("Dismiss").performClick()
        shown("Dismissed: $asked")
    }

    /** Back to its start in one flick the call keeps its room; pulled over it, the bars go before it moves. */
    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi")
    fun aFlickBackToTheStartLeavesTheCallItsRoom() {
        assistantsFlag = NeedsYou(asked, since = now - 60_000)
        assistantsNews = SessionNews(told, (now - 120_000) * 1000)
        standing = prompt("p1", (1..30).joinToString("\n") { "echo step $it" })
        show("shop")
        tagged(PROMPT_TEXT)
        val text = rule.onNodeWithTag(PROMPT_TEXT)
        fun top() = text.fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange].value()
        text.performTouchInput { swipeUp(durationMillis = 600) }
        rule.waitForIdle()
        assertTrue(top() > 0f)
        text.performTouchInput { swipeDown(startY = top, endY = bottom, durationMillis = 60) }
        rule.waitForIdle()
        assertEquals(0f, top())
        assertEquals("after the flick", CALL_LEAST.value, dp(PROMPT_TEXT), 1f)
        text.performTouchInput { down(center); repeat(40) { moveBy(Offset(0f, 10f)) }; up() }
        rule.waitForIdle()
        assertFalse(away(NEEDS_YOU_BAR))
        // From the bottom edge, where the call was.
        val place = rule.onNodeWithTag(PROMPT_ANSWERS).fetchSemanticsNode().boundsInRoot
        rule.onRoot().performTouchInput { down(Offset(center.x, place.top - 45)); repeat(45) { moveBy(Offset(0f, -10f)) }; repeat(10) { advanceEventTime(50); move() }; up() }
        rule.waitForIdle()
        assertEquals(CALL_LEAST.value, dp(PROMPT_TEXT), 1f)
        assertTrue("the start is still there: ${top()}", top() < 45f)
    }

    /** A screen reader scrolls to what slid away. */
    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi")
    fun whatSlidAwayIsAScrollAwayForAScreenReader() {
        assistantsFlag = NeedsYou(asked, since = now - 60_000)
        show("shop")
        tagged(PROMPT_TEXT)
        assertTrue(away(NEEDS_YOU_BAR))
        val over = rule.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollBy) and hasAnyDescendant(hasTestTag(NEEDS_YOU_BAR)) and hasAnyDescendant(hasTestTag(PROMPT_TEXT)))
        over.performSemanticsAction(SemanticsActions.ScrollBy) { it(0f, -1_000f) }
        rule.waitForIdle()
        assertFalse(away(NEEDS_YOU_BAR))
        rule.onNodeWithText("Dismiss").assertIsDisplayed()
    }

    /** What became of the first answer stands over the next prompt, and takes nothing from its command. */
    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi")
    fun theNextCommandHasRoomUnderTheAnswerJustTaken() {
        flag = NeedsYou(asked, since = now - 60_000)
        news = news6
        show()
        stands("p1" to standing, "p2" to prompt("p2", long))
        shown("1 of 2")
        read()
        hold()
        until("sent") { answers.size == 1 }
        stands("p2" to prompt("p2", long))
        tagged(PROMPT_TAKEN)
        shown("echo step 1")
        assertTrue("${dp(PROMPT_TEXT)} dp", dp(PROMPT_TEXT) >= 50)
    }

    /** The assistant's own prompt: its panel takes what it needs, the bars over it scroll in the rest. */
    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun anAssistantsOwnPromptHasRoomUnderAFlagAndNewsAtDoubleTextSize() {
        hooks = emptyList()
        shopHooks = listOf("p1")
        assistantsFlag = NeedsYou(asked, since = now - 60_000)
        assistantsNews = news6
        server.prompts["shop"] = prompt("p1", (1..12).joinToString("\n") { "echo step $it" })
        show("shop")
        tagged(PROMPT_PANEL)
        tagged(PROMPT_TEXT)
        denyReady()
        assertTrue("${dp(PROMPT_TEXT)} dp", dp(PROMPT_TEXT) >= 100)
        assertTrue("${flagBar()} over ${panel()}", flagBar().bottom <= panel().top)
        offers("Read to the end to allow")
        allowButton.assertIsNotEnabled()
        read()
        rule.onNodeWithTag(FOR_YOU_TAB).performScrollTo().assertIsDisplayed()
    }

    /** Nothing goes under the panel: the news is below the flag, a scroll away. */
    @Test
    @Config(qualifiers = "w740dp-h360dp-xxhdpi")
    fun newsUnderAFlagInALowWindowIsAScrollAway() {
        flagNewsAndPrompt()
        assertTrue("$strips", strips.first.bottom <= strips.second.top)
        settle()
        rule.waitForIdle()
        assertTrue(server.sent.toString(), server.sent.none { "/news" in it })
        // To its end, where the age is.
        rule.onNodeWithTag(NEWS_STRIP).performScrollTo()
        rule.waitForIdle()
        assertTrue("${strip()} over ${panel()}", strip().bottom <= panel().top)
        clock += 6_000
        rule.onNodeWithTag(PROMPT_TEXT).performTouchInput { down(center); up() }
        until("seen") { server.sent.any { "/sessions/cards/news" in it } }
    }
}
