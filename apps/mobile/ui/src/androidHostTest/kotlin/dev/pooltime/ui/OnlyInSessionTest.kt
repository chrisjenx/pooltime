package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Scaffold
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isSelectable
import androidx.compose.ui.test.isToggleable
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.AskedOption
import dev.pooltime.core.proto.AskedQuestion
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.OpenQuestion
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.transcript.onlyInSession
import dev.pooltime.core.transcript.questionNow
import dev.pooltime.core.transcript.takesNoText
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.screens.transcript.QUESTION_ONLY_THERE
import dev.pooltime.ui.screens.transcript.QuestionCard
import dev.pooltime.ui.screens.transcript.TranscriptList
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** A question that isn't in the session's conversation: its card, and what it says where it takes no answer from here (#560). */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class OnlyInSessionTest {
    @get:Rule
    val rule = createComposeRule()

    private val lamp = AskedQuestion(
        "The lamp page is ready. Which photo should lead it?",
        options = listOf(
            AskedOption("The brass one (Recommended)", "Shows the switch, and matches the shop's other pages"),
            AskedOption("The one on the desk", "Shows the size, but the shade is cut off at the top, so it would need another crop before it goes live"),
            AskedOption("Neither"),
        ),
    )
    private val price = AskedQuestion("Should the price be on the picture or below it?", options = listOf(AskedOption("On the picture"), AskedOption("Below it", "As on the chair page")))
    private val long = lamp.copy(question = "The lamp page is ready, and both photos are in. " + "The first shows the switch and the cable, the second the lamp on a desk with a book beside it. ".repeat(4) + "Which photo should lead it?")

    private fun session(hook: Boolean, vararg asks: AskedQuestion) =
        FleetSession(sessionId = "s1", dialogHook = if (hook) "unwritten:1" else null, question = OpenQuestion("unwritten:1", asks.toList(), 1))

    private fun show(s: FleetSession, dark: Boolean = false, fontScale: Float = 1f) {
        RuntimeEnvironment.setFontScale(fontScale)
        val items = listOf(
            Item.UserText("u1", "Make the lamp page", 0, null),
            Item.AssistantText("a1", "Both photos are cropped and uploaded. The page builds, and the links work on a phone too.", false),
        )
        val call = questionNow(s, items)!!
        rule.setContent {
            PooltimeTheme(if (dark) ThemeMode.Dark else ThemeMode.Light) {
                Scaffold(bottomBar = { QuestionCard(call, busy = false, onLink = {}, onReplyInChat = {}.takeUnless { takesNoText(call) }, onlyInSession = onlyInSession(s, call)) { _, _ -> } }) { pad ->
                    Box(Modifier.padding(pad).fillMaxSize()) { TranscriptList(TranscriptUi(items = items, rows = groupTools(items), loaded = true), {}, {}, {}, Modifier.fillMaxSize()) }
                }
            }
        }
        rule.waitForIdle()
    }

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/only-in-session/$name.png")

    private fun assertOnlyShown() {
        rule.onNodeWithTag(QUESTION_ONLY_THERE).assertIsDisplayed()
        rule.onAllNodes(hasText("Submit", substring = true) and hasClickAction()).assertCountEquals(0)
        rule.onAllNodes(hasText("brass one", substring = true) and isSelectable()).assertCountEquals(0)
        rule.onAllNodes(isToggleable()).assertCountEquals(0)
        rule.onNodeWithTag("question-other").assertDoesNotExist()
    }

    @Test
    fun severalQuestionsAreShownAndSayWhereToAnswer() {
        show(session(false, lamp, price))
        assertOnlyShown()
        shot("several")
        rule.onNodeWithText("Question 2").performClick()
        rule.onNodeWithText("price be on the picture", substring = true).assertIsDisplayed()
        shot("several-second")
    }

    @Test
    fun aLongOneInTheDark() {
        show(session(false, long, price), dark = true)
        assertOnlyShown()
        shot("several-long-dark")
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi")
    fun largeTextOnASmallPhone() {
        show(session(false, lamp, price), fontScale = 2f)
        assertOnlyShown()
        shot("several-small-fs2")
    }

    @Test
    fun oneQuestionIsAnsweredHere() {
        show(session(false, lamp))
        rule.onNodeWithTag(QUESTION_ONLY_THERE).assertDoesNotExist()
        rule.onNodeWithText("The brass one", substring = true).performClick()
        shot("one")
    }

    @Test
    fun severalWithAHookAreAnsweredHere() {
        show(session(true, lamp.copy(header = "Photo"), price.copy(header = "Price")))
        rule.onNodeWithTag(QUESTION_ONLY_THERE).assertDoesNotExist()
        shot("several-hook")
    }
}
