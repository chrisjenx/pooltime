package dev.pooltime.ui

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import androidx.activity.compose.setContent
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasStateDescription
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextInput
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.AlertsWith
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.components.COMPOSER_ACTIONS
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.screens.ANSWER_BUTTON
import dev.pooltime.ui.screens.HELD_ANSWER
import dev.pooltime.ui.screens.assistantRowTag
import dev.pooltime.ui.screens.board.ASSISTANT_PAGE
import dev.pooltime.ui.screens.board.CHAT_TAB
import dev.pooltime.ui.screens.board.FOR_YOU_TAB
import dev.pooltime.ui.screens.board.HOLD_BAR
import dev.pooltime.ui.screens.board.OWN_WORDS
import dev.pooltime.ui.screens.board.PLACE
import dev.pooltime.ui.screens.board.QUESTIONS_SHEET
import dev.pooltime.ui.screens.board.QUESTION_LIST
import dev.pooltime.ui.screens.board.QUESTION_PANE
import dev.pooltime.ui.screens.board.TELL_FIELD
import dev.pooltime.ui.screens.board.TOLD
import dev.pooltime.ui.screens.board.wantedTag
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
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
import java.io.ByteArrayOutputStream

/**
 * Two assistants, shop and blog, in the whole app over a [FakeServer]: what each has under way, and
 * their questions answered one after the other without a chat.
 * Screenshots go to `ui/build/outputs/roborazzi/assistants/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h914dp-xxhdpi")
class AssistantsTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val now = System.currentTimeMillis()
    private val minute = 60_000L
    private val hour = 60 * minute
    private val folder = "/home/user/git/shop"

    private fun ago(ms: Long) = now - ms

    private fun question(text: String, at: Long, more: String = "", first: String = "Yes, build it") =
        """{"text":"$text","options":[{"label":"$first"},{"label":"No"},{"label":"Later"}],"pick":1,"at":$at,"open":true$more}"""

    private val cards = question(
        "Build the cart card like this?", ago(hour + minute),
        ""","request":1,"why":"It is the one you liked, with the price higher up.","pictures":[{"path":"$folder/1.png","caption":"The cart, full","session":"cards"},{"path":"$folder/2.png","caption":"The cart, empty","session":"cards"}]""",
    )
    private val tickets = question("Fix these three tickets now?", ago(12 * minute), first = "Yes, all three")
    private val post = question("Publish the post about the move on Monday?", ago(5 * minute), ""","detail":"It is written and checked. Monday is the day you named."""", first = "Yes, on Monday")

    private fun wanted(title: String, at: String, since: Long, line: String = "", stage: String? = null, more: String = "") =
        """{"title":"$title","words":"$title, please","asked_at":$since,"stands":{"at":"$at","line":"$line","since":$since${stage?.let { ""","stage":"$it"""" }.orEmpty()}}$more}"""

    private val shopWants = mapOf(
        "R1" to wanted("Cart card", "waits", ago(hour), "drawn, waits for your answer", more = ""","who":[{"id":"cards","name":"cart cards"}]""").replace("Cart card, please", "The price has to be the first thing I see."),
        "R2" to wanted("Login with a code by mail", "stage", ago(4 * hour), "tests are running", "building"),
        "R3" to wanted("Coupons can be combined", "stage", ago(25 * hour), "3 of 5 parts done", "building", ""","who":[{"id":"coupons","name":"coupons"}]""").replace("Coupons can be combined, please", "People should be able to use two coupons at once, but never below zero."),
        "R4" to wanted("Search by colour", "still", ago(6 * hour), "its session ended, a new one starts"),
        "R5" to wanted("Address step", "stage", ago(2 * hour), "2nd review, one remark left", "in review"),
        "R6" to wanted("Two fields", "done", ago(9 * hour), more = ""","parent":3"""),
        "R7" to wanted("The sum", "done", ago(9 * hour), more = ""","parent":3"""),
        "R8" to wanted("Mail", "not_started", ago(9 * hour), more = ""","parent":3"""),
        "R9" to wanted("Gift wrapping", "not_started", ago(30 * hour)),
        "R10" to wanted("Dark colours", "not_started", ago(50 * hour)),
        "R11" to wanted("Faster start page", "done", ago(70 * hour)),
        "R12" to wanted("Something it found", "found", ago(70 * hour)),
    )
    private val blogWants = mapOf(
        "R1" to wanted("The post about the move", "stage", ago(hour), "written and checked", "writing"),
        "R2" to wanted("Comments", "stage", ago(3 * hour), "drawn", "writing"),
    )

    private fun list(id: String, questions: Map<String, String>, wants: Map<String, String>, rev: Long = 1, running: String = "on"): JsonObject {
        fun of(m: Map<String, String>) = m.entries.joinToString(",") { """"${it.key}":${it.value}""" }
        return Json.parseToJsonElement(
            """{"id":"$id","profile":"claude","project":"example/$id","rev":$rev,"now":$now,"about":{"title":"$id","assistant":"$id-1","running":"$running",
                "stages":[{"name":"building","group":"moving"},{"name":"in review","group":"moving"}]},"questions":{${of(questions)}},"requests":{${of(wants)}},"messages":{}}""",
        ).jsonObject
    }

    private fun session(id: String, name: String, project: String = "shop") = FleetSession(
        machine = "mini-1", sessionId = id, jobId = id, name = name, cwd = "/home/user/git/$project", projectDir = "/home/user/git/$project",
        state = SessionState.Working, activity = Activity(ActivityKind.Active), detail = "", createdAt = ago(hour), profile = "claude",
    )

    private val snapshot = Snapshot(
        machines = listOf(MachineInfo(name = "mini-1", online = true, capabilities = listOf("reply")), MachineInfo(name = "mini-2", online = true, capabilities = listOf("reply"))),
        sessions = listOf(
            session("shop-1", "shop assistant").copy(color = "orange"), session("blog-1", "blog assistant", "blog").copy(color = "green"),
            session("fix", "Fix the flaky reconnect test").copy(state = SessionState.Blocked, needs = "Approve: run ./gradlew :core:test"),
            session("cards", "cart cards"), session("coupons", "coupons"), session("notes", "Release notes", "blog"),
        ),
        serverCapabilities = listOf(ServerCapability.LISTS),
    )
    private val chat = listOf(TranscriptEntry(1, "a1", role = "assistant", blocks = listOf(Block("text", "I look after the shop."))))
    private val chats = hashMapOf("shop-1" to chat, "blog-1" to chat)
    private val server = FakeServer(snapshot, chats).apply {
        lists["shop"] = list("shop", mapOf("Q1" to cards, "Q2" to tickets), shopWants)
        lists["blog"] = list("blog", mapOf("Q1" to post), blogWants)
        files["$folder/1.png"] = picture(0xFFD7E3FF.toInt())
        files["$folder/2.png"] = picture(0xFFFFE1C8.toInt())
    }

    private fun picture(color: Int): ByteArray {
        val b = Bitmap.createBitmap(540, 1080, Bitmap.Config.ARGB_8888)
        Canvas(b).run {
            drawColor(color)
            drawRect(40f, 60f, 500f, 420f, Paint().apply { this.color = 0xFF5B6B8C.toInt() })
        }
        return ByteArrayOutputStream().also { b.compress(Bitmap.CompressFormat.PNG, 90, it) }.toByteArray()
    }

    private lateinit var koin: KoinApplication

    @After
    fun tearDown() {
        rule.endApp(koin)
    }

    private fun show(theme: ThemeMode = ThemeMode.Light) {
        koin = koinApplication { modules(server.modules(theme)) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        shown("Assistants")
        tagged(assistantRowTag("shop"))
    }

    private fun until(what: String, done: () -> Boolean) {
        rule.waitUntil(what, 20_000) {
            rule.waitForIdle()
            done()
        }
        rule.waitForIdle()
    }

    private fun shown(text: String) = until(text) { rule.onAllNodesWithText(text, substring = true).fetchSemanticsNodes().isNotEmpty() }
    private fun tagged(tag: String) = until(tag) { rule.onAllNodesWithTag(tag).fetchSemanticsNodes().isNotEmpty() }
    private fun gone(tag: String) = until("no $tag") { rule.onAllNodesWithTag(tag).fetchSemanticsNodes().isEmpty() }
    private fun inside(tag: String, text: String) = rule.onNode(hasText(text, substring = true) and hasAnyAncestor(hasTestTag(tag)))

    /** Not in the half second after another question took the place of the one shown. */
    private fun tap(text: String) {
        Thread.sleep(550)
        rule.onNodeWithText(text).performScrollTo().performClick()
    }

    private fun open(name: String) {
        rule.onNodeWithTag(assistantRowTag(name)).performClick()
        tagged(ASSISTANT_PAGE)
    }

    /** The pictures are made on another thread. */
    private fun drawn() {
        Thread.sleep(700)
        rule.waitForIdle()
    }

    private fun shot(name: String) = rule.waitForIdle().let { captureScreenRoboImage("build/outputs/roborazzi/assistants/$name.png") }
    private val answers get() = server.sent.filter { "/answer " in it }.map { it.substringBefore(" ").removePrefix("/lists/").removeSuffix("/answer") to Json.parseToJsonElement(it.substringAfter(' ')).jsonObject.let { j -> (j["picked"] ?: j["words"])!!.jsonPrimitive.content } }

    /** shop as one that was set up, which a server of today can pause and turn off; [turning] it changes it as the server does. */
    private fun setUp(running: String = "on") {
        server.its["shop"] = listOf("cards", "coupons")
        fun shop(running: String) = JsonObject(list("shop", emptyMap(), shopWants, running = running) + ("setup" to Json.parseToJsonElement("""{"state":"approved"}""")))
        server.lists["shop"] = shop(running)
        server.setsUp = { id, _, body -> server.becomes(id, shop(body["running"]!!.jsonPrimitive.content)) }
    }

    private fun menu() {
        rule.onNodeWithContentDescription("Actions").performClick()
        shown("Rename")
    }

    /** What showed stays until the server answers, although its list has it paused already. */
    @Test
    fun pausedAndResumedFromItsMenu() {
        setUp()
        server.turnGate = kotlinx.coroutines.CompletableDeferred()
        show()
        open("shop")
        menu()
        rule.onNodeWithText("It starts, merges and removes nothing until you resume. The 2 sessions at work finish what they are doing. What its sessions ask you stands under Needs input.").assertIsDisplayed()
        rule.onNodeWithText("It ends. Its 2 sessions become yours, and open pull requests stay open for you to merge. Nothing is deleted, and its list is kept.").assertIsDisplayed()
        drawn()
        shot("turn-menu")
        rule.onNodeWithText("Pause").performClick()
        shown("Pausing it…")
        assertEquals(listOf("""/lists/shop {"running":"paused"}"""), server.sent.filter { it.startsWith("/lists/shop ") })
        rule.onNodeWithText("Paused", substring = true).assertDoesNotExist()
        drawn()
        shot("turn-pausing")
        server.turnGate!!.complete(Unit)
        shown("The assistant for shop is paused.")
        shown("Paused · mini-1")
        drawn()
        shot("turn-paused")
        menu()
        rule.onNodeWithText("It goes on where it was, with what you said and answered meanwhile.").assertIsDisplayed()
        drawn()
        shot("turn-menu-paused")
        rule.onNodeWithText("Resume").performClick()
        shown("The assistant for shop goes on.")
    }

    @Test
    fun aMachineThatCouldNotIsSaidUntilTheyHaveSeenIt() {
        setUp()
        server.turnWaits = "mini-1 is offline"
        show()
        open("shop")
        menu()
        rule.onNodeWithText("Pause").performClick()
        shown("The assistant for shop is paused, but not stopped yet: mini-1 is offline.")
        drawn()
        shot("turn-not-stopped")
        rule.onNodeWithText("OK").performClick()
        until("gone") { rule.onAllNodesWithText("not stopped yet", substring = true).fetchSemanticsNodes().isEmpty() }
    }

    /** Off, there is no page of it: back on the list, which says so. */
    @Test
    fun turnedOffFromItsMenu() {
        setUp()
        server.turnGate = kotlinx.coroutines.CompletableDeferred()
        show()
        open("shop")
        menu()
        rule.onNodeWithText("Turn off").performClick()
        confirm()
        shown("Turning it off…")
        rule.onNodeWithTag(ASSISTANT_PAGE).assertIsDisplayed()
        server.turnGate!!.complete(Unit)
        shown("The assistant for shop is off. Its 2 sessions are yours now.")
        gone(ASSISTANT_PAGE)
        tagged(assistantRowTag("blog"))
        rule.onNodeWithTag(assistantRowTag("shop")).assertDoesNotExist()
        drawn()
        shot("turn-off")
    }

    /** It asks once more, and neither Cancel nor back does anything. */
    @Test
    fun turningOffAsksOnceMore() {
        setUp()
        show()
        open("shop")
        for (away in listOf<() -> Unit>(
            { rule.onNodeWithText("Cancel").performClick() },
            { rule.runOnUiThread { (org.robolectric.shadows.ShadowDialog.getLatestDialog() as androidx.activity.ComponentDialog).onBackPressedDispatcher.onBackPressed() } },
        )) {
            menu()
            rule.onNodeWithText("Turn off").performClick()
            shown("Turn off the assistant for shop?")
            rule.onNodeWithText("It ends: its 2 sessions become yours, open pull requests stay open for you to merge, and nothing is deleted.").assertIsDisplayed()
            drawn()
            shot("turn-off-asks")
            away()
            until("no question") { rule.onAllNodesWithText("Turn off the assistant", substring = true).fetchSemanticsNodes().isEmpty() }
            rule.onNodeWithTag(ASSISTANT_PAGE).assertIsDisplayed()
        }
        assertEquals(emptyList<String>(), server.sent.filter { it.startsWith("/lists/shop ") })
    }

    /** The second press, in the question. */
    private fun confirm() {
        shown("Turn off the assistant for shop?")
        rule.onNode(hasText("Turn off") and hasClickAction()).performClick()
    }

    @Test
    fun anOlderServerGetsNoSuchMenu() {
        setUp()
        server.its.clear()
        show()
        open("shop")
        menu()
        rule.onNodeWithText("Pause").assertDoesNotExist()
        rule.onNodeWithText("Turn off").assertDoesNotExist()
    }

    @Test
    @Config(qualifiers = "w320dp-h640dp-xhdpi", fontScale = 1.5f)
    fun theMenuInLargeTextOnASmallPhone() {
        setUp()
        show(ThemeMode.Dark)
        open("shop")
        menu()
        rule.onNodeWithText("Turn off").assertExists()
        drawn()
        shot("turn-menu-large-dark")
        rule.onNodeWithText("Remove").performScrollTo().assertIsDisplayed()
    }

    @Test
    fun twoAssistantsAreAnsweredWithoutAChat() {
        show()
        rule.onNodeWithText("Assistants").assertIsDisplayed()
        rule.onNodeWithText("2 questions").assertIsDisplayed()
        rule.onNodeWithText("1 question").assertIsDisplayed()
        // Each once: in its group and in no other.
        rule.onNodeWithText("shop assistant").assertDoesNotExist()
        rule.onNodeWithText("3 need input").assertIsDisplayed()
        rule.onNode(hasContentDescription("3 need", substring = true), useUnmergedTree = true).assertExists()
        shot("list-light")
        rule.onNodeWithText("Answer 3 questions").performClick()
        shown("Build the cart card like this?")
        rule.onNodeWithText("shop assistant").assertIsDisplayed()
        rule.onNodeWithText("1 of 3").assertIsDisplayed()
        rule.onNodeWithText("shop").assertIsDisplayed()
        rule.onNodeWithText("cart cards").assertIsDisplayed()
        rule.onNodeWithText("The price has to be the first thing I see.").assertIsDisplayed()
        until("the pictures") { server.filesRead.any { it.startsWith("mini-1 $folder/1.png cards") } }
        drawn()
        rule.onNodeWithText("shop’s pick · why").performClick()
        shot("question-light")
        tap("Yes, build it")
        shown("Fix these three tickets now?")
        rule.onNode(hasContentDescription("goes to shop", substring = true) and hasAnyAncestor(hasTestTag(HOLD_BAR))).assertIsDisplayed()
        tap("No")
        // The next one is the other assistant's, and so is the bar over it.
        shown("Publish the post about the move on Monday?")
        rule.onNodeWithText("blog assistant").assertIsDisplayed()
        rule.onNodeWithContentDescription("Next question").assertIsNotEnabled()
        rule.onNodeWithTag(OWN_WORDS).performScrollTo().performTextInput("Yes, but in the afternoon")
        shot("words-light")
        Thread.sleep(550)
        rule.onNodeWithContentDescription("Send").performClick()
        // Back where it began, and the last one can still be taken back.
        tagged(HELD_ANSWER)
        rule.onNodeWithText("Answer", substring = true).assertDoesNotExist()
        shot("answered-light")
        until("all there") { answers.size == 3 }
        assertEquals(listOf("shop/questions/Q1" to "1", "shop/questions/Q2" to "2", "blog/questions/Q1" to "Yes, but in the afternoon"), answers)
        shown("4 under way, 1 stands still")
        rule.onNodeWithText("2 under way").assertIsDisplayed()
        rule.onNodeWithText("1 need input").assertIsDisplayed()
        shot("calm-light")
    }

    @Test
    fun theLastAnswerIsTakenBackFromTheList() {
        server.lists["shop"] = list("shop", emptyMap(), shopWants)
        show()
        rule.onNodeWithText("Answer 1 question").performClick()
        shown("Publish the post about the move on Monday?")
        tap("Yes, on Monday")
        tagged(HELD_ANSWER)
        rule.onNodeWithText("Undo").performClick()
        rule.onNodeWithText("Answer 1 question").assertIsDisplayed()
        assertEquals(emptyList<Any>(), answers)
    }

    @Test
    fun thePageSaysHowFarEachThingIs() {
        show()
        open("shop")
        rule.onNode(hasTestTag(FOR_YOU_TAB) and hasStateDescription("2 waiting")).assertIsDisplayed()
        shot("page-light")
        fun top(text: String) = rule.onNodeWithText(text).fetchSemanticsNode().boundsInRoot.top
        val order = listOf("Build the cart card like this?", "Fix these three tickets now?", "What you asked for", "Stands still", "Search by colour", "Waits for you", "Cart card", "Building", "Coupons can be combined", "Login with a code by mail", "In review", "Address step")
        assertEquals(order, order.sortedBy(::top))
        rule.onNodeWithTag(ASSISTANT_PAGE).performScrollToNode(hasText("Not started"))
        // What it came across by itself was not asked for.
        rule.onNodeWithText("Something it found").assertDoesNotExist()
        rule.onNodeWithText("Dark colours").assertDoesNotExist()
        rule.onNodeWithText("Not started").performClick()
        rule.onNodeWithTag(ASSISTANT_PAGE).performScrollToNode(hasText("Gift wrapping"))
        rule.onNodeWithTag(ASSISTANT_PAGE).performScrollToNode(hasTestTag(wantedTag("R3")))
        rule.onNodeWithText("Coupons can be combined").performClick()
        rule.onNodeWithText("People should be able to use two coupons at once, but never below zero.").assertIsDisplayed()
        rule.onNodeWithText("Two fields, The sum").assertExists()
        rule.onNodeWithText("Mail").assertExists()
        rule.onNodeWithTag(ASSISTANT_PAGE).performScrollToNode(hasText("Say something about this"))
        shot("opened-light")
        rule.onNodeWithText("Say something about this").performClick()
        rule.onNodeWithText("About: Coupons can be combined").assertIsDisplayed()
        rule.onNodeWithTag(TELL_FIELD).performTextInput("Three at once, please")
        shot("about-light")
        rule.onNodeWithContentDescription("Send").performClick()
        inside(TOLD, "Three at once, please").assertIsDisplayed()
        until("there") { server.sent.any { it.startsWith("/lists/shop/messages ") } }
        shown("shop has it")
        shot("told-light")
        val said = Json.parseToJsonElement(server.sent.single { "/messages " in it }.substringAfter(' ')).jsonObject
        assertEquals("Three at once, please" to "R3", said["text"]!!.jsonPrimitive.content to said["about"]!!.jsonPrimitive.content)
        rule.onNodeWithTag(ASSISTANT_PAGE).performScrollToNode(hasText("Open its session: coupons"))
        rule.onNodeWithText("Open its session: coupons").performClick()
        gone(ASSISTANT_PAGE)
        shown("coupons")
    }

    @Test
    fun fromARowItGoesOnThroughAllAndBackToThePage() {
        show()
        open("shop")
        rule.onNodeWithText("Fix these three tickets now?").performClick()
        shown("2 of 3")
        rule.onNodeWithTag(PLACE).performClick()
        tagged(QUESTIONS_SHEET)
        inside(QUESTION_LIST, "blog").assertIsDisplayed()
        shot("questions-light")
        inside(QUESTION_LIST, "Fix these three tickets now?").performClick()
        gone(QUESTIONS_SHEET)
        tap("Later")
        shown("Publish the post about the move on Monday?")
        tap("No")
        shown("Build the cart card like this?")
        tap("No")
        tagged(ASSISTANT_PAGE)
        rule.onNodeWithText("shop assistant").assertIsDisplayed()
        rule.onNode(hasContentDescription("goes to shop", substring = true) and hasAnyAncestor(hasTestTag(HOLD_BAR))).assertIsDisplayed()
        // Back leads from a question to the page, and from that to the list.
        rule.onNodeWithText("Undo").performClick()
        shown("Build the cart card like this?")
        rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        tagged(ASSISTANT_PAGE)
        rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        tagged(ANSWER_BUTTON)
    }

    /** An alert counts what sessions it looks after wait for: its page leads there. */
    @Test
    fun whatItsSessionsWaitForStandsUnderItsQuestions() {
        val with = AlertsWith("shop", "shop-1", waits = true)
        server.snapshot = snapshot.copy(
            sessions = snapshot.sessions.map {
                when (it.sessionId) {
                    "cards" -> it.copy(state = SessionState.Blocked, needs = "approve Bash: git push origin cart-card", alertsWith = with.copy(since = ago(5 * minute)))
                    "coupons" -> it.copy(needsYou = NeedsYou(what = "Plug in the test phone", since = ago(hour)), alertsWith = with.copy(since = ago(hour)))
                    "shop-1" -> it.copy(alertsWith = with)
                    else -> it
                }
            },
        )
        show()
        // As many as the alert says; what leads through questions counts those alone.
        rule.onNodeWithText("4 questions").assertIsDisplayed()
        rule.onNodeWithText("Answer 3 questions").assertIsDisplayed()
        shot("others-list-light")
        open("shop")
        shown("Wants to run a command")
        rule.onNodeWithText("Plug in the test phone").assertIsDisplayed()
        fun top(text: String) = rule.onNodeWithText(text).fetchSemanticsNode().boundsInRoot.top
        val order = listOf("Build the cart card like this?", "Fix these three tickets now?", "Plug in the test phone", "Wants to run a command", "What you asked for")
        assertEquals(order, order.sortedBy(::top))
        // The one whose request it isn't stays out.
        rule.onNodeWithText("Approve: run", substring = true).assertDoesNotExist()
        shot("others-light")
        rule.onNodeWithText("Wants to run a command").performClick()
        gone(ASSISTANT_PAGE)
        rule.onAllNodesWithText("cart cards").fetchSemanticsNodes().isNotEmpty().let(::assertTrue)
    }

    /** Nothing of its own is open: the page says all the same that something waits, and of many sessions it shows a few. */
    @Test
    fun manySessionsThatWaitAreFoldedAndCount() {
        server.lists["shop"] = list("shop", emptyMap(), shopWants)
        val waits = (1..5).map { n -> snapshot.sessions.first { it.sessionId == "cards" }.copy(sessionId = "w$n", name = if (n == 1) "" else "cards $n", project = "acme/shop", state = SessionState.Blocked, needs = "answer: Colour $n?", alertsWith = AlertsWith("shop", "shop-1", waits = true, since = ago(hour - n * minute))) }
        server.snapshot = snapshot.copy(sessions = snapshot.sessions + waits)
        show(ThemeMode.Dark)
        open("shop")
        shown("Colour 1?")
        rule.onNodeWithText("Opens the session acme/shop").assertIsDisplayed()
        rule.onNodeWithText("Colour 4?").assertDoesNotExist()
        shot("others-many-dark")
        rule.onNodeWithText("2 more sessions wait").performClick()
        shown("Colour 5?")
    }

    @Test
    fun theChatIsATapAway() {
        show()
        DeepLinks.handle("pooltime://session/shop-1")
        tagged(ASSISTANT_PAGE)
        rule.onNodeWithTag(CHAT_TAB).performClick()
        shown("I look after the shop.")
        rule.onNodeWithTag(COMPOSER_ACTIONS).assertIsDisplayed()
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        tagged(ASSISTANT_PAGE)
    }

    @Test
    fun withoutAConnectionWhatIsSaidAndAnsweredWaits() {
        show()
        open("shop")
        server.cut()
        shown("No connection. What you write or answer is kept")
        shown("Offline · list from ")
        shot("offline-light")
        rule.onNodeWithTag(TELL_FIELD).performTextInput("Add gift cards")
        rule.onNodeWithContentDescription("Send").performClick()
        shown("Goes out when the connection is back")
        rule.onNodeWithText("Fix these three tickets now?").performClick()
        tap("Yes, all three")
        shown("Publish the post about the move on Monday?")
        rule.onNodeWithText("“Yes, all three” goes to shop once this phone is connected again").assertIsDisplayed()
        shot("offline-question-light")
        assertEquals(emptyList<String>(), server.sent)
        server.mend()
        until("all there") { server.sent.size == 2 }
        assertEquals(listOf("shop/questions/Q2" to "1"), answers)
    }

    @Test
    fun aRefusedAnswerComesBackAndSaysWhy() {
        show()
        rule.onNodeWithText("Answer 3 questions").performClick()
        shown("Build the cart card like this?")
        server.refusal = "changed"
        server.refusalStatus = io.ktor.http.HttpStatusCode.Conflict
        tap("Yes, build it")
        shown("Not sent: ")
        rule.onNodeWithText("Show").performClick()
        shown("Build the cart card like this?")
        shown("the question has changed")
        shot("refused-light")
        server.refusal = null
        tap("Try again")
        until("there") { answers.size == 2 }
    }

    /** In the chat, or writing to one: no other assistant comes in its place by itself. */
    @Test
    fun aQuestionThatGoesLeavesTheChatWhereItIs() {
        // The next one is another assistant's.
        server.lists["shop"] = list("shop", mapOf("Q1" to cards), shopWants)
        show()
        rule.onNodeWithText("Answer 2 questions").performClick()
        shown("Build the cart card like this?")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        shown("I look after the shop.")
        rule.onNode(hasTestTag(FOR_YOU_TAB) and hasStateDescription("1 waiting")).assertExists()
        server.closes("shop", "Q1")
        until("it is gone") { rule.onAllNodes(hasTestTag(FOR_YOU_TAB) and hasStateDescription("1 waiting")).fetchSemanticsNodes().isEmpty() }
        rule.onNodeWithText("shop assistant").assertIsDisplayed()
        rule.onNodeWithTag(COMPOSER_ACTIONS).assertIsDisplayed()
        // Back at the questions they go on.
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        shown("Publish the post about the move on Monday?")
    }

    @Test
    @Config(qualifiers = "w884dp-h1104dp-xhdpi")
    fun aQuestionThatComesLeavesTheChatBeside() {
        server.lists["shop"] = list("shop", emptyMap(), shopWants)
        show()
        open("shop")
        shown("I look after the shop.")
        server.lists["shop"] = list("shop", mapOf("Q1" to cards), shopWants, rev = 2)
        shown("Build the cart card like this?")
        rule.onNodeWithTag(QUESTION_PANE).assertDoesNotExist()
        rule.onNodeWithText("I look after the shop.").assertIsDisplayed()
        rule.onNodeWithText("Build the cart card like this?").performClick()
        tagged(QUESTION_PANE)
    }

    @Test
    fun whatWasRefusedCanBeEdited() {
        server.refusal = "too long"
        server.refusalStatus = io.ktor.http.HttpStatusCode.BadRequest
        show()
        open("blog")
        rule.onNodeWithText("The post about the move").performClick()
        rule.onNodeWithTag(ASSISTANT_PAGE).performScrollToNode(hasText("Say something about this"))
        rule.onNodeWithText("Say something about this").performClick()
        rule.onNodeWithTag(TELL_FIELD).performTextInput("On Tuesday")
        rule.onNodeWithContentDescription("Send").performClick()
        shown("Not sent: too long")
        rule.onNodeWithText("About: The post about the move").assertDoesNotExist()
        rule.onNodeWithText("Edit").performClick()
        rule.onNode(hasTestTag(TELL_FIELD) and hasText("On Tuesday")).assertIsDisplayed()
        rule.onNodeWithText("About: The post about the move").assertIsDisplayed()
        rule.onNodeWithTag(TOLD).assertDoesNotExist()
    }

    private val many = list(
        "shop",
        (1..8).associate { "Q$it" to question(if (it == 1) "Show the delivery day in the cart like this?" else if (it == 2) "Can people still buy without an account when the login changes?" else "Question number $it, is that all right?", ago((60 - it) * minute)) },
        shopWants + (20..40).associate { "R$it" to wanted("Thing number $it with a name that needs more than one line on a phone", if (it < 24) "still" else "stage", ago(it * hour), "the tests failed 3 times, a second session looks at it, and a third one waits for both", if (it < 24) null else "building") },
    )

    @Test
    fun ofManyQuestionsThreeStandOnThePage() {
        server.lists["shop"] = many
        show()
        open("shop")
        rule.onNodeWithText("5 more questions").assertIsDisplayed()
        shot("many-light")
        rule.onNodeWithText("5 more questions").performClick()
        shown("4 of 9")
    }

    @Test
    fun nothingAskedForYet() {
        server.lists["shop"] = list("shop", emptyMap(), emptyMap())
        show()
        rule.onNodeWithText("nothing under way").assertIsDisplayed()
        open("shop")
        rule.onNodeWithText("Nothing asked for yet. Tell shop what you want.").assertIsDisplayed()
        shot("empty-light")
    }

    /** One that isn't set up, or is off, is a session as any other. */
    @Test
    fun onlyThoseAtWorkAreInTheGroup() {
        server.lists["shop"] = list("shop", mapOf("Q1" to cards), shopWants, running = "setting_up")
        server.lists["old"] = list("old", mapOf("Q1" to cards), shopWants, running = "off")
        koin = koinApplication { modules(server.modules()) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        tagged(assistantRowTag("blog"))
        rule.onNodeWithTag(assistantRowTag("shop")).assertDoesNotExist()
        rule.onNodeWithTag(assistantRowTag("old")).assertDoesNotExist()
        rule.onNodeWithText("shop assistant").assertExists()
        rule.onNodeWithText("Answer 1 question").assertIsDisplayed()
    }

    @Test
    fun dark() {
        show(ThemeMode.Dark)
        shot("list-dark")
        open("shop")
        shot("page-dark")
        rule.onNodeWithText("Build the cart card like this?").performClick()
        shown("1 of 3")
        until("the pictures") { server.filesRead.size >= 2 }
        drawn()
        shot("question-dark")
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun large() {
        show()
        rule.onNodeWithTag(ANSWER_BUTTON).assertIsDisplayed()
        shot("list-fs2")
        rule.onNodeWithTag(assistantRowTag("shop")).performScrollTo()
        open("shop")
        shot("page-fs2")
        rule.onNodeWithText("Build the cart card like this?").performClick()
        shown("1 of 3")
        drawn()
        shot("question-fs2")
        rule.onNodeWithTag(OWN_WORDS).performScrollTo().assertIsDisplayed()
    }

    @Test
    @Config(qualifiers = "w884dp-h1104dp-xhdpi")
    fun unfolded() {
        show()
        open("shop")
        tagged(QUESTION_PANE)
        rule.onNodeWithText("Question 1 of 3").assertIsDisplayed()
        until("the pictures") { server.filesRead.size >= 2 }
        drawn()
        rule.waitForIdle()
        shot("wide-light")
        tap("Yes, build it")
        shown("Question 1 of 2")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        shown("I look after the shop.")
        assertTrue(rule.onAllNodesWithTag(ASSISTANT_PAGE).fetchSemanticsNodes().isNotEmpty())
        shot("wide-chat-light")
    }

    private fun keyboard(height: Int) {
        rule.activityRule.scenario.onActivity { a ->
            val ime = WindowInsetsCompat.Builder().setInsets(WindowInsetsCompat.Type.ime(), Insets.of(0, 0, 0, height)).setVisible(WindowInsetsCompat.Type.ime(), height > 0).build()
            ViewCompat.dispatchApplyWindowInsets(a.window.decorView, ime)
        }
        rule.waitForIdle()
    }

    /** They write to the assistant, in the page's own field and then in the chat beside it: no other one takes its place. */
    @Test
    @Config(qualifiers = "w884dp-h1104dp-xhdpi")
    fun aQuestionThatGoesLeavesThemWhereTheyWrite() {
        server.lists["shop"] = list("shop", mapOf("Q1" to cards), shopWants)
        show()
        rule.onNodeWithText("Answer 2 questions").performClick()
        tagged(QUESTION_PANE)
        rule.onNodeWithTag(TELL_FIELD).performClick().performTextInput("Gift cards")
        server.closes("shop", "Q1")
        gone(QUESTION_PANE)
        shown("I look after the shop.")
        rule.onNodeWithText("shop assistant").assertExists()
        rule.onNodeWithTag(COMPOSER_FIELD).performClick().performTextInput("And")
        rule.waitForIdle()
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsFocused()
        rule.onNodeWithText("Publish the post about the move on Monday?").assertDoesNotExist()
    }

    /** With the keyboard up a tap on an answer only puts it away, whichever field had it. */
    @Test
    @Config(qualifiers = "w884dp-h1104dp-xhdpi")
    fun anAnswerTakesTheKeyboardFromTheFieldBeside() {
        show()
        open("shop")
        tagged(QUESTION_PANE)
        rule.onNodeWithTag(TELL_FIELD).performClick()
        keyboard(600)
        rule.onNodeWithTag(TELL_FIELD).assertIsFocused()
        tap("Yes, build it")
        rule.waitForIdle()
        rule.onNodeWithTag(TELL_FIELD).assertIsNotFocused()
        keyboard(0)
        tap("Yes, build it")
        shown("Question 1 of 2")
    }

    @Test
    @Config(qualifiers = "w884dp-h1104dp-xhdpi")
    fun whatIsNoLongerAskedIsSaidOnce() {
        show()
        open("shop")
        tagged(QUESTION_PANE)
        server.closes("shop", "Q1")
        shown("No longer asked: ")
        rule.onAllNodesWithText("No longer asked: ", substring = true).assertCountEquals(1)
        tap("No")
        until("held") { rule.onAllNodesWithTag(HOLD_BAR).fetchSemanticsNodes().isNotEmpty() }
        rule.onAllNodesWithTag(HOLD_BAR).assertCountEquals(1)
    }

    /** Half open and lying flat, with a dialog of the assistant's own session under the fold: the answer can still be taken back. */
    @Test
    fun onAFoldTheLastAnswerIsTakenBackBesideItsDialog() {
        server.lists["shop"] = list("shop", mapOf("Q1" to tickets), shopWants)
        server.lists["blog"] = list("blog", emptyMap(), blogWants)
        val asks = """{"questions":[{"question":"Which branch?","header":"Branch","options":[{"label":"main"},{"label":"next"}],"multiSelect":false}]}"""
        chats["shop-1"] = chat + TranscriptEntry(2, "a2", role = "assistant", blocks = listOf(Block("tool_use", id = "q1", name = "AskUserQuestion", input = Json.parseToJsonElement(asks))))
        lyingFlat {
            show()
            open("shop")
            shown("Which branch?")
            rule.onNodeWithTag(ASSISTANT_PAGE).performScrollToNode(hasText("Fix these three tickets now?"))
            rule.onNodeWithText("Fix these three tickets now?").performClick()
            until("it is answered") {
                Thread.sleep(550)
                rule.onAllNodesWithText("Later").fetchSemanticsNodes().isEmpty().also { if (!it) rule.onNodeWithText("Later").performScrollTo().performClick() }
            }
            shown("Which branch?")
            tagged(HOLD_BAR)
            rule.onNodeWithText("Undo").performClick()
            shown("Later")
        }
    }
}
