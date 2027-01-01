package dev.pooltime.ui

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import androidx.activity.compose.setContent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowInfoTrackerDecorator
import androidx.window.layout.WindowLayoutInfo
import com.github.takahirom.roborazzi.captureScreenRoboImage
import dev.pooltime.core.DeepLinks
import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.screens.board.ANSWERS
import dev.pooltime.ui.screens.board.CHOICES
import dev.pooltime.ui.screens.board.HOLD_BAR
import dev.pooltime.ui.screens.board.OWN_WORDS
import dev.pooltime.ui.screens.board.PICTURE_STRIP
import dev.pooltime.ui.screens.board.PLACE
import dev.pooltime.ui.screens.board.QUESTION
import dev.pooltime.ui.screens.board.WHY
import dev.pooltime.ui.screens.board.stillBy
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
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
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TestTimeSource
import kotlin.time.TimeSource

/** Three real kinds of question on **For you**, on a phone and opened, at normal and large text. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h914dp-xxhdpi")
class QuestionLayoutTest {
    @get:Rule
    val rule = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    private val now = System.currentTimeMillis()
    private val folder = "/home/user/git/shop"
    private lateinit var koin: KoinApplication
    private lateinit var server: FakeServer
    private val clock = TestTimeSource()

    @Before
    fun setUp() {
        stillBy = clock
    }

    private fun option(n: Int, label: String, means: String = "", pick: Boolean = false) = """{"label":"$label","description":"$means","send":"Q1: $n","pick":$pick}"""
    private fun q(text: String, from: String, options: List<String>, why: String = "", more: String = "") =
        """{"id":"Q1","text":"$text","at":${now / 1000 - 1500},"own_words":"Q1: ","why":"$why","from":{"name":"$from","session":"cards"},"options":[${options.joinToString(",")}]$more}"""

    private val short = q("The new cart is on the test server and all its checks pass. Shall I put it in the shop tonight?", "Shop: cart", listOf(option(1, "Yes, tonight", pick = true), option(2, "No, wait")), "Few people buy after ten, so a mistake would hurt least then.")

    private val steps = q(
        """The parcel service changes its price list on 4 January, and the shop still has the old one. Three things have to happen:\n\n1. **Read the new list.** It comes as a table with 40 zones; I checked it against the old one, and 11 zones get dearer, by 60 cents on average.\n2. **Change the prices in the shop.** That takes a minute and can be undone.\n3. **Tell the customers** with a parcel on its way, 23 today.\n\nHow should the new prices reach the shop?""",
        "Shop: parcels and prices",
        listOf(
            option(1, "Change them on 4 January, by itself", "I prepare everything now, and at midnight the shop takes the new list. You get a message when it is done.", pick = true),
            option(2, "Change them now", "Customers pay the new price four days early. The shop earns about 40 more in that time."),
            option(3, "Keep the old prices until February", "The shop pays the difference, about 300 for the month. Nobody has to be told anything."),
            option(4, "One price for all zones", "Simpler for customers, but the far zones lose money. I would have to work out the price first."),
        ),
        "It is the only one where nobody pays too much and you have nothing to do on the day. If the list turns out wrong, the old one is back with one tap, and until then nothing in the shop changes.",
    )

    private val pictured = q(
        """The product page is drawn in five versions; each has a picture of the whole page on a small phone.\n\nIn all of them the price stands above the buttons, as you asked. They differ in where the picture goes and how much of the text shows before a tap:\n\n- in **1** and **2** the picture leads\n- in **3** and **4** the name and price do\n- **5** has no big picture at all\n\nThe reviews are below in every version. Which one shall I build?""",
        "Shop: product page",
        listOf(
            option(1, "1 · Big picture", "The picture takes half the screen, the text starts below the buttons.", pick = true),
            option(2, "2 · Picture to swipe", "As 1, with the other pictures one swipe away."),
            option(3, "3 · Name first", "Name and price on top, then the picture at half the height."),
            option(4, "4 · Side by side", "Small picture on the left, name and price beside it."),
            option(5, "5 · Text only", "The pictures open from a line under the price."),
        ),
        "Most people come from a picture they tapped, so it is what they look for first.",
        ""","pictures":[${(1..5).joinToString(",") { """{"path":"$folder/$it.png","caption":"Version $it"}""" }}],"said":[{"text":"The price has to be the first thing I see, and I never read the long text.","where":"Shop: product page"}]""",
    )

    private fun picture(i: Int): ByteArray {
        val b = Bitmap.createBitmap(540, 1080, Bitmap.Config.ARGB_8888)
        Canvas(b).run {
            fun box(l: Int, t: Int, r: Int, bt: Int, c: Long) = drawRect(l.toFloat(), t.toFloat(), r.toFloat(), bt.toFloat(), Paint().apply { color = c.toInt() })
            drawColor(0xFFF7F5F0.toInt())
            val top = listOf(40, 40, 240, 40, 2000)[i - 1]
            box(40, top, if (i == 4) 240 else 500, top + if (i == 3) 260 else if (i == 4) 220 else 480, 0xFFD08C60)
            val text = listOf(560, 560, 40, 300, 60)[i - 1]
            box(40, text, 420, text + 50, 0xFF33383F)
            box(40, text + 75, 220, text + 120, 0xFF2F7D5B)
            for (n in 0..4) box(40, 760 + n * 50, 500 - n % 2 * 90, 780 + n * 50, 0xFFB9BDC4)
        }
        return ByteArrayOutputStream().also { b.compress(Bitmap.CompressFormat.PNG, 90, it) }.toByteArray()
    }

    @After
    fun tearDown() {
        stillBy = TimeSource.Monotonic
        rule.endApp(koin)
    }

    private fun show(question: String, theme: ThemeMode = ThemeMode.Dark) {
        val shop = FleetSession(
            machine = "mini-1", sessionId = "shop", jobId = "shop", name = "shop assistant", cwd = folder, projectDir = folder,
            state = SessionState.Working, detail = "Reading the cart code", createdAt = now - 3_600_000, order = 9,
            board = BoardInfo("shop", 1, "1", "$folder/board.json", live = true),
        )
        server = FakeServer(
            Snapshot(machines = listOf(MachineInfo(name = "mini-1", online = true, capabilities = listOf("reply"))), sessions = listOf(shop, shop.copy(sessionId = "cards", jobId = "cards", name = "Shop: parcels and prices", board = null, order = 5))),
            mapOf("shop" to listOf(TranscriptEntry(1, "a1", role = "assistant", blocks = listOf(Block("text", "One thing needs you."))))),
        )
        server.files["$folder/board.json"] = """{"v":1,"title":"shop","questions":[$question]}""".encodeToByteArray()
        for (i in 1..5) server.files["$folder/$i.png"] = picture(i)
        koin = koinApplication { modules(server.modules(theme)) }
        rule.activityRule.scenario.onActivity { it.setContent { KoinIsolatedContext(koin) { PooltimeApp() } } }
        until("the list") { rule.onAllNodes(hasText("shop assistant", substring = true)).fetchSemanticsNodes().isNotEmpty() }
        DeepLinks.handle("pooltime://session/shop")
        until("the question") { rule.onAllNodes(hasText("In my own words…"), useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty() }
        Thread.sleep(300)
        rule.waitForIdle()
    }

    private fun until(what: String, done: () -> Boolean) {
        rule.waitUntil(what, 10_000) {
            rule.waitForIdle()
            done()
        }
        rule.waitForIdle()
    }

    private fun shot(name: String) = captureScreenRoboImage("build/outputs/roborazzi/question/$name.png")

    private val replies get() = server.sent.filter { "/reply " in it }
    private fun row(label: String) = rule.onNode(hasText(label) and hasAnyAncestor(hasTestTag(CHOICES)))
    private fun box(label: String) = rule.onNode(hasText(label), useUnmergedTree = true).fetchSemanticsNode()
    private fun held() = rule.onAllNodesWithTag(HOLD_BAR).fetchSemanticsNodes().isNotEmpty()

    /** Long enough after the question came, and after a choice moved. */
    private fun still() {
        Thread.sleep(600)
        clock += 1.seconds
    }

    /** All of [text] is on screen: over what stands at the bottom, and not cut. */
    private fun whole(text: String): Boolean {
        val n = box(text)
        return n.boundsInRoot.height >= n.size.height - 1 && n.boundsInRoot.bottom <= rule.onNodeWithTag(ANSWERS).fetchSemanticsNode().positionInRoot.y
    }

    private val labels = listOf("Change them on 4 January, by itself", "Change them now", "Keep the old prices until February", "One price for all zones")
    private val last = "Simpler for customers, but the far zones lose money. I would have to work out the price first."

    /** Every choice can be read to its end by scrolling, and the owner's own words are the last of them. */
    private fun allCanBeRead(labels: List<String>) {
        for (l in labels) {
            row(l).performScrollTo()
            rule.waitForIdle()
            assertTrue(l, whole(l))
        }
        rule.onNodeWithTag(OWN_WORDS).performScrollTo().assertIsDisplayed()
        assertTrue(whole("In my own words…"))
    }

    @Test
    fun shortOnAPhone() {
        show(short)
        shot("short")
        // Nothing to count, and nowhere to step to.
        rule.onNodeWithTag(PLACE).assertDoesNotExist()
        rule.onNodeWithContentDescription("Next question").assertDoesNotExist()
        listOf("Yes, tonight", "No, wait").forEach { assertTrue(it, whole(it)) }
    }

    /** The question the layout was made for: whole, with all its choices, and no scroll at all. */
    @Test
    fun stepsOnAPhone() {
        show(steps)
        shot("steps")
        assertTrue(whole("How should the new prices reach the shop?"))
        labels.forEach { assertTrue(it, whole(it)) }
        assertTrue(whole(last))
        rule.onNodeWithTag(WHY).performClick()
        rule.onNodeWithText("It is the only one", substring = true).assertIsDisplayed()
        assertTrue("the reason is no answer", !held())
        shot("steps-why")
    }

    /** The same on a small phone: one swipe at most. */
    @Test
    @Config(qualifiers = "w360dp-h740dp-xxhdpi")
    fun stepsOnASmallPhone() {
        show(steps)
        shot("steps-small")
        val range = rule.onNodeWithTag(QUESTION).fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange]
        val height = rule.onNodeWithTag(QUESTION).fetchSemanticsNode().boundsInRoot.height
        assertTrue("${range.maxValue()} in $height", range.maxValue() <= height)
        allCanBeRead(labels)
    }

    @Test
    fun picturesOnAPhone() {
        show(pictured)
        shot("pictures")
        rule.onNodeWithTag(PICTURE_STRIP).assertIsDisplayed()
        // The session's own number isn't said twice.
        rule.onNodeWithText("1 · Big picture").assertDoesNotExist()
        allCanBeRead(listOf("Big picture", "Picture to swipe", "Name first", "Side by side", "Text only"))
        shot("pictures-end")
        still()
        row("Text only").performClick()
        until("the answer") { held() }
    }

    @Test @Config(fontScale = 2f) fun shortLarge() { show(short); shot("short-fs2"); allCanBeRead(listOf("Yes, tonight", "No, wait")) }
    @Test @Config(fontScale = 2f) fun stepsLarge() { show(steps); shot("steps-fs2"); allCanBeRead(labels); shot("steps-fs2-end") }
    @Test @Config(fontScale = 2f) fun picturesLarge() { show(pictured); shot("pictures-fs2"); allCanBeRead(listOf("Big picture", "Text only")); shot("pictures-fs2-end") }

    @Test @Config(qualifiers = "w851dp-h882dp-xhdpi") fun shortOpened() { show(short); shot("short-wide") }
    @Test @Config(qualifiers = "w851dp-h882dp-xhdpi") fun stepsOpened() { show(steps); shot("steps-wide"); labels.forEach { assertTrue(it, whole(it)) } }
    @Test @Config(qualifiers = "w851dp-h882dp-xhdpi") fun picturesOpened() { show(pictured); shot("pictures-wide") }

    @Test @Config(qualifiers = "w740dp-h360dp-land-xxhdpi") fun stepsLandscape() { show(steps); shot("steps-land"); allCanBeRead(labels); shot("steps-land-end") }
    @Test @Config(qualifiers = "w740dp-h360dp-land-xxhdpi", fontScale = 2f) fun stepsLandscapeLarge() { show(steps); shot("steps-land-fs2"); row(labels[1]).performScrollTo(); rule.onNodeWithTag(OWN_WORDS).performScrollTo().assertIsDisplayed() }

    @Test @Config(fontScale = 1f) fun stepsLight() { show(steps, ThemeMode.Light); shot("steps-light") }

    @Test
    fun onlyANumberThatCountsTheChoicesIsLeftOut() {
        fun shows(label: String, number: Int) = dev.pooltime.ui.screens.board.labelOf(dev.pooltime.core.board.BoardOption(label), number)
        koin = koinApplication { }
        for (l in listOf("1 · Big picture", "1. Big picture", "1) Big picture")) org.junit.Assert.assertEquals("Big picture", shows(l, 1))
        for ((l, n) in listOf("2-3 days" to 2, "1.5x faster" to 1, "3:1 split" to 3, "4 – 6 weeks" to 4, "2 · Swipe" to 1, "1. " to 1, "10 minutes" to 1)) org.junit.Assert.assertEquals(l, shows(l, n))
    }

    @Test
    fun aTapThatLandsAsTheChoicesMovedIsNoAnswer() {
        show(pictured)
        rule.onNodeWithTag(QUESTION).performTouchInput { swipeUp() }
        rule.waitForIdle()
        row("Name first").performClick()
        rule.waitForIdle()
        assertTrue(!held())
        still()
        row("Name first").performClick()
        until("the answer") { held() }
    }

    /** At large text a choice begins on screen and ends under the edge: a tap shows the rest of it, the next one answers. */
    @Test
    @Config(fontScale = 2f)
    fun aChoiceThatWasCutIsShownBeforeItAnswers() {
        show(steps)
        val pane = rule.onNodeWithTag(QUESTION)
        // Its first line shows, its explanation doesn't.
        val edge = pane.fetchSemanticsNode().boundsInRoot.bottom
        val line = box(labels[1]).positionInRoot.y + 60f
        rule.runOnUiThread { pane.fetchSemanticsNode().config[SemanticsActions.ScrollBy].action!!(0f, line - edge) }
        rule.waitForIdle()
        still()
        val row = row(labels[1])
        assertTrue(row.fetchSemanticsNode().boundsInRoot.height > 0f)
        row.performTouchInput { click(topCenter + androidx.compose.ui.geometry.Offset(0f, 40f)) }
        rule.waitForIdle()
        assertTrue(!held())
        assertTrue(whole("Customers pay the new price four days early. The shop earns about 40 more in that time."))
        still()
        row.performClick()
        until("the answer") { held() }
    }

    @Test
    fun aTapOnAChoiceWhileTypingPutsTheKeyboardAway() {
        show(steps)
        rule.onNodeWithTag(OWN_WORDS).performClick()
        rule.onNodeWithTag(OWN_WORDS).performTextInput("Change them on 4 January, but tell the 23 customers today, before the prices are in the shop.")
        keyboard(900)
        still()
        // The field is over the keyboard, to the end of what is typed and its Send, also when that grows.
        assertTrue(whole("Change them on 4 January, but tell the 23 customers today, before the prices are in the shop."))
        rule.onNodeWithTag(OWN_WORDS).performTextInput(" And put a line about it on the front page, for a week.")
        rule.waitForIdle()
        val end = rule.onNodeWithTag(ANSWERS).fetchSemanticsNode().positionInRoot.y
        assertTrue(rule.onNodeWithTag(OWN_WORDS).fetchSemanticsNode().let { it.positionInRoot.y + it.size.height } <= end)
        assertTrue(rule.onNodeWithContentDescription("Send").fetchSemanticsNode().let { it.positionInRoot.y + it.size.height } <= end)
        shot("steps-typing")
        row(labels[3]).performClick()
        rule.waitForIdle()
        assertTrue(!held())
        rule.onNodeWithTag(OWN_WORDS).assertIsNotFocused()
        keyboard(0)
        assertTrue(whole("How should the new prices reach the shop?"))
        still()
        row(labels[3]).performClick()
        until("the answer") { held() }
        assertTrue(replies.isEmpty())
    }

    /** Half open and lying flat: the question over the fold, its choices and the owner's own words under it. */
    @Test
    @Suppress("RestrictedApi")
    fun onAFoldThatLiesFlatTheChoicesStandUnderIt() {
        val fold = object : FoldingFeature {
            override val bounds = android.graphics.Rect(0, 1200, 1233, 1200)
            override val isSeparating = true
            override val occlusionType = FoldingFeature.OcclusionType.NONE
            override val orientation = FoldingFeature.Orientation.HORIZONTAL
            override val state = FoldingFeature.State.HALF_OPENED
        }
        WindowInfoTracker.overrideDecorator(object : WindowInfoTrackerDecorator {
            override fun decorate(tracker: WindowInfoTracker) = object : WindowInfoTracker by tracker {
                private val info = kotlinx.coroutines.flow.flowOf(WindowLayoutInfo(listOf(fold)))
                override fun windowLayoutInfo(activity: android.app.Activity) = info
                override fun windowLayoutInfo(context: android.content.Context) = info
            }
        })
        try {
            show(steps)
            assertTrue(rule.onNodeWithTag(OWN_WORDS).performScrollTo().fetchSemanticsNode().boundsInRoot.top >= 1200f)
            row(labels[0]).performScrollTo()
            shot("steps-tabletop")
            assertTrue(row(labels[0]).fetchSemanticsNode().boundsInRoot.top >= 1200f)
            // The sentence that asks wasn't on screen yet: a tap shows it, the next one answers.
            row(labels[0]).performClick()
            rule.waitForIdle()
            assertTrue(!held())
            rule.onNodeWithText("How should the new prices reach the shop?").assertIsDisplayed()
            still()
            row(labels[0]).performClick()
            until("the answer") { held() }
        } finally {
            WindowInfoTracker.reset()
        }
    }

    /** The session writes other choices for the same question: a tap was meant for what stood there. */
    @Test
    fun aChoiceThatTookAnothersPlaceIsNoAnswerYet() {
        show(short)
        still()
        val yes = option(1, "Yes, tonight", pick = true)
        server.files["$folder/board.json"] = """{"v":1,"title":"shop","questions":[${short.replace(yes, option(1, "Throw it away", pick = true))}]}""".encodeToByteArray()
        val all = server.snapshot
        server.push(all.copy(sessions = all.sessions.map { s -> s.copy(board = s.board?.copy(version = "2")) }))
        until("the new choice") { rule.onAllNodes(hasText("Throw it away")).fetchSemanticsNodes().isNotEmpty() }
        row("Throw it away").performClick()
        rule.waitForIdle()
        assertTrue(!held())
        still()
        row("Throw it away").performClick()
        until("the answer") { held() }
    }

    @Test
    fun theEndOfALongQuestionStaysAfterTyping() {
        show(pictured)
        fun range() = rule.onNodeWithTag(QUESTION).fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange]
        row("Text only").performScrollTo()
        rule.runOnUiThread { rule.onNodeWithTag(QUESTION).fetchSemanticsNode().config[SemanticsActions.ScrollBy].action!!(0f, 10_000f) }
        rule.waitForIdle()
        val end = range().value()
        assertEquals(range().maxValue(), end)
        rule.onNodeWithTag(OWN_WORDS).performClick()
        rule.onNodeWithTag(OWN_WORDS).performTextInput("None")
        keyboard(900)
        assertTrue(whole("None"))
        rule.runOnUiThread { rule.activity.currentFocus?.clearFocus() }
        keyboard(0)
        assertEquals(end, range().value())
        assertTrue(whole("The pictures open from a line under the price."))
    }

    private fun keyboard(height: Int) {
        rule.activityRule.scenario.onActivity { a ->
            val ime = androidx.core.view.WindowInsetsCompat.Builder().setInsets(androidx.core.view.WindowInsetsCompat.Type.ime(), androidx.core.graphics.Insets.of(0, 0, 0, height)).setVisible(androidx.core.view.WindowInsetsCompat.Type.ime(), height > 0).build()
            androidx.core.view.ViewCompat.dispatchApplyWindowInsets(a.window.decorView, ime)
        }
        rule.waitForIdle()
    }
}
