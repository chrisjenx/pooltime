package dev.pooltime.ui

import androidx.compose.ui.test.hasStateDescription
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import androidx.activity.compose.setContent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithContentDescription
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.text.TextLayoutResult
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.LastMessage
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.PortInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.With
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.components.COMPOSER_ACTIONS
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.components.WITH_TEXT
import dev.pooltime.ui.screens.board.ANSWERS
import dev.pooltime.ui.screens.board.CALM
import dev.pooltime.ui.screens.board.CHAT_TAB
import dev.pooltime.ui.screens.board.FAILED_BAR
import dev.pooltime.ui.screens.board.FINISHED
import dev.pooltime.ui.screens.board.FOR_YOU_TAB
import dev.pooltime.ui.screens.board.HOLD_BAR
import dev.pooltime.ui.screens.board.NOTICE_BAR
import dev.pooltime.ui.screens.board.OWN_WORDS
import dev.pooltime.ui.screens.board.PICTURE_STRIP
import dev.pooltime.ui.screens.board.PICTURE_VIEWER
import dev.pooltime.ui.screens.board.PLACE
import dev.pooltime.ui.screens.board.QUESTION
import dev.pooltime.ui.screens.board.QUESTIONS_SHEET
import dev.pooltime.ui.screens.board.QUESTION_LIST
import dev.pooltime.ui.screens.board.QUESTION_PANE
import dev.pooltime.ui.screens.board.SAID
import dev.pooltime.ui.screens.board.UNREAD
import dev.pooltime.ui.screens.board.WAITING_BAR
import dev.pooltime.ui.screens.transcript.QUESTION_CARD
import kotlinx.serialization.json.Json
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
 * A session that keeps questions for its owner, in the whole app over a [FakeServer]: one question
 * at a time with its answers under it, the list, the pictures and the states of an answer.
 * Screenshots go to `ui/build/outputs/roborazzi/board/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h914dp-xxhdpi")
class BoardTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val now = System.currentTimeMillis()
    private val folder = "/home/user/git/shop"
    private val long = "Keep both buttons, move the price above them, and let the picture take whatever height is left on a small phone"

    private fun q(id: String, text: String, more: String = "") =
        """{"id":"$id","text":"$text","at":${now / 1000 - 3660},"own_words":"$id: ",
            "options":[{"label":"Yes, build it","send":"$id: 1","pick":true},{"label":"No","send":"$id: 2"},{"label":"Later","send":"$id: 3"}]$more}"""

    private val cards = q(
        "Q1", "Build the cart card like this?",
        ""","from":{"name":"Shop: cards","session":"cards"},"why":"It is the one you liked, with the price higher up.",
            "pictures":[{"path":"$folder/1.png","caption":"The cart, full"},{"path":"$folder/2.png","caption":"The cart, empty","said":"no picture here please"}],
            "said":[{"text":"The price has to be the first thing I see.","where":"Shop: cards"}]""",
    )
    private val tickets = q("Q2", "Fix these three tickets now?", ""","from":null,"page":null,"detail":"What you get: a faster cart.\n\n- **SHOP-1** Cart total jumps (small)\n- **SHOP-2** Coupon field too low (small)\n- **SHOP-3** Empty cart has no button (medium)"""")
    private val unprepared = q("Q3", "Which bundle id should the test build use?", ""","prepared":false,"from":{"name":"Shop: release","session":"gone"}""")

    private fun boardOf(vararg questions: String) = """{"v":1,"title":"shop","questions":[${questions.joinToString(",")}]}""".encodeToByteArray()

    private fun snapshot(version: Int = 1, waiting: Int = 3, online: Boolean = true, board: Boolean = true): Snapshot {
        val shop = FleetSession(
            machine = "mini-1", sessionId = "shop", jobId = "shop", name = "shop assistant", cwd = folder, projectDir = folder,
            state = SessionState.Working, detail = "Reading the cart code", createdAt = now - 3_600_000, order = 9,
            board = if (board) BoardInfo("shop", waiting, "$version", "$folder/board.json", live = true) else null,
        )
        val other = shop.copy(sessionId = "cards", jobId = "cards", name = "Shop: cards", detail = "Drawing the cart", board = null, order = 5)
        return Snapshot(
            machines = listOf(MachineInfo(name = "mini-1", online = online, capabilities = listOf("reply"))),
            sessions = if (online) listOf(shop, other) else emptyList(),
            offlineSessions = if (online) emptyList() else listOf(shop, other).map { it.copy(offlineSince = now - 60_000) },
        )
    }

    private val chat = listOf(
        TranscriptEntry(1, "u1", role = "user", blocks = listOf(Block("text", "Look after the shop"))),
        TranscriptEntry(2, "a1", role = "assistant", blocks = listOf(Block("text", "Three things need you."))),
    )
    private var server = FakeServer(snapshot(), mapOf("shop" to chat)).with(cards, tickets, unprepared)

    private fun FakeServer.with(vararg questions: String) = apply {
        files["$folder/board.json"] = boardOf(*questions)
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

    private fun show(theme: ThemeMode = ThemeMode.Light, open: Boolean = true) {
        koin = koinApplication { modules(server.modules(theme)) }
        content()
        shown("shop assistant")
        if (open) DeepLinks.handle("pooltime://session/shop")
    }

    private fun content() = rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }

    /** The session writes its board, and the server tells. */
    private var version = 1
    private fun writes(vararg questions: String) {
        server.with(*questions)
        server.push(snapshot(++version, questions.size))
    }

    /** The outbox may only see what the server can by now with its next try: up to 30 s after the one before on a busy machine, where more tries went by. */
    private val NEXT_TRY = 45_000L

    private fun until(what: String, within: Long = 10_000, done: () -> Boolean) {
        rule.waitUntil(what, within) {
            // What only the server sees doesn't make the main thread run by itself.
            rule.waitForIdle()
            done()
        }
        rule.waitForIdle()
    }

    private fun shown(text: String, within: Long = 10_000) = until(text, within) { rule.onAllNodesWithText(text, substring = true).fetchSemanticsNodes().isNotEmpty() }
    private fun tagged(tag: String) = until(tag) { rule.onAllNodesWithTag(tag).fetchSemanticsNodes().isNotEmpty() }

    /** The list beside the question has [text]: the pane itself is there before the board is read. */
    private fun beside(text: String) = until(text) { rule.onAllNodes(hasText(text, substring = true) and hasAnyAncestor(hasTestTag(QUESTION_LIST))).fetchSemanticsNodes().isNotEmpty() }
    private fun gone(tag: String) = until("no $tag") { rule.onAllNodesWithTag(tag).fetchSemanticsNodes().isEmpty() }
    private fun inside(tag: String, text: String) = rule.onNode(hasText(text, substring = true) and hasAnyAncestor(hasTestTag(tag)))

    /** Not in the half second after another question took the place of the one shown. */
    private fun tap(text: String) {
        Thread.sleep(550)
        rule.onNodeWithText(text).performClick()
    }
    private fun shot(name: String) = captureScreenRoboImage("build/outputs/roborazzi/board/$name.png")
    private val replies get() = server.sent.filter { "/reply " in it }.map { Json.parseToJsonElement(it.substringAfter(' ')).let { j -> (j as kotlinx.serialization.json.JsonObject)["text"].toString().trim('"') } }

    @Test
    fun theRowSaysHowManyQuestions() {
        show(open = false)
        rule.onNodeWithText("3 questions · Reading the cart code").assertIsDisplayed()
        // Once in the badge, however many questions there are.
        rule.onNodeWithContentDescription("1 need", substring = true, useUnmergedTree = true).assertExists()
        shot("row")
    }

    @Test
    fun whatAnotherSessionHasOnItsListSaysSo() {
        val all = snapshot()
        val (shop, asker) = all.sessions
        server.snapshot = all.copy(sessions = listOf(shop, asker.copy(state = SessionState.Blocked, needs = "answer: Which bundle id? (A / B)", with = With("shop assistant", "shop"))))
        show(open = false)
        rule.onNodeWithText("→ shop assistant · Which bundle id? (A / B)").assertIsDisplayed()
        rule.onNodeWithText("3 questions · Reading the cart code").assertIsDisplayed()
        // The question counts where it is asked, and only there.
        rule.onNodeWithContentDescription("1 need", substring = true, useUnmergedTree = true).assertExists()
        shot("covered-row")
        DeepLinks.handle("pooltime://session/cards")
        until("its details") { rule.onAllNodesWithContentDescription("Details").fetchSemanticsNodes().isNotEmpty() }
        rule.onNodeWithContentDescription("Details").performClick()
        shown("→ shop assistant")
        rule.onNodeWithText("Which bundle id? (A / B)").assertExists()
        rule.onNodeWithText("Waiting for you").assertDoesNotExist()
        rule.onNodeWithContentDescription("asked by shop assistant", useUnmergedTree = true).assertExists()
        shot("covered-details")
        // The session to answer in is a tap away.
        rule.onNodeWithText("Which bundle id? (A / B)").performClick()
        shown("Build the cart card like this?")
        rule.onNodeWithText("Which bundle id? (A / B)").assertDoesNotExist()
    }

    private fun androidx.compose.ui.test.SemanticsNodeInteraction.layout(): TextLayoutResult {
        val out = mutableListOf<TextLayoutResult>()
        rule.runOnUiThread { fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(out) }
        return out.single()
    }

    @Test
    fun aLongNameLeavesTheQuestionInTheRow() {
        val all = snapshot()
        val (shop, asker) = all.sessions
        val name = "shop assistant that looks after the cart, the cards, the search and the release of the web shop, day and night"
        server.snapshot = all.copy(sessions = listOf(shop, asker.copy(state = SessionState.Blocked, needs = "answer: Which bundle id? (A / B)", with = With(name, "shop"))))
        show(open = false)
        val row = rule.onNodeWithTag(WITH_TEXT, useUnmergedTree = true)
        val layout = row.layout()
        val text = layout.layoutInput.text.text
        assertTrue(text, text.startsWith("→ shop assistant that looks") && text.endsWith("… · Which bundle id? (A / B)"))
        assertEquals(2 to false, layout.lineCount to layout.hasVisualOverflow)
        // In the colour of the quiet rows: it needs its owner somewhere else.
        val quiet = rule.onAllNodesWithText("mini-1 · ~/git/shop", useUnmergedTree = true).onFirst().layout().layoutInput.style.color
        val needs = rule.onNodeWithText("3 questions · Reading the cart code", useUnmergedTree = true).layout().layoutInput.style.color
        assertEquals(quiet, layout.layoutInput.style.color)
        assertTrue(needs != quiet)
        rule.onNodeWithContentDescription("asked by $name · Which bundle id? (A / B)", useUnmergedTree = true).assertExists()
        shot("covered-long")
    }

    @Test
    fun aSessionWithoutABoardIsAsBefore() {
        server.snapshot = snapshot(board = false)
        show()
        shown("Three things need you.")
        rule.onAllNodesWithTag(FOR_YOU_TAB).fetchSemanticsNodes().let { assertTrue(it.isEmpty()) }
        rule.onNodeWithTag(COMPOSER_ACTIONS).assertIsDisplayed()
    }

    @Test
    fun opensOnTheFirstQuestionWithItsAnswers() {
        show()
        shown("Build the cart card like this?")
        rule.onNode(hasStateDescription("3 waiting")).assertIsDisplayed()
        rule.onNodeWithText("1 of 3").assertIsDisplayed()
        rule.onNodeWithText("2 pictures").assertIsDisplayed()
        // The reason is a tap away, which answers nothing.
        rule.onNodeWithText("It is the one you liked, with the price higher up.").assertDoesNotExist()
        rule.onNodeWithText("shop’s pick · why").performClick()
        rule.onNodeWithText("It is the one you liked, with the price higher up.").assertIsDisplayed()
        rule.onNodeWithTag(HOLD_BAR).assertDoesNotExist()
        rule.onNodeWithText("What you said · in Shop: cards").assertIsDisplayed()
        rule.onAllNodesWithTag(COMPOSER_ACTIONS).fetchSemanticsNodes().let { assertTrue("the answers are in its place", it.isEmpty()) }
        shot("question-light")
        // One tap away, and as it always was.
        rule.onNodeWithTag(CHAT_TAB).performClick()
        shown("Three things need you.")
        rule.onNodeWithTag(COMPOSER_ACTIONS).assertIsDisplayed()
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        shown("Build the cart card like this?")
    }

    @Test
    fun aTapAnswersAndCanBeTakenBack() {
        show()
        shown("Build the cart card like this?")
        rule.mainClock.autoAdvance = false
        tap("Yes, build it")
        rule.mainClock.advanceTimeBy(300)
        rule.onNodeWithTag(HOLD_BAR).assertIsDisplayed()
        // Read out once: the seconds are only for the eye.
        rule.onNode(hasContentDescription("“Yes, build it” goes to shop in 5 seconds") and hasAnyAncestor(hasTestTag(HOLD_BAR))).assertIsDisplayed()
        // The next one is there already.
        rule.onNodeWithText("Fix these three tickets now?").assertIsDisplayed()
        rule.onNodeWithText("1 of 2").assertIsDisplayed()
        shot("hold-light")
        tap("Undo")
        rule.mainClock.autoAdvance = true
        shown("Build the cart card like this?")
        rule.onNodeWithText("1 of 3").assertIsDisplayed()
        assertEquals(emptyList<String>(), replies)
        // Leaving sends it at once.
        tap("Yes, build it")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("sent") { replies.isNotEmpty() }
        assertEquals(listOf("Q1: 1"), replies)
        // Sent is not taken, and says so until a newer list drops it.
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        rule.onNodeWithTag(PLACE).performClick()
        shown("shop has “Yes, build it” since")
        rule.onNodeWithText("Build the cart card like this?").performClick()
        gone(QUESTIONS_SHEET)
        rule.onNodeWithText("Sent").assertIsDisplayed()
        // The session has it: sent again it would have it twice.
        rule.onNodeWithText("Send again").assertDoesNotExist()
        shot("on-its-way-light")
        writes(tickets, unprepared)
        until("taken") { rule.onAllNodesWithText("Build the cart card like this?").fetchSemanticsNodes().isEmpty() }
        shown("Fix these three tickets now?")
        assertEquals(1, replies.size)
    }

    @Test
    fun theListHasEveryQuestionAndWhatThereIsToSee() {
        show()
        shown("Build the cart card like this?")
        rule.onNodeWithTag(PLACE).performClick()
        tagged(QUESTIONS_SHEET)
        inside(QUESTION_LIST, "2 pictures").assertIsDisplayed()
        inside(QUESTION_LIST, "3 tickets").assertIsDisplayed()
        inside(QUESTION_LIST, "Asked by Shop: release itself, not prepared by shop").assertIsDisplayed()
        shot("list-light")
        rule.onNode(hasText("Which bundle id should the test build use?") and hasAnyAncestor(hasTestTag(QUESTION_LIST))).performClick()
        gone(QUESTIONS_SHEET)
        rule.onNodeWithText("3 of 3").assertIsDisplayed()
        rule.onNodeWithText("Suggested").assertIsDisplayed()
        rule.onNodeWithContentDescription("Next question").assertIsNotEnabled()
        rule.onNodeWithContentDescription("Previous question").performClick()
        shown("SHOP-2")
        shot("tickets-light")
    }

    @Test
    fun ownWordsStayUntilTheyArrived() {
        server.refusal = "mini-1 did not take it"
        server.refusalStatus = io.ktor.http.HttpStatusCode.BadRequest
        show()
        shown("Build the cart card like this?")
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Only with the price on top")
        // Faster than anyone types.
        Thread.sleep(550)
        rule.onNodeWithContentDescription("Send").performClick()
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("tried") { replies.isNotEmpty() }
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        tagged(FAILED_BAR)
        inside(FAILED_BAR, "Not sent: ").assertIsDisplayed()
        shot("failed-light")
        inside(FAILED_BAR, "Show").performClick()
        shown("Build the cart card like this?")
        shown("Only with the price on top")
        shot("failed-question-light")
        server.refusal = null
        tap("Try again")
        // It can be taken back as well, and then it is as it was.
        tagged(HOLD_BAR)
        inside(HOLD_BAR, "Undo").performClick()
        shown("Not sent: ")
        assertEquals(1, replies.size)
        tap("Try again")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("again") { replies.size == 2 }
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        assertEquals(listOf("Q1: Only with the price on top", "Q1: Only with the price on top"), replies)
        writes(tickets, unprepared)
        until("taken") { rule.onAllNodesWithText("Build the cart card like this?").fetchSemanticsNodes().isEmpty() }
    }

    @Test
    fun aQuestionThatWentSaysSo() {
        show()
        shown("Build the cart card like this?")
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Not yet")
        writes(tickets, unprepared)
        shown("No longer asked. What you typed was not sent.")
        shot("unsent-light")
        tap("Put in chat")
        tagged(COMPOSER_ACTIONS)
        rule.onNodeWithTag(COMPOSER_FIELD).assertExists()
        shown("Not yet")
        writes(unprepared)
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        shown("Which bundle id")
        tagged(NOTICE_BAR)
        assertEquals(emptyList<String>(), replies)
    }

    @Test
    fun anAnswerCanBeTakenBackWhileTyping() {
        show()
        shown("Build the cart card like this?")
        rule.mainClock.autoAdvance = false
        tap("Yes, build it")
        rule.mainClock.advanceTimeBy(300)
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Only the first")
        rule.activityRule.scenario.onActivity { a ->
            val ime = androidx.core.view.WindowInsetsCompat.Builder().setInsets(androidx.core.view.WindowInsetsCompat.Type.ime(), androidx.core.graphics.Insets.of(0, 0, 0, 800)).build()
            androidx.core.view.ViewCompat.dispatchApplyWindowInsets(a.window.decorView, ime)
        }
        rule.mainClock.advanceTimeBy(300)
        // A choice under a thumb that types is no answer.
        inside(HOLD_BAR, "Undo").assertIsDisplayed()
        // So is the way to the chat.
        rule.onNodeWithTag(CHAT_TAB).assertIsDisplayed()
        shot("hold-typing-light")
        inside(HOLD_BAR, "Undo").performClick()
        rule.mainClock.autoAdvance = true
        shown("Build the cart card like this?")
        assertEquals(emptyList<String>(), replies)
    }

    @Test
    fun aTurnedPhoneKeepsTheAnswerAndTheBackgroundSendsIt() {
        show()
        shown("Build the cart card like this?")
        rule.mainClock.autoAdvance = false
        tap("Yes, build it")
        rule.mainClock.advanceTimeBy(300)
        rule.activityRule.scenario.recreate()
        rule.mainClock.autoAdvance = true
        content()
        // Still to be taken back, and to be answered.
        tagged(HOLD_BAR)
        assertEquals(emptyList<String>(), replies)
        rule.activityRule.scenario.moveToState(androidx.lifecycle.Lifecycle.State.CREATED)
        rule.activityRule.scenario.moveToState(androidx.lifecycle.Lifecycle.State.RESUMED)
        until("sent") { replies.isNotEmpty() }
        assertEquals(listOf("Q1: 1"), replies)
    }

    @Test
    fun aQuestionThatCannotBeShownIsSaidAndTheChatIsOneTapAway() {
        server.with("""{"id":"Q7"}""")
        server.snapshot = snapshot(waiting = 1)
        show()
        tagged(UNREAD)
        inside(UNREAD, "1 question can’t be shown here").assertIsDisplayed()
        rule.onNodeWithText("Nothing waits for you").assertDoesNotExist()
        shot("unread-light")
        inside(UNREAD, "Open chat").performClick()
        shown("Three things need you.")
        writes(cards, """{"id":"Q7"}""")
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        shown("Build the cart card like this?")
        rule.onNodeWithTag(PLACE).performClick()
        tagged(QUESTIONS_SHEET)
        inside(UNREAD, "1 question can’t be shown here").assertIsDisplayed()
    }

    @Test
    fun aQuestionThatChangedHasAnEmptyField() {
        server.with(tickets)
        show()
        shown("Fix these three tickets now?")
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Only the first")
        writes(tickets.replace("Fix these three tickets now?", "Delete these three tickets?"))
        shown("Delete these three tickets?")
        inside(NOTICE_BAR, "“Only the first” was not sent, and is kept in the list").assertIsDisplayed()
        rule.onNode(hasTestTag(OWN_WORDS) and hasText("Only the first")).assertDoesNotExist()
        rule.onNodeWithText("In my own words…", useUnmergedTree = true).assertIsDisplayed()
    }

    @Test
    fun nothingWaitingIsCalmAndHasTheComposer() {
        server.with()
        server.snapshot = snapshot(waiting = 0)
        show()
        tagged(CALM)
        rule.onNodeWithText("Nothing waits for you").assertIsDisplayed()
        rule.onNodeWithText("For you").assertIsDisplayed()
        rule.onNodeWithTag(COMPOSER_ACTIONS).assertIsDisplayed()
        shot("calm-light")
        writes(cards)
        shown("Build the cart card like this?")
    }

    @Test
    fun offlineKeepsTheListAndTurnsAnswersOff() {
        show()
        shown("Build the cart card like this?")
        rule.onNodeWithText("No").assertIsEnabled()
        server.push(snapshot(online = false))
        shown("Answers are off")
        rule.onNodeWithText("Build the cart card like this?").assertIsDisplayed()
        rule.onNodeWithText("No").assertIsNotEnabled()
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Only on Mondays")
        shot("offline-light")
        server.push(snapshot())
        until("on") { rule.onAllNodesWithText("Answers are off", substring = true).fetchSemanticsNodes().isEmpty() }
        rule.onNodeWithText("No").assertIsEnabled()
        rule.onNode(hasTestTag(OWN_WORDS) and hasText("Only on Mondays")).assertIsDisplayed()
        assertEquals(emptyList<String>(), replies)
    }

    @Test
    fun picturesOpenWithTheAnswersUnderThem() {
        show(ThemeMode.Dark)
        shown("Build the cart card like this?")
        until("the pictures") { rule.onAllNodesWithTag(PICTURE_STRIP).fetchSemanticsNodes().isNotEmpty() }
        rule.onNodeWithText("2").performClick()
        tagged(PICTURE_VIEWER)
        shown("2 of 2 · The cart, empty")
        rule.onNodeWithText("no picture here please").assertIsDisplayed()
        rule.onNodeWithText("Yes, build it").assertIsDisplayed()
        shot("viewer-dark")
        tap("Hide")
        rule.onNodeWithText("Yes, build it").assertDoesNotExist()
        tap("shop is asking")
        rule.onNodeWithContentDescription("In my own words").assertIsDisplayed()
        // An answer goes on to the next question, not the next picture.
        tap("Later")
        gone(PICTURE_VIEWER)
        shown("Fix these three tickets now?")
    }

    @Test
    fun aPictureThatCannotBeOpenedSaysSoAndNamesItsSession() {
        server.files.remove("$folder/2.png")
        show()
        shown("Build the cart card like this?")
        shown("Can’t be opened now")
        shot("picture-missing-light")
        rule.onNodeWithText("2").performClick()
        tagged(PICTURE_VIEWER)
        shown("This picture can’t be opened now")
        rule.onNodeWithText("Yes, build it").assertIsDisplayed()
        // Its session is named once.
        assertEquals(1, rule.onAllNodesWithText("Shop: cards", substring = true).fetchSemanticsNodes().size)
        shot("viewer-missing-light")
        // Back again, it is tried once more.
        rule.onNodeWithText("Try again").performScrollTo().performClick()
        shown("This picture can’t be opened now")
        rule.onNodeWithText("Open Shop: cards").performScrollTo().performClick()
        gone(PICTURE_VIEWER)
        shown("Shop: cards")
    }

    @Test
    fun whatAnAnswerSendsShowsWhereItsLabelDoesNotTell() {
        server.with(q("Q1", "Ship it?").replace("Q1: 2", "Q1: ask me again on Monday").replace(""""own_words":"Q1: """", """"own_words":"Q1, but first: """"))
        show()
        shown("Ship it?")
        rule.onNodeWithText("Sends “Q1: ask me again on Monday”", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithText("Sends “Q1, but first:” and then your words").assertIsDisplayed()
        rule.onNodeWithText("Sends “Q1: 1”", useUnmergedTree = true).assertDoesNotExist()
        rule.onNodeWithText("Sends “Q1: 3”", useUnmergedTree = true).assertDoesNotExist()
        shot("sends-light")
    }

    @Test
    fun itsOwnQuestionComesFirst() {
        val asks = """{"questions":[{"question":"Which color?","header":"Color","multiSelect":false,"options":[{"label":"Blue","description":""},{"label":"Red","description":""}]}]}"""
        server = FakeServer(snapshot(), mapOf("shop" to chat + TranscriptEntry(3, "a2", role = "assistant", blocks = listOf(Block("tool_use", id = "q1", name = "AskUserQuestion", input = Json.parseToJsonElement(asks)))))).with(cards, tickets)
        show()
        tagged(QUESTION_CARD)
        rule.onNodeWithText("shop’s own question comes first, then these").assertIsDisplayed()
        rule.onNodeWithText("Which color?").assertIsDisplayed()
        rule.onAllNodesWithTag(ANSWERS).fetchSemanticsNodes().let { assertTrue(it.isEmpty()) }
        shot("dialog-light")
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun noAnswerIsCutAtFontScale2() {
        val means = "Nothing new to build, the drawing is there already"
        server.with(cards.replace("\"No\"", "\"$long\"").replace("\"pick\":true", "\"pick\":true,\"description\":\"$means\""))
        show()
        shown("Build the cart card like this?")
        shot("question-fs2")
        for (words in listOf(means, long)) {
            val option = rule.onNodeWithText(words, useUnmergedTree = true).performScrollTo()
            val out = mutableListOf<TextLayoutResult>()
            option.fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(out)
            assertTrue("all of it: $words", !out.single().hasVisualOverflow)
        }
        // The last of them.
        rule.onNodeWithTag(OWN_WORDS).performScrollTo().assertIsDisplayed()
        shot("question-fs2-end")
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedTheListStandsBesideTheQuestion() {
        show()
        shown("Question 1 of 3")
        // Its own two panes, not a third beside the sessions.
        rule.onNodeWithText("3 questions ·", substring = true).assertDoesNotExist()
        inside(QUESTION_LIST, "Fix these three tickets now?").assertIsDisplayed()
        inside(QUESTION_PANE, "Yes, build it").assertIsDisplayed()
        shot("wide-light")
        // A picture takes the list's place, and the answers stay beside it.
        rule.onAllNodesWithText("1").onFirst().performClick()
        tagged(PICTURE_VIEWER)
        inside(QUESTION_PANE, "Yes, build it").assertIsDisplayed()
        shot("wide-viewer-light")
        rule.onNodeWithContentDescription("Back to the question").performClick()
        inside(QUESTION_LIST, "Fix these three tickets now?").performClick()
        shown("Question 2 of 3")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        shown("Three things need you.")
        inside(QUESTION_LIST, "Fix these three tickets now?").assertIsDisplayed()
        shot("wide-chat-light")
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        // The session that asks opens over this one, and back returns.
        inside(QUESTION_LIST, "Build the cart card").performClick()
        rule.onNode(hasText("Shop: cards") and hasAnyAncestor(hasTestTag(QUESTION_PANE))).performClick()
        until("the other session") { rule.onAllNodesWithTag(QUESTION_PANE).fetchSemanticsNodes().isEmpty() }
        rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        shown("Question 1 of 3")
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedTheLastAnswerCanBeTakenBackToo() {
        server.with(cards)
        show()
        beside("Build the cart card like this?")
        tap("Later")
        tagged(CALM)
        inside(HOLD_BAR, "Undo").performClick()
        shown("Build the cart card like this?")
        assertEquals(emptyList<String>(), replies)
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedInTheDark() {
        show(ThemeMode.Dark)
        shown("Question 1 of 3")
        shot("wide-dark")
    }

    private val dialogAsks = """{"questions":[{"question":"Which color?","header":"Color","multiSelect":false,"options":[{"label":"Blue","description":""},{"label":"Red","description":""}]}]}"""
    private fun asking() = FakeServer(snapshot(), mapOf("shop" to chat + TranscriptEntry(3, "a2", role = "assistant", blocks = listOf(Block("tool_use", id = "q1", name = "AskUserQuestion", input = Json.parseToJsonElement(dialogAsks))))))

    private fun typed(words: String) = rule.onNode(hasTestTag(OWN_WORDS) and hasText(words))

    /** The app is stopped by the system and started again: what it saved of its screens, and what is on the device. */
    private fun killed() {
        rule.activityRule.scenario.onActivity { it.viewModelStore.clear() }
        rule.activityRule.scenario.recreate()
        content()
    }

    @Test
    fun wordsStayWithTheirQuestionWhenTheAppWasStopped() {
        show()
        shown("Build the cart card like this?")
        rule.onNodeWithContentDescription("Next question").performClick()
        shown("Fix these three tickets now?")
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Only the first")
        rule.waitForIdle()
        killed()
        // The same question, with its words.
        shown("2 of 3")
        typed("Only the first").assertIsDisplayed()
        rule.onNodeWithContentDescription("Previous question").performClick()
        shown("1 of 3")
        typed("Only the first").assertDoesNotExist()
    }

    @Test
    fun wordsStayWithTheirQuestionWhenItGoesWhileElsewhere() {
        show()
        shown("Build the cart card like this?")
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Only on Mondays")
        rule.onNodeWithText("Shop: cards").performClick()
        until("the other session") { rule.onAllNodesWithTag(OWN_WORDS).fetchSemanticsNodes().isEmpty() }
        writes(tickets, unprepared)
        rule.waitForIdle()
        rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        shown("What you typed was not sent.")
        rule.onNodeWithContentDescription("Previous question").performClick()
        rule.waitForIdle()
        rule.onNodeWithContentDescription("Previous question").performClick()
        shown("1 of 2")
        typed("Only on Mondays").assertDoesNotExist()
        rule.onNodeWithText("In my own words…", useUnmergedTree = true).assertIsDisplayed()
    }

    @Test
    fun aPictureStaysWithItsQuestion() {
        val other = tickets.dropLast(1) + ""","pictures":[{"path":"$folder/1.png","caption":"The tickets"},{"path":"$folder/1.png","caption":"And more"}]}"""
        server.with(cards, other)
        server.files.remove("$folder/2.png")
        server.snapshot = snapshot(waiting = 2)
        show()
        shown("Build the cart card like this?")
        rule.onNodeWithText("2").performClick()
        tagged(PICTURE_VIEWER)
        shown("This picture can’t be opened now")
        rule.onNodeWithText("Open Shop: cards").performScrollTo().performClick()
        gone(PICTURE_VIEWER)
        writes(other)
        server.files.remove("$folder/2.png")
        rule.waitForIdle()
        rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        shown("Fix these three tickets now?")
        rule.onAllNodesWithTag(PICTURE_VIEWER).fetchSemanticsNodes().let { assertTrue(it.isEmpty()) }
    }

    @Test
    fun anAnswerGivenJustBeforeTheAppIsLeftGoesWhileItIsAway() {
        show()
        shown("Build the cart card like this?")
        tap("Yes, build it")
        tagged(HOLD_BAR)
        assertEquals(emptyList<String>(), replies)
        // Home, or the screen is locked.
        rule.activityRule.scenario.moveToState(androidx.lifecycle.Lifecycle.State.CREATED)
        val end = System.currentTimeMillis() + 4_000
        while (replies.isEmpty() && System.currentTimeMillis() < end) {
            org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper()).idle()
            Thread.sleep(20)
        }
        assertEquals("before anyone opens it again", listOf("Q1: 1"), replies)
        rule.activityRule.scenario.moveToState(androidx.lifecycle.Lifecycle.State.RESUMED)
        until("sent") { rule.onAllNodesWithTag(HOLD_BAR).fetchSemanticsNodes().isEmpty() }
        assertEquals(listOf("Q1: 1"), replies)
    }

    @Test
    fun openingTheChatSendsTheAnswer() {
        show()
        shown("Build the cart card like this?")
        tap("Yes, build it")
        tagged(HOLD_BAR)
        val from = System.currentTimeMillis()
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("sent") { replies.isNotEmpty() }
        assertTrue("at once, not after its 5 seconds", System.currentTimeMillis() - from < 3_000)
        assertEquals(listOf("Q1: 1"), replies)
    }

    @Test
    fun whatTheMachineKeepsSaysSoAndIsNotSentAgain() {
        server.note = "it is sent when the session next starts"
        show()
        shown("Build the cart card like this?")
        tap("Yes, build it")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("sent") { replies.isNotEmpty() }
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        rule.onNodeWithTag(PLACE).performClick()
        tagged(QUESTIONS_SHEET)
        inside(QUESTIONS_SHEET, "Its machine keeps “Yes, build it” for shop").performClick()
        gone(QUESTIONS_SHEET)
        shown("it is sent when the session next starts")
        inside(ANSWERS, "Open chat").assertIsDisplayed()
        rule.onNodeWithText("Send again").assertDoesNotExist()
        shot("at-machine-light")
    }

    @Test
    fun aQuestionOpensThoughTheSessionHasOneOfItsOwn() {
        server = asking().with(cards, tickets)
        show()
        tagged(QUESTION_CARD)
        inside(QUESTION_LIST, "Fix these three tickets now?").performClick()
        shown("2 of 2")
        rule.onNodeWithTag(OWN_WORDS).assertIsDisplayed()
        rule.onNodeWithContentDescription("Previous question").performClick()
        shown("1 of 2")
        shot("past-dialog-light")
        // Back to the one that comes first.
        rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        tagged(QUESTION_CARD)
        rule.onNodeWithText("shop’s own question comes first, then these").assertIsDisplayed()
    }

    /** A tap on the session's own question that lands when that has just gone answers nothing. */
    @Test
    fun aTapAsItsOwnQuestionGoesIsNoAnswerToTheBoards() {
        server = asking().with(cards, tickets)
        show()
        tagged(QUESTION_CARD)
        // It was answered in a terminal.
        val all = snapshot(waiting = 2)
        Thread.sleep(550)
        server.push(all.copy(sessions = all.sessions.map { if (it.sessionId == "shop") it.copy(state = SessionState.Done) else it }))
        tagged(ANSWERS)
        rule.onNodeWithText("Yes, build it").performClick()
        rule.waitForIdle()
        rule.onNodeWithTag(HOLD_BAR).assertDoesNotExist()
        tap("Yes, build it")
        tagged(HOLD_BAR)
        // Their own step back needs no wait.
        rule.onNodeWithText("Undo").performClick()
        shown("Build the cart card like this?")
        rule.onNodeWithText("Yes, build it").performClick()
        tagged(HOLD_BAR)
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedAQuestionOpensThoughTheSessionHasOneOfItsOwn() {
        server = asking().with(cards, tickets)
        show()
        tagged(QUESTION_CARD)
        beside("Fix these three tickets now?")
        inside(QUESTION_LIST, "Fix these three tickets now?").performClick()
        shown("Question 2 of 2")
        inside(QUESTION_PANE, "Yes, build it").assertIsDisplayed()
        rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        tagged(QUESTION_CARD)
    }

    @Suppress("UNCHECKED_CAST")
    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedTheSessionKeepsItsPortsAndItsRewind() {
        val all = snapshot()
        server.snapshot = all.copy(
            machines = all.machines.map { it.copy(capabilities = it.capabilities + Capability.TUNNEL) },
            serverCapabilities = listOf(Capability.TUNNEL),
            sessions = all.sessions.map { it.copy(ports = listOf(PortInfo(5173))) },
        )
        show()
        shown("Question 1 of 3")
        shown("5173")
        // One that was started from here before.
        val rewind = koin.koin.get<dev.pooltime.core.rewind.Rewinds>().of("shop")
        val state = rewind.javaClass.getDeclaredField("_ui").apply { isAccessible = true }.get(rewind) as kotlinx.coroutines.flow.MutableStateFlow<dev.pooltime.core.rewind.RewindUi>
        state.value = state.value.copy(running = dev.pooltime.core.rewind.RewindRunning(dev.pooltime.core.proto.RewindPoint("u1", text = "Look after the shop"), dev.pooltime.core.proto.RewindMode.entries.first(), force = false))
        shown("Rewinding to")
        shot("wide-ports-light")
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedAReasonStandsOnce() {
        server.refusal = "mini-1 did not take it"
        server.refusalStatus = io.ktor.http.HttpStatusCode.BadRequest
        show()
        shown("Question 1 of 3")
        tap("Yes, build it")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("tried") { replies.isNotEmpty() }
        inside(QUESTION_LIST, "Build the cart card like this?").performClick()
        inside(QUESTION_PANE, "Not sent: mini-1 did not take it").assertIsDisplayed()
        inside(QUESTION_LIST, "Not sent").assertIsDisplayed()
        inside(QUESTION_LIST, "did not take it").assertDoesNotExist()
        shot("wide-not-sent-light")
    }

    @Test
    fun anIdCanBeAnyWord() {
        server.with(cards.replace("\"Q1\"", "\"header\""), tickets.replace("\"Q2\"", "\"unread\""), """{"id":"Q7"}""")
        server.snapshot = snapshot(waiting = 0)
        show()
        shown("Build the cart card like this?")
        rule.onNodeWithTag(PLACE).performClick()
        tagged(QUESTIONS_SHEET)
        inside(UNREAD, "1 question can’t be shown here").assertIsDisplayed()
    }

    private val asker = "/home/user/git/shop/.claude/worktrees/cards"
    private val linked = q(
        "Q1",
        "The cart card shows the price **above** the picture now:\n- the `price` first\n- then both buttons\n\nShall I merge it? Before and after pictures: [pictures.html]($asker/.scratch/show/pictures.html), the [preview](https://shop.example/cart) and [#553](https://github.com/acme/shop/issues/553).",
        ""","from":{"name":"Shop: cards","session":"cards"}""",
    )

    /** The session that asks runs on another machine than the one that keeps the list. */
    private fun elsewhere() {
        server.snapshot = snapshot(waiting = 1).let { all ->
            val (shop, cards) = all.sessions
            all.copy(machines = all.machines + MachineInfo(name = "mini-2", online = true, capabilities = listOf("reply")), sessions = listOf(shop, cards.copy(machine = "mini-2", cwd = asker, projectDir = asker)))
        }
        server.files["$asker/.scratch/show/pictures.html"] = "<p>Before and after</p>".encodeToByteArray()
    }

    private fun tapLink(on: String, link: String) {
        val node = rule.onNode(hasText(on, substring = true) and hasAnyAncestor(hasTestTag(QUESTION)))
        val at = node.layout().run { getBoundingBox(layoutInput.text.text.indexOf(link).also { assertTrue(link, it >= 0) } + 1).center }
        node.performTouchInput { click(at) }
        rule.waitForIdle()
    }

    @Test
    fun aLinkInAQuestionOpensAFileAPageAndAnIssue() {
        server.with(linked)
        elsewhere()
        show()
        shown("Shall I merge it?")
        rule.onAllNodesWithText("](", substring = true).fetchSemanticsNodes().let { assertTrue("no link shows its address", it.isEmpty()) }
        shot("links-light")
        fun opened() = org.robolectric.Shadows.shadowOf(rule.activity).nextStartedActivity?.dataString
        tapLink("Shall I merge it?", "preview")
        assertEquals("https://shop.example/cart", opened())
        tapLink("Shall I merge it?", "#553")
        assertEquals("https://github.com/acme/shop/issues/553", opened())
        // On the machine of the session that asks, as one that it names.
        tapLink("Shall I merge it?", "pictures.html")
        until("the file") { server.filesRead.any { "pictures.html" in it } }
        assertEquals("mini-2 $asker/.scratch/show/pictures.html cards", server.filesRead.first { "pictures.html" in it })
    }

    @Test
    fun onlyTheSentenceThatAsksIsBold() {
        server.with(linked)
        show()
        shown("Shall I merge it?")
        val text = rule.onNode(hasText("Shall I merge it?", substring = true) and hasAnyAncestor(hasTestTag(QUESTION))).layout().layoutInput
        assertEquals(listOf("Shall I merge it?"), text.text.spanStyles.filter { it.item.fontWeight == androidx.compose.ui.text.font.FontWeight.SemiBold }.map { text.text.text.substring(it.start, it.end) })
        assertTrue((text.style.fontWeight ?: androidx.compose.ui.text.font.FontWeight.Normal) <= androidx.compose.ui.text.font.FontWeight.Normal)
        // Its list is one, and its marks don't show.
        rule.onNodeWithText("the price first").assertIsDisplayed()
        rule.onAllNodesWithText("**", substring = true).fetchSemanticsNodes().let { assertTrue(it.isEmpty()) }
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedALinkReadsAsItsNameInTheListToo() {
        server.with(q("Q1", "Is this fine? See [pictures.html]($asker/.scratch/show/pictures.html)", ""","from":{"name":"Shop: cards","session":"cards"}"""))
        elsewhere()
        show(ThemeMode.Dark)
        beside("Is this fine? See pictures.html")
        inside(QUESTION_LIST, "Is this fine? See pictures.html").assertIsDisplayed()
        // The file has the whole window, as the list and the question had.
        tapLink("Is this fine?", "pictures.html")
        until("the file") { server.filesRead.any { "pictures.html" in it } }
        rule.onAllNodesWithTag(QUESTION_LIST).fetchSemanticsNodes().let { assertTrue(it.isEmpty()) }
        rule.onNodeWithText("Pick a session to read it here").assertDoesNotExist()
    }

    @Test
    fun aQuestionIsMarkdownAsItsDetailIs() {
        server.with(q("Q1", "Drop the *old* `cart_total` column?", ""","detail":"It is **not** used.""""))
        show()
        shown("Drop the old cart_total column?")
        shown("It is not used.")
    }

    @Test
    fun whatStaysOnThisPhoneSaysSo() {
        show()
        shown("Build the cart card like this?")
        server.files.remove("$folder/board.json")
        server.push(snapshot(9))
        shown("The newer one didn't load")
        tap("Yes, build it")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        tagged(WAITING_BAR)
        inside(WAITING_BAR, "“Yes, build it” is kept on this phone and goes to shop once its newest list is read").assertIsDisplayed()
        assertEquals(emptyList<String>(), replies)
        shot("waiting-light")
    }

    /** `Shop: cards` asks two things in one dialog, on another machine, and the board shows them. [away]: the board's own machine is. */
    private fun dialog(away: Boolean = false, version: Int = 1): Snapshot {
        val all = snapshot(version, 2)
        val (shop, asker) = all.sessions.map { it.copy(profile = "home") }
        val cards = asker.copy(machine = "mini-2", state = SessionState.Blocked, with = With("shop assistant", "shop"))
        return all.copy(
            machines = listOf(MachineInfo(name = "mini-1", online = !away, capabilities = listOf("reply")), MachineInfo(name = "mini-2", online = true, capabilities = listOf("reply", Capability.SHOWN_ANSWERS))),
            serverCapabilities = listOf(Capability.REPLY_AS_SHOWN),
            sessions = if (away) listOf(cards) else listOf(shop, cards),
            offlineSessions = if (away) listOf(shop.copy(offlineSince = now - 60_000)) else emptyList(),
        )
    }

    private fun asked(id: String, text: String, vararg options: Pair<String, String>) =
        """{"id":"$id","text":"$text","at":${now / 1000 - 3660},"own_words":"$id: ","from":{"name":"Shop: cards","session":"cards"},
            "options":[${options.withIndex().joinToString(",") { (i, o) -> """{"label":"${o.first}","send":"$id: ${i + 1}","description":"${o.second}","pick":${i == 0}}""" }}]}"""

    private fun covering(vararg questions: String) = boardOf(*questions).decodeToString().replace("{\"v\":1,", """{"v":1,"covers":[{"session":"cards","dialog":"t1"}],""").encodeToByteArray()

    private fun answersGoStraight(theme: ThemeMode) {
        val name = theme.name.lowercase()
        val merge = asked("Q1", "Put the new cart card live today?", "Yes" to "It goes out with tonight's release", "Wait" to "Until the search is done too")
        val colour = asked("Q2", "Which colour for the pay button?", "Green" to "As on the old card", "Blue" to "As the rest of the shop")
        val key = asked("Q3", "Try the card with the shop's test key, token=•••?", "Yes" to "Only on the test shop", "No" to "I leave it out")
        server = FakeServer(dialog(), mapOf("shop" to chat))
        server.files["$folder/board.json"] = covering(merge, colour)
        show(theme)
        shown("Put the new cart card live today?")
        rule.mainClock.autoAdvance = false
        tap("Yes")
        rule.mainClock.advanceTimeBy(300)
        rule.onNode(hasContentDescription("“Yes” goes to Shop: cards in 5 seconds") and hasAnyAncestor(hasTestTag(HOLD_BAR))).assertIsDisplayed()
        shot("straight-holding-$name")
        rule.mainClock.autoAdvance = true
        // The other question of its dialog has no answer yet.
        rule.onNodeWithTag(CHAT_TAB).performClick()
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        tagged(WAITING_BAR)
        inside(WAITING_BAR, "“Yes” is kept on this phone and goes to Shop: cards once you've answered its other question").assertIsDisplayed()
        shot("straight-waiting-bar-$name")
        inside(WAITING_BAR, "Show").performClick()
        shown("Put the new cart card live today?")
        inside(ANSWERS, "Undo").assertIsDisplayed()
        shot("straight-waiting-$name")
        assertEquals(emptyList<String>(), replies)
        rule.onNodeWithTag(PLACE).performClick()
        tagged(QUESTIONS_SHEET)
        inside(QUESTIONS_SHEET, "Which colour for the pay button?").performClick()
        gone(QUESTIONS_SHEET)
        tap("Green")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("sent") { replies.isNotEmpty() }
        assertTrue(server.sent.last { "/reply " in it }.startsWith("/sessions/cards/reply "))
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        // Nothing needs an answer, so the list itself is there.
        shown("Shop: cards has “Yes” since")
        shot("straight-sent-$name")
        assertEquals(1, replies.size)
        // A part is hidden, and its session takes no answer from here; the board's machine is away by now.
        server.files["$folder/board.json"] = covering(key)
        server.push(dialog(version = 3))
        shown("Try the card with the shop's test key")
        shown("••• hides what looks like a key or password")
        // What was answered is not "no longer asked".
        rule.onNodeWithTag(NOTICE_BAR).assertDoesNotExist()
        shot("straight-hidden-$name")
        server.turnsAway += "cards"
        server.push(dialog(away = true, version = 2))
        tap("Yes")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("turned away") { replies.size == 2 }
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        shown("Shop: cards didn't take “Yes” directly, so it goes through shop once mini-1 is back")
        shot("straight-through-$name")
    }

    @Test
    fun anAnswerGoesStraightToTheSessionThatAsks() = answersGoStraight(ThemeMode.Light)

    @Test
    fun anAnswerGoesStraightInTheDark() = answersGoStraight(ThemeMode.Dark)

    /** `Shop: cards` asks in its text, on another machine, and the board shows it. */
    private fun textual(version: Int = 1, works: Boolean = false): Snapshot {
        val all = dialog(version = version)
        val cards = all.sessions[1].copy(needs = "Shall I merge #12?", state = if (works) SessionState.Working else SessionState.Blocked, status = if (works) SessionStatus.Busy else null)
        return all.copy(
            machines = all.machines.map { if (it.name == "mini-2") it.copy(capabilities = it.capabilities + Capability.REPLY_AFTER) else it },
            serverCapabilities = all.serverCapabilities + Capability.REPLY_AFTER,
            sessions = listOf(all.sessions[0].let { it.copy(board = it.board?.copy(waiting = 1)) }, cards),
        )
    }

    private val merge = asked("Q1", "Merge the new cart card?", "Yes" to "", "Yes, but tomorrow morning" to "", "No" to "").replace(""","description":""""", "")
    private val said = "The cart card is done. All 212 tests pass, and the price now stands first.\n\nIt changes the checkout page for everyone as soon as it is merged.\n\nShall I merge #12?"
    private val longSaid = "The cart card is done. Here is all that changed:\n\n" + listOf(
        "The price stands first, in the size of the title", "The picture takes what is left of the height", "The two buttons stay side by side down to 320 dp",
        "An empty cart shows the way back to the shop", "The coupon field moved under the total", "The total no longer jumps when a line is removed",
        "Prices in other currencies wrap between the number and the sign", "The old card and its 14 styles are gone",
    ).joinToString("\n") { "- $it" } + "\n\n## What I checked\n\nAll 212 tests pass, 9 of them new. I looked at it on a small phone, a large one and a tablet, in light and dark, and with text at twice its size. The page loads as fast as before.\n\nIt changes the checkout page for everyone as soon as it is merged. Going back takes one revert, and no data changes.\n\nShall I merge #12?"

    private fun inText(question: String) = boardOf(question).decodeToString().replace("{\"v\":1,", """{"v":1,"covers":[{"session":"cards","needs":"Shall I merge #12?"}],""").encodeToByteArray()

    private fun asksInText(theme: ThemeMode = ThemeMode.Light, text: String = said) {
        server = FakeServer(textual(), mapOf("shop" to chat))
        server.files["$folder/board.json"] = inText(merge)
        server.lastSaid["cards"] = LastMessage("m1", text)
        show(theme)
        shown("Merge the new cart card?")
        shown("Goes through shop: Shop: cards may ask you again")
    }

    private fun textStates(theme: ThemeMode) {
        val name = theme.name.lowercase()
        asksInText(theme)
        rule.onAllNodesWithText("Goes through shop: Shop: cards may ask you again").assertCountEquals(1)
        shot("text-through-$name")
        server.files["$folder/board.json"] = inText(asked("Q1", "Merge the new cart card?", "Yes" to "", "No" to ""))
        server.push(textual(version = 2))
        until("two choices") { rule.onAllNodesWithText("Yes, but tomorrow morning").fetchSemanticsNodes().isEmpty() }
        shot("text-question-$name")
        tap("Yes")
        tagged(FINISHED)
        rule.onNodeWithText("You asked: “Shall I merge #12?”\n\nYes").assertIsDisplayed()
        rule.onNodeWithText("Goes to Shop: cards as your message").assertIsDisplayed()
        inside(SAID, "It changes the checkout page for everyone").assertIsDisplayed()
        rule.onNodeWithText("Merge the new cart card?").assertDoesNotExist()
        shot("text-finished-$name")
        // It goes on, before they send.
        server.push(textual(version = 2, works = true))
        shown("Shop: cards has gone on since, so this can’t be sent")
        rule.onNodeWithText("Send").assertDoesNotExist()
        rule.onNodeWithText("Open Shop: cards").assertIsDisplayed()
        shot("text-gone-on-$name")
        tap("Back")
        shown("Merge the new cart card?")
        assertEquals(emptyList<String>(), replies)
    }

    @Test
    fun aTextAnswerIsSeenFinishedFirst() = textStates(ThemeMode.Light)

    @Test
    fun aTextAnswerIsSeenFinishedFirstInTheDark() = textStates(ThemeMode.Dark)

    private fun longMessage(theme: ThemeMode) {
        asksInText(theme, longSaid)
        tap("No")
        tagged(FINISHED)
        rule.onNodeWithText("Send").assertIsDisplayed()
        rule.onNodeWithText("Back").assertIsDisplayed()
        assertTrue(fadedOut(SAID))
        shot("text-long-${theme.name.lowercase()}")
        rule.onNodeWithTag(SAID).performTouchInput { repeat(4) { swipeUp() } }
        rule.waitForIdle()
        inside(SAID, "Shall I merge #12?").assertIsDisplayed()
        rule.onNodeWithText("Send").assertIsDisplayed()
        shot("text-long-end-${theme.name.lowercase()}")
    }

    @Test
    fun aLongLastMessageLeavesTheButtonsInReach() = longMessage(ThemeMode.Light)

    @Test
    fun aLongLastMessageLeavesTheButtonsInReachInTheDark() = longMessage(ThemeMode.Dark)

    /** Whether something is written in the last [above] dp of what shows of [tag]. */
    private fun inkAtEnd(tag: String, above: Float): Boolean {
        val b = rule.onNodeWithTag(tag).fetchSemanticsNode().boundsInRoot
        val all = androidx.core.graphics.createBitmap(rule.activity.window.decorView.width, rule.activity.window.decorView.height)
        rule.runOnUiThread { rule.activity.window.decorView.draw(Canvas(all)) }
        val rows = (above * rule.density.density).toInt()
        // Past the round corners.
        val ground = all.getPixel(b.center.x.toInt(), b.bottom.toInt() - 2)
        fun far(p: Int) = maxOf(kotlin.math.abs(android.graphics.Color.red(p) - android.graphics.Color.red(ground)), kotlin.math.abs(android.graphics.Color.green(p) - android.graphics.Color.green(ground)), kotlin.math.abs(android.graphics.Color.blue(p) - android.graphics.Color.blue(ground))) > 40
        return (b.bottom.toInt() - rows until b.bottom.toInt() - 1).any { y -> (b.left.toInt() + 80 until b.right.toInt() - 80).any { x -> far(all.getPixel(x, y)) } }
    }

    private fun fadedOut(tag: String) = !inkAtEnd(tag, above = 4f)

    private fun smallAndLarge(theme: ThemeMode) {
        asksInText(theme)
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Yes, but wait until the search is done, and tell me when it is live. Then look at the old card once more, and take out what nobody uses.")
        Thread.sleep(550)
        rule.onNodeWithContentDescription("Send").performClick()
        tagged(FINISHED)
        rule.onNodeWithText("Send").assertIsDisplayed()
        rule.onNodeWithText("Back").assertIsDisplayed()
        inside(SAID, "The cart card is done").assertIsDisplayed()
        shot("text-finished-small-large-text-${theme.name.lowercase()}")
        fun high(tag: String) = rule.onNodeWithTag(tag).fetchSemanticsNode().boundsInRoot.height
        assertTrue("${high(FINISHED)} and ${high(SAID)}", high(FINISHED) > high(SAID))
        // Neither ends as if that were all of it.
        for (tag in listOf(FINISHED, SAID)) assertTrue(tag, fadedOut(tag))
        rule.onNodeWithTag(FINISHED).performTouchInput { repeat(4) { swipeUp() } }
        rule.waitForIdle()
        assertTrue("its end is there whole", inkAtEnd(FINISHED, above = 36f))
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun onASmallPhoneWithLargeTextTheButtonsStay() = smallAndLarge(ThemeMode.Light)

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun onASmallPhoneWithLargeTextTheButtonsStayInTheDark() = smallAndLarge(ThemeMode.Dark)

    @Test
    fun aFinishedMessageGoesToTheSessionThatAsks() {
        asksInText()
        // The board's own wording goes the old way, at a tap.
        tap("Yes, but tomorrow morning")
        tagged(HOLD_BAR)
        inside(HOLD_BAR, "Undo").performClick()
        shown("Merge the new cart card?")
        rule.onNodeWithTag(OWN_WORDS).performTextInput("After lunch")
        Thread.sleep(550)
        rule.onNodeWithContentDescription("Send").performClick()
        tagged(FINISHED)
        rule.onNodeWithTag(OWN_WORDS).assertDoesNotExist()
        tap("Back")
        // What they typed is still there; so it is after the phone's own back.
        rule.onNode(hasTestTag(OWN_WORDS) and hasText("After lunch")).assertIsDisplayed()
        Thread.sleep(550)
        rule.onNodeWithContentDescription("Send").performClick()
        tagged(FINISHED)
        rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
        gone(FINISHED)
        assertEquals(emptyList<String>(), replies)
        tap("Yes")
        tagged(FINISHED)
        // A turned phone keeps it.
        rule.activityRule.scenario.recreate()
        content()
        tagged(FINISHED)
        tap("Send")
        gone(FINISHED)
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("sent") { replies.isNotEmpty() }
        val sent = server.sent.single { "/reply " in it }
        assertTrue(sent, sent.startsWith("/sessions/cards/reply ") && """"after":{"id":"m1","line":"Shall I merge #12?"}""" in sent)
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        shown("Shop: cards has “Yes” since")
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedTheFinishedMessageStandsBesideTheList() {
        asksInText()
        tap("Yes")
        tagged(FINISHED)
        inside(QUESTION_PANE, "Goes to Shop: cards as your message").assertIsDisplayed()
        inside(QUESTION_LIST, "Merge the new cart card?").assertIsDisplayed()
        shot("text-finished-unfolded")
    }

    @Test
    fun theFleetsNameSaysWhereItGoesAndOpensThatSession() {
        server = FakeServer(textual(), mapOf("shop" to chat, "cards" to listOf(TranscriptEntry(1, "c1", role = "assistant", blocks = listOf(Block("text", "On the next card now."))))))
        server.files["$folder/board.json"] = inText(merge.replace("Shop: cards", "Payments"))
        server.lastSaid["cards"] = LastMessage("m1", said)
        show()
        shown("Goes through shop: Shop: cards may ask you again")
        tap("Yes")
        tagged(FINISHED)
        rule.onNodeWithText("Goes to Shop: cards as your message").assertIsDisplayed()
        rule.onNodeWithText("Shop: cards · 1h · wrote last:").assertIsDisplayed()
        rule.onAllNodesWithText("Payments", substring = true).assertCountEquals(0)
        server.push(textual(works = true))
        shown("Shop: cards has gone on since")
        tap("Open Shop: cards")
        shown("On the next card now.")
        assertEquals(emptyList<String>(), replies)
    }

    /** Nobody can say what became of it: said once, until it is dismissed. */
    @Test
    fun anAnswerWhoseQuestionWentSaysThatItMayHaveArrived() {
        asksInText()
        server.refusal = "cut off"
        tap("Yes")
        tagged(FINISHED)
        tap("Send")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("tried") { replies.isNotEmpty() }
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        server.files["$folder/board.json"] = boardOf()
        server.push(textual(version = 2))
        shown("“Yes” may have arrived")
        rule.onNodeWithText("Merge the new cart card?").performClick()
        shown("Not confirmed yet: “Yes” may have arrived")
        shot("text-adrift")
        rule.onNodeWithText("Dismiss").assertDoesNotExist()
        rule.onNodeWithText("Undo").assertDoesNotExist()
        // An older server by now, which can't be asked.
        server.push(dialog(version = 3))
        shown("Dismiss", within = NEXT_TRY)
        tap("Dismiss")
        until("dismissed") { rule.onAllNodesWithText("Merge the new cart card?").fetchSemanticsNodes().isEmpty() }
    }

    /** Its question is still there, and nothing sends the answer again: its owner can always get out. */
    private fun mayHaveArrived(theme: ThemeMode) {
        asksInText(theme)
        server.refusal = "cut off"
        tap("Yes")
        tagged(FINISHED)
        tap("Send")
        rule.onNodeWithTag(CHAT_TAB).performClick()
        until("tried") { replies.isNotEmpty() }
        rule.onNodeWithTag(FOR_YOU_TAB).performClick()
        // An older server for a moment, which can't be asked.
        server.push(dialog(version = 2))
        shown("It may have arrived", within = NEXT_TRY)
        server.push(textual(version = 3))
        rule.waitForIdle()
        rule.onNodeWithText("Send again").assertIsDisplayed()
        rule.onNodeWithText("Dismiss").assertIsDisplayed()
        shot("text-may-have-arrived-${theme.name.lowercase()}")
        tap("Dismiss")
        until("dismissed") { rule.onAllNodesWithText("It may have arrived", substring = true).fetchSemanticsNodes().isEmpty() }
        rule.onNodeWithText("Merge the new cart card?").assertIsDisplayed()
        rule.onNodeWithText("Send again").assertDoesNotExist()
    }

    @Test
    fun anAnswerThatMayHaveArrivedCanBeDismissed() = mayHaveArrived(ThemeMode.Light)

    @Test
    fun anAnswerThatMayHaveArrivedCanBeDismissedInTheDark() = mayHaveArrived(ThemeMode.Dark)
}
