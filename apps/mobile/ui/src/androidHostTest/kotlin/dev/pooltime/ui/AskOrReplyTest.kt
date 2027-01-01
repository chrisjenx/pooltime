package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.isSelectable
import androidx.compose.ui.test.isSelected
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.drafts.QuestionDraft
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.screens.transcript.AskOrReply
import dev.pooltime.ui.screens.transcript.Composer
import dev.pooltime.ui.screens.transcript.QUESTION_CARD
import dev.pooltime.ui.screens.transcript.QUESTION_SUBMIT
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * An open question or plan takes the composer's place: the reply field is hidden while the card is
 * open and back when it is folded ("Reply in chat" or Hide). Screenshots go to
 * `ui/build/outputs/roborazzi/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class AskOrReplyTest {
    @get:Rule
    val rule = createComposeRule()

    private var replied = 0

    private fun show(question: ToolCall? = ask(), plan: ToolCall? = null, startFolded: Boolean = false, theme: ThemeMode = ThemeMode.Light) =
        rule.setContent {
            PooltimeTheme(theme) {
                Box(Modifier.width(411.dp)) {
                    AskOrReply(question, plan, busy = false, onLink = {}, onAnswer = { _, _, _ -> }, startFolded = startFolded, onReplyInChat = { replied++ }) { showField, top ->
                        composer(showField, top)
                    }
                }
            }
        }

    @Composable
    private fun composer(showField: Boolean, top: @Composable () -> Unit) = Composer(
        value = TextFieldValue(""), onValue = {}, suggestions = emptyList(), onPick = {},
        onAttach = {}, busy = false, enabled = true, hint = "Message", onSend = {}, top = top, showField = showField,
    )

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/$name.png")

    @Test
    fun theReplyFieldIsHiddenWhileTheQuestionIsOpen() {
        show()
        rule.onNodeWithTag(QUESTION_SUBMIT).assertIsDisplayed()
        rule.onAllNodesWithTag(COMPOSER_FIELD).assertCountEquals(0)
        rule.onNodeWithText("Reply in chat").assertIsDisplayed().performClick()
        // Folded to one line, the field back and focused for typing.
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsDisplayed()
        rule.onAllNodesWithTag(QUESTION_SUBMIT).assertCountEquals(0)
        rule.onNodeWithText("Claude is asking").assertIsDisplayed()
        rule.waitForIdle()
        assertEquals("reply in chat ran once the field was back", 1, replied)
        // Opening the card again hides the field again.
        rule.onNodeWithText("Show").performClick()
        rule.onAllNodesWithTag(COMPOSER_FIELD).assertCountEquals(0)
        rule.onNodeWithTag(QUESTION_SUBMIT).assertIsDisplayed()
        rule.onNodeWithContentDescription("Hide the question").performClick()
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsDisplayed()
    }

    @Test
    fun aQuestionThatArrivesWhileTypingStartsFolded() {
        show(startFolded = true)
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsDisplayed()
        rule.onAllNodesWithTag(QUESTION_SUBMIT).assertCountEquals(0)
    }

    @Test
    fun theReplyFieldIsHiddenWhileThePlanIsOpen() {
        val plan = ToolCall("p1", "ExitPlanMode", JsonObject(mapOf("plan" to JsonPrimitive("1. Do it\n2. Test it"))), null)
        show(question = null, plan = plan)
        rule.onNodeWithText("Approve").assertIsDisplayed()
        rule.onAllNodesWithTag(COMPOSER_FIELD).assertCountEquals(0)
        rule.onNodeWithContentDescription("Hide the plan").performClick()
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsDisplayed()
        rule.onNodeWithText("Plan ready").assertIsDisplayed()
    }

    @Test
    fun picksComeBackAfterSwitchingSessions() {
        // Kept outside the card, as the session's ViewModel keeps them (QuestionDraft).
        val saved = HashMap<String, QuestionDraft>()
        var session by mutableStateOf("s1")
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                Box(Modifier.width(411.dp)) {
                    // Another session's screen replaces this one, as opening it from the list does.
                    if (session == "s1") {
                        AskOrReply(
                            ask(), null, busy = false, onLink = {}, onAnswer = { _, _, _ -> },
                            savedPicks = { saved[it] }, onPicks = { saved[it.callId] = it },
                        ) { showField, top -> composer(showField, top) }
                    } else {
                        AskOrReply(null, null, busy = false, onLink = {}, onAnswer = { _, _, _ -> }) { showField, top -> composer(showField, top) }
                    }
                }
            }
        }
        rule.onNodeWithTag("question-other").performScrollTo().performTextInput("Skip it for now")
        rule.runOnIdle { session = "s2" }
        rule.onAllNodesWithTag(QUESTION_CARD).assertCountEquals(0)
        rule.runOnIdle { session = "s1" }
        // Back on the first session: Other is still chosen, with its text, and Submit is ready.
        rule.onNodeWithTag("question-other").assertTextEquals("Skip it for now")
        rule.onAllNodes(isSelectable() and isSelected()).assertCountEquals(1)
        rule.onNodeWithTag(QUESTION_SUBMIT).assertIsEnabled()
    }

    @Test
    fun withNothingOpenTheComposerShows() {
        show(question = null)
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsDisplayed()
        rule.onAllNodesWithTag(QUESTION_CARD).assertCountEquals(0)
    }

    @Test
    fun choiceRowsAreCompactButStillTouchTargets() {
        show()
        val rows = rule.onAllNodes(isSelectable()).fetchSemanticsNodes()
        // The short option ("Leave it", one line, no description) is one touch target high.
        val short = rows.map { with(rule.density) { it.boundsInRoot.height.toDp() } }.min()
        assertTrue("a one-line choice is 44 to 52 dp: $short", short in 44.dp..52.dp)
    }

    @Test
    fun aLongDescriptionShowsTwoLinesUntilExpandedOrPicked() {
        show()
        // The shown part: the text's bounds clipped by its two-line box.
        fun shown() = rule.onNodeWithText(LONG, substring = true, useUnmergedTree = true).fetchSemanticsNode().boundsInRoot.height
        val clamped = shown()
        rule.onNodeWithContentDescription("Show the whole description").performScrollTo().performClick()
        val open = shown()
        assertTrue("the description was cut ($clamped) and opens ($open)", clamped < open)
        // Picking the option shows all of it too; the expand button is not needed then.
        rule.onNodeWithContentDescription("Show less").performClick()
        rule.onNodeWithText("Warm it after the first render", substring = true).performClick()
        assertTrue("a picked option shows its whole description", shown() > clamped)
    }

    @Test
    fun screenshots() {
        // Light and dark, a question with long options: see build/outputs/roborazzi/.
        show()
        shot("ask-or-reply-light")
    }

    @Test
    fun screenshotDark() {
        show(theme = ThemeMode.Dark)
        shot("ask-or-reply-dark")
    }

    private fun ask(): ToolCall {
        val q = """{"questions": [{"question": "How should the cache warm up?", "header": "Cache", "multiSelect": false,
            "options": [{"label": "Warm it after the first render (Recommended)", "description": "$LONG"},
                        {"label": "Only the first screen's routes", "description": "About half the gain"},
                        {"label": "Leave it"}]}]}"""
        return ToolCall("q1", "AskUserQuestion", Json.parseToJsonElement(q) as JsonObject, null)
    }

    private companion object {
        const val LONG = "The first screen shows at once and the rest of the cache warms in the background, " +
            "so a cold start feels instant; the routes, images and translations load while the user reads " +
            "the first screen, and nothing changes for a warm start."
    }
}
