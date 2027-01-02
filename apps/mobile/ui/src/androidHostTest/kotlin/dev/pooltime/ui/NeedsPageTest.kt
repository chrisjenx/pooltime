package dev.pooltime.ui

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.os.Looper
import androidx.activity.compose.setContent
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.AlertsWith
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.OpenPlan
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.screens.HELD_ANSWER
import dev.pooltime.ui.screens.NEED_DIALOG
import dev.pooltime.ui.screens.assistantRowTag
import dev.pooltime.ui.screens.board.ASSISTANT_PAGE
import dev.pooltime.ui.screens.board.WROTE
import dev.pooltime.ui.screens.prompt.PROMPT_ALLOW
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import org.junit.After
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Shadows.shadowOf
import org.koin.compose.KoinIsolatedContext
import org.koin.core.KoinApplication
import org.koin.dsl.koinApplication
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.ByteArrayOutputStream
import java.time.Duration

/**
 * What the sessions an assistant looks after wait with, opened and answered from its page, in the whole
 * app over a [FakeServer]. Screenshots go to `ui/build/outputs/roborazzi/needs/` with
 * `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h860dp-xhdpi")
class NeedsPageTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val now = System.currentTimeMillis()
    private val minute = 60_000L
    private val folder = "/home/user/git/shop"
    private var koin: KoinApplication? = null

    @After
    fun tearDown() {
        rule.endApp(koin)
    }

    private fun session(id: String, name: String) = FleetSession(
        machine = "mini-1", sessionId = id, jobId = id, name = name, cwd = folder, projectDir = folder, status = SessionStatus.Idle,
        state = SessionState.Working, activity = Activity(ActivityKind.Active), detail = "", createdAt = now - 90 * minute, profile = "claude",
    )

    private fun waits(since: Long) = AlertsWith(list = "shop", session = "shop-1", waits = true, since = now - since)

    private val flagWords = "Look at the new cart card on your phone and say if the price is big enough"
    private val askWords = "Which cart card should I build?"

    private val sessions = listOf(
        session("shop-1", "shop assistant").copy(color = "orange"),
        session("cards", "cart cards").copy(state = SessionState.Blocked, needs = askWords, alertsWith = waits(3 * minute)),
        session("mail", "login mail").copy(needsYou = NeedsYou(what = flagWords, since = now - 12 * minute), alertsWith = waits(12 * minute)),
        session("coupons", "coupons").copy(state = SessionState.Blocked, needs = "approve plan", plan = OpenPlan("p1", "## Two coupons at once\n\n1. Take a second code at checkout\n2. Apply the percent one first, then the amount\n3. Never let the sum go below zero\n4. Tests for each order of the two"), alertsWith = waits(25 * minute)),
        session("layout", "checkout").copy(state = SessionState.Blocked, needs = "answer: Which layout?", dialog = "d1", alertsWith = waits(minute)),
    )

    private fun picture(price: Float, colour: Int): ByteArray {
        val b = Bitmap.createBitmap(540, 1080, Bitmap.Config.ARGB_8888)
        val p = Paint(Paint.ANTI_ALIAS_FLAG)
        Canvas(b).run {
            drawColor(0xFFF6F4F0.toInt())
            fun text(s: String, x: Float, y: Float, size: Float, c: Int = 0xFF222222.toInt()) { p.color = c; p.textSize = size; p.isFakeBoldText = true; drawText(s, x, y, p) }
            text("Your cart", 40f, 110f, 56f)
            for (i in 0..1) {
                val top = 170f + i * 400f
                p.color = -1; drawRoundRect(30f, top, 510f, top + 370f, 32f, 32f, p)
                p.color = colour; drawRoundRect(55f, top + 25f, 485f, top + 200f, 20f, 20f, p)
                text(if (i == 0) "Blue mug" else "Tea towel", 60f, top + 255f, 40f)
                text(if (i == 0) "€12" else "€8", 60f, top + 255f + price, price)
            }
            p.color = 0xFF2F5BD0.toInt(); drawRoundRect(30f, 960f, 510f, 1050f, 45f, 45f, p)
            text("Pay €20", 200f, 1020f, 42f, -1)
        }
        return ByteArrayOutputStream().also { b.compress(Bitmap.CompressFormat.PNG, 90, it) }.toByteArray()
    }

    private val caps = listOf(Capability.PEEK_WROTE, Capability.REPLY_ONCE, Capability.REPLY_AFTER, Capability.REPLY_AS_SHOWN, Capability.SHOWN_ANSWERS)

    private fun show(capabilities: List<String> = caps, sessions: List<FleetSession> = this.sessions, prepare: FakeServer.() -> Unit = {}): FakeServer {
        val snapshot = Snapshot(machines = listOf(MachineInfo(name = "mini-1", online = true, capabilities = capabilities)), sessions = sessions, serverCapabilities = capabilities + ServerCapability.LISTS)
        val server = FakeServer(snapshot, emptyMap()).apply {
            lists["shop"] = Json.parseToJsonElement("""{"id":"shop","profile":"claude","project":"example/shop","rev":1,"now":$now,"about":{"title":"shop","assistant":"shop-1","running":"on"},"questions":{},"requests":{},"messages":{}}""").jsonObject
            files["$folder/a.png"] = picture(44f, 0xFF9DB8E8.toInt())
            files["$folder/b.png"] = picture(84f, 0xFFF2C29A.toInt())
            peeks["cards"] = """{"last":{"id":"m1","text":"…","shown":[{"label":"Card A","target":"$folder/a.png"},{"label":"Card B","target":"$folder/b.png"}]},"wrote":{"asks":"$askWords","line":"$askWords","choices":["Card A, small price","Card B, big price"],"rest":"Both are built, at your phone’s size. B makes the price bigger, A fits one more item on the screen."}}"""
            peeks["mail"] = """{"last":{"id":"m2","text":"The card is on your phone now, on the shop’s start page. I made the price larger and moved it above the button.","shown":[{"label":"Card","target":"$folder/b.png"}]}}"""
            peeks["coupons"] = "{}"
            peeks["layout"] = """{"question":{"tool_use_id":"d1","questions":[{"question":"Which layout do you want for the checkout?","header":"Layout","options":[{"label":"One page","description":"All at once"},{"label":"Two steps","description":"Address first"}]}]},"belongs":[{"said":"Both are drawn."}]}"""
            prepare()
        }
        koin = koinApplication { modules(server.modules(ThemeMode.Light)) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin!!) { PooltimeApp() } } }
        until { rule.onAllNodesWithTag(assistantRowTag("shop")).fetchSemanticsNodes().isNotEmpty() }
        rule.onNodeWithTag(assistantRowTag("shop")).performClick()
        until { rule.onAllNodesWithTag(ASSISTANT_PAGE).fetchSemanticsNodes().isNotEmpty() }
        return server
    }

    private fun until(done: () -> Boolean) {
        rule.waitUntil(20_000) {
            rule.waitForIdle()
            done()
        }
        rule.waitForIdle()
    }

    private fun shown(t: String) = until { rule.onAllNodesWithText(t, substring = true).fetchSemanticsNodes().isNotEmpty() }

    private fun shot(name: String) {
        Thread.sleep(1200)
        rule.waitForIdle()
        captureScreenRoboImage("build/outputs/roborazzi/needs/$name.png")
    }

    private fun open(row: String, then: String) {
        rule.onNodeWithText(row, substring = true).performClick()
        shown(then)
    }

    private fun tap(text: String) {
        Thread.sleep(700)
        rule.onNodeWithText(text).performScrollTo().performClick()
        rule.waitForIdle()
    }

    /** The seconds in which an answer can be taken back. */
    private fun holdPasses() = shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(6))

    private val FakeServer.replies get() = sent.filter { "/reply " in it }

    @Test
    fun thePageAsksWhatItsSessionsAsk() {
        show()
        shown("cart cards asks")
        shot("page")
    }

    @Test
    fun aQuestionIsAnsweredThere() {
        val server = show()
        open("1 more session waits", "cart cards asks")
        open("cart cards asks", "Card A, small price")
        until { server.filesRead.any { "a.png cards" in it } }
        rule.onNodeWithTag(WROTE).assertIsDisplayed()
        shot("ask")
        tap("Card B, big price")
        holdPasses()
        until { server.replies.isNotEmpty() }
        val sent = server.replies.single()
        assertTrue(sent, sent.startsWith("/sessions/cards/reply ") && "\"after\":{\"id\":\"m1\"" in sent && "Card B, big price" in sent)
    }

    @Test
    fun aFlagShowsWhatWasWrittenAndDone() {
        show()
        open("login mail asks", "Done")
        shown("Reply to login mail")
        shot("flag")
    }

    @Test
    fun aPlanGetsItsYes() {
        val server = show()
        open("coupons asks", "Yes, do it like this")
        shown("No, change this")
        shot("plan")
        tap("Yes, do it like this")
        holdPasses()
        until { server.replies.isNotEmpty() }
        assertTrue(server.replies.single(), "\"dialog\":\"p1\"" in server.replies.single())
    }

    @Test
    fun aDialogIsAnsweredOnItsCard() {
        val server = show()
        open("1 more session waits", "checkout asks")
        open("checkout asks", "One page")
        rule.onNodeWithTag(NEED_DIALOG).assertExists()
        shot("dialog")
        tap("One page")
        tap("Submit")
        until { server.replies.isNotEmpty() }
        val sent = server.replies.single()
        assertTrue(sent, sent.startsWith("/sessions/layout/reply ") && "\"dialog\":\"d1\"" in sent && "\"shown\"" in sent)
    }

    @Test
    fun aDialogWithPreviewsSaysWhyItIsAnsweredInTheSession() {
        val server = show(prepare = {
            peeks["layout"] = """{"question":{"tool_use_id":"d1","questions":[{"question":"Which layout do you want for the checkout?","header":"Layout","options":[{"label":"One page","preview":"[one]"},{"label":"Two steps","preview":"[two]"}]}]}}"""
        })
        open("1 more session waits", "checkout asks")
        open("checkout asks", "previews that only the session can show")
        rule.onNodeWithText("Open checkout").assertIsDisplayed()
        rule.onNodeWithTag(NEED_DIALOG).assertDoesNotExist()
        shot("shut")
        assertTrue(server.replies.isEmpty())
    }

    @Test
    fun aPermissionPromptIsAnsweredThere() {
        val build = session("build", "release build").copy(
            state = SessionState.Blocked, status = SessionStatus.Waiting, waitingFor = "permission prompt", needs = "approve Bash",
            promptHooks = listOf("p1"), alertsWith = waits(2 * minute),
        )
        val server = show(caps + Capability.PROMPT_ANSWERS, listOf(sessions.first(), build), prepare = {
            prompts["build"] = """{"id":"p1","digest":"d-p1","tool":"Bash","input":[{"name":"command","type":"string","text":"./release.sh --dry-run","length":22,"lines":1}],"cwd":"$folder","asked_at":${now - 2 * minute},"allowable":true}"""
        })
        open("release build asks", "Deny")
        until { runCatching { rule.onNodeWithText("Deny").assertIsEnabled() }.isSuccess }
        shot("prompt")
        // As on the session's own screen: a tap allows nothing, and Deny is a tap.
        rule.onNodeWithTag(PROMPT_ALLOW).performClick()
        rule.waitForIdle()
        assertTrue(server.sent.none { "/prompt " in it })
        Thread.sleep(550)
        rule.onNodeWithText("Deny").performClick()
        until { server.sent.any { it.startsWith("/sessions/build/prompt ") && "\"decision\":\"deny\"" in it } }
        // It was answered here: nothing says that somebody else settled it.
        until { rule.onAllNodesWithTag(PROMPT_ALLOW).fetchSemanticsNodes().isEmpty() }
        assertTrue(rule.onAllNodesWithText("No longer asked", substring = true).fetchSemanticsNodes().isEmpty())
    }

    @Test
    fun aHeldAnswerCanBeTakenBackOnTheList() {
        val server = show()
        open("coupons asks", "Yes, do it like this")
        tap("Yes, do it like this")
        repeat(3) {
            if (rule.onAllNodesWithTag(assistantRowTag("shop")).fetchSemanticsNodes().isEmpty()) {
                rule.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
                rule.waitForIdle()
            }
        }
        until { rule.onAllNodesWithTag(HELD_ANSWER).fetchSemanticsNodes().isNotEmpty() }
        shown("goes to coupons")
        // The held one is counted no longer.
        shown("Answer 3 questions")
        shot("held")
        rule.onNodeWithText("Undo").performClick()
        holdPasses()
        rule.waitForIdle()
        assertTrue(server.replies.isEmpty())
    }

    @Test
    fun anOfflineMachineSaysWhy() {
        show(sessions = sessions.map { if (it.sessionId == "cards") it.copy(offlineSince = now - minute) else it })
        open("cart cards asks", "mini-1 is offline")
        shot("offline")
    }

    @Test
    fun anOlderMachineKeepsTodaysLink() {
        show(caps - Capability.PEEK_WROTE)
        shown("Opens the session cart cards")
    }
}
