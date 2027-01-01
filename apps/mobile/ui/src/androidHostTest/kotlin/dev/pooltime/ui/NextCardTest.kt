package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher.Companion.expectValue
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.isOn
import androidx.compose.ui.test.isSelected
import androidx.compose.ui.test.isToggleable
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import dev.pooltime.core.drafts.QuestionDraft
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.screens.transcript.AskOrReply
import dev.pooltime.ui.screens.transcript.Composer
import dev.pooltime.ui.screens.transcript.QUESTION_SUBMIT
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** One question after another in a session: the next one starts with nothing picked, however it came. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class NextCardTest {
    @get:Rule
    val rule = createComposeRule()

    private val restore = StateRestorationTester(rule)

    /** What is open when the screen is made, and then. */
    private var atFirst: ToolCall? = null
    private lateinit var open: MutableState<ToolCall?>

    /** As the session keeps them outside the card. */
    private val saved = HashMap<String, QuestionDraft>()

    private fun show(first: ToolCall?) {
        atFirst = first
        restore.setContent {
            open = remember { mutableStateOf(atFirst) }
            PooltimeTheme(ThemeMode.Light) {
                Box(Modifier.width(411.dp)) {
                    AskOrReply(
                        open.value, null, busy = false, onLink = {}, onAnswer = { _, _, _ -> },
                        savedPicks = { saved[it] }, onPicks = { saved[it.callId] = it },
                    ) { showField, top ->
                        Composer(
                            value = TextFieldValue(""), onValue = {}, suggestions = emptyList(), onPick = {},
                            onAttach = {}, busy = false, enabled = true, hint = "Message", onSend = {}, top = top, showField = showField,
                        )
                    }
                }
            }
        }
    }

    private fun comes(q: ToolCall?) = rule.runOnIdle { open.value = q }

    /** The phone is turned, and [q] is open then. */
    private fun turned(q: ToolCall?) {
        atFirst = q
        restore.emulateSavedInstanceStateRestore()
    }

    /** The app is killed in the background and opened again: the conversation, and [q] with it, loads a moment later. */
    private fun killed(q: ToolCall?) {
        turned(null)
        comes(q)
    }

    private fun nothingIsPicked() {
        rule.onAllNodes(expectValue(SemanticsProperties.Role, Role.RadioButton) and isSelected()).assertCountEquals(0)
        rule.onAllNodes(isToggleable() and isOn()).assertCountEquals(0)
        rule.onNodeWithTag("question-other").assert(expectValue(SemanticsProperties.EditableText, AnnotatedString("")))
        rule.onNodeWithTag(QUESTION_SUBMIT).assertIsNotEnabled()
    }

    private fun pick(label: String) {
        rule.onNodeWithText(label, substring = true).performScrollTo().performClick()
        rule.onNodeWithTag(QUESTION_SUBMIT).assertIsEnabled()
    }

    @Test
    fun anotherQuestionTakesItsPlace() {
        show(ask("q1"))
        pick("Yes")
        comes(ask("q2"))
        nothingIsPicked()
    }

    @Test
    fun anotherQuestionIsOpenOnceThePhoneIsTurned() {
        show(ask("q1"))
        pick("Yes")
        turned(ask("q2"))
        nothingIsPicked()
    }

    @Test
    fun anotherQuestionIsOpenAfterTheAppWasKilled() {
        show(ask("q1"))
        pick("Yes")
        killed(ask("q2"))
        nothingIsPicked()
    }

    @Test
    fun theOneThatCameLaterThanTheScreen_afterTheAppWasKilled() {
        show(null)
        comes(ask("q1"))
        pick("Yes")
        killed(ask("q2"))
        nothingIsPicked()
    }

    @Test
    fun severalChoices() {
        show(ask("q1", multi = true))
        pick("Yes")
        killed(ask("q2", multi = true))
        nothingIsPicked()
    }

    @Test
    fun ownWords() {
        show(ask("q1"))
        rule.onNodeWithTag("question-other").performScrollTo().performTextInput("Only the first")
        killed(ask("q2"))
        nothingIsPicked()
    }

    @Test
    fun severalQuestionsInOne() {
        show(ask("q1", questions = 3))
        rule.onNodeWithText("Yes", substring = true).performClick()
        rule.onNodeWithText("Next question").performClick()
        rule.onNodeWithText("Go on with q1, 2?").assertIsDisplayed()
        killed(ask("q2", questions = 3))
        // At its first, which has no answer.
        rule.onNodeWithText("Go on with q2, 1?").assertIsDisplayed()
        nothingIsPicked()
        rule.onNodeWithText("Submit (0/3)").assertIsDisplayed()
    }

    @Test
    fun theSameQuestionKeepsItsPicks() {
        show(ask("q1"))
        pick("Yes")
        killed(ask("q1"))
        rule.onNodeWithTag(QUESTION_SUBMIT).assertIsEnabled()
    }

    @Test
    fun aFoldedQuestionStaysFolded() {
        show(ask("q1"))
        rule.onNodeWithContentDescription("Hide the question").performClick()
        killed(ask("q1"))
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsDisplayed()
    }

    @Test
    fun aFoldedQuestionThatCameLateStaysFolded() {
        show(null)
        comes(ask("q1"))
        rule.onNodeWithContentDescription("Hide the question").performClick()
        killed(ask("q1"))
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsDisplayed()
    }

    @Test
    fun aFoldedQuestionThatWasAwayForAMomentStaysFolded() {
        show(ask("q1"))
        rule.onNodeWithContentDescription("Hide the question").performClick()
        comes(null)
        comes(ask("q1"))
        rule.onNodeWithTag(COMPOSER_FIELD).assertIsDisplayed()
        rule.onAllNodesWithTag(QUESTION_SUBMIT).assertCountEquals(0)
    }

    @Test
    fun anotherQuestionThanTheFoldedOneIsOpen() {
        show(ask("q1"))
        rule.onNodeWithContentDescription("Hide the question").performClick()
        killed(ask("q2"))
        rule.onAllNodesWithTag(COMPOSER_FIELD).assertCountEquals(0)
    }

    private fun ask(id: String, multi: Boolean = false, questions: Int = 1): ToolCall {
        val all = (1..questions).joinToString(",") { n -> """{"question": "Go on with $id, $n?", "multiSelect": $multi, "options": [{"label": "Yes"}, {"label": "No"}]}""" }
        return ToolCall(id, "AskUserQuestion", Json.parseToJsonElement("""{"questions": [$all]}""") as JsonObject, null)
    }
}
