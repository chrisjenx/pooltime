package dev.pooltime.ui

import androidx.compose.runtime.setValue
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import dev.pooltime.ui.screens.transcript.CUT_PLAN
import dev.pooltime.ui.screens.percent
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Scaffold
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.isOn
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.isSelectable
import androidx.compose.ui.test.isSelected
import androidx.compose.ui.test.isToggleable
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import dev.pooltime.ui.components.CODE_TEXT
import dev.pooltime.ui.components.COMPOSER_ACTIONS
import dev.pooltime.ui.components.COMPOSER_FIELD
import dev.pooltime.ui.screens.transcript.ChoiceChips
import dev.pooltime.ui.screens.transcript.QuestionCard
import kotlinx.serialization.json.Json
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.drafts.AttachmentState
import dev.pooltime.core.drafts.AttachmentUi
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.components.BarTitle
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.screens.transcript.Composer
import dev.pooltime.ui.screens.transcript.PlanCard
import dev.pooltime.ui.screens.transcript.TranscriptList
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.text.TextLayoutResult
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * Content that must not clip: a compact phone (360 × 640 dp) at font scale 2.0, the worst case the
 * app supports on Android. Each test also captures a screenshot when run with
 * `-Proborazzi.test.record=true` (to `ui/build/outputs/roborazzi/`).
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
class LayoutTest {
    @get:Rule
    val rule = createComposeRule()

    private fun show(content: @Composable () -> Unit) = rule.setContent { PooltimeTheme(ThemeMode.Light) { content() } }

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/$name.png")

    @Test
    fun topBarKeepsTitleAndSubtitleOnOneLineEach() {
        show {
            TopAppBar(
                title = { BarTitle("Sessions", "Live · 2/2 machines") },
                actions = {
                    IconButton(onClick = {}) { Icon(Icons.Default.Search, "Search") }
                    IconButton(onClick = {}) { Icon(Icons.Default.Settings, "Settings") }
                },
                expandedHeight = barHeight(),
                windowInsets = WindowInsets(0, 0, 0, 0),
                modifier = Modifier.testTag("bar"),
            )
        }
        val bar = rule.onNodeWithTag("bar").getUnclippedBoundsInRoot()
        val title = rule.onNodeWithText("Sessions").getUnclippedBoundsInRoot()
        val sub = rule.onNodeWithText("Live · 2/2 machines").getUnclippedBoundsInRoot()
        // A wrapped subtitle pushed the bar's content into the list below it.
        assertEquals("subtitle lines", 1, lineCount("Live · 2/2 machines"))
        assertTrue("title starts inside the bar with a margin: $title in $bar", title.top - bar.top >= 4.dp)
        assertTrue("subtitle ends inside the bar with a margin: $sub in $bar", bar.bottom - sub.bottom >= 4.dp)
        shot("top-bar-fs2")
    }

    private fun lineCount(text: String): Int {
        val layouts = mutableListOf<TextLayoutResult>()
        rule.onNodeWithText(text).fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(layouts)
        return layouts.first().lineCount
    }

    @Test
    fun lastTranscriptRowIsAboveTheComposer() {
        val items = (1..30).map { Item.AssistantText("a$it", "Message $it: a reply long enough to wrap onto more lines at this font size", false) }
        val ui = TranscriptUi(items = items, rows = groupTools(items), loaded = true)
        show {
            Scaffold(bottomBar = { composer(images = 4, Modifier.testTag("composer")) }) { pad ->
                TranscriptList(ui, {}, {}, {}, Modifier.padding(pad).fillMaxSize())
            }
        }
        rule.waitForIdle()
        val last = rule.onNodeWithText("Message 30", substring = true).assertIsDisplayed().getUnclippedBoundsInRoot()
        val composer = rule.onNodeWithTag("composer").getUnclippedBoundsInRoot()
        assertTrue("last row $last ends above the composer $composer", last.bottom <= composer.top)
        shot("transcript-composer-fs2")
    }

    @Test
    fun composerImageTagsWrapInsideTheField() {
        show { Box(Modifier.width(360.dp)) { composer(images = 4, Modifier.testTag("composer")) } }
        // Four tags are wider than the phone: they wrap onto more lines of the field, not off its edge.
        val field = rule.onNodeWithTag(COMPOSER_FIELD).getUnclippedBoundsInRoot()
        assertTrue("the field stays on screen: $field", field.right <= 360.dp)
        val layouts = mutableListOf<TextLayoutResult>()
        rule.onNodeWithTag(COMPOSER_FIELD).fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(layouts)
        assertTrue("the tags wrap", layouts.first().lineCount > 1)
    }

    @Test
    fun longPlanScrollsInsideItsCard() {
        val plan = (1..40).joinToString("\n\n") { "Step $it of the plan" }
        show { PlanCard(ToolCall("p1", "ExitPlanMode", JsonObject(mapOf("plan" to JsonPrimitive(plan))), null), busy = false, onLink = {}, onAnswer = { _, _ -> }) }
        rule.onNodeWithText("Approve").assertIsDisplayed()
        rule.onNodeWithText("Step 40 of the plan").performScrollTo().assertIsDisplayed()
        shot("plan-card-fs2")
    }

    @Test
    fun wideTableKeepsReadableColumnsAndScrolls() {
        val cols = 8
        val table = buildString {
            append("| " + (1..cols).joinToString(" | ") { "Heading $it" } + " |\n")
            append("|" + "---|".repeat(cols) + "\n")
            append("| " + (1..cols).joinToString(" | ") { "value $it" } + " |\n")
        }
        show { Box(Modifier.width(360.dp)) { MarkdownText(table, {}) } }
        val first = rule.onNodeWithText("Heading 1").getUnclippedBoundsInRoot()
        assertTrue("a column keeps a readable width: $first", (first.right - first.left) >= 72.dp)
        rule.onNodeWithText("value $cols").performScrollTo().assertIsDisplayed()
        shot("table-fs2")
    }


    @Test
    fun composerFieldTakesTheWidthAndButtonsSitUnderIt() {
        show { Box(Modifier.width(360.dp)) { composer(images = 0, Modifier.testTag("composer"), text = "Hello") } }
        val field = rule.onNodeWithTag(COMPOSER_FIELD).getUnclippedBoundsInRoot()
        val actions = rule.onNodeWithTag(COMPOSER_ACTIONS).getUnclippedBoundsInRoot()
        val send = rule.onNodeWithContentDescription("Send").getUnclippedBoundsInRoot()
        val attach = rule.onNodeWithContentDescription("Attach a photo").getUnclippedBoundsInRoot()
        // The field spans the composer (its text inset 16 dp a side), with no box or button beside it.
        assertTrue("field is full width: $field", field.left <= 16.dp && field.right >= 344.dp)
        assertTrue("buttons are under the field: $actions vs $field", actions.top >= field.bottom - 1.dp)
        assertTrue("attach on the left, send on the right: $attach $send", attach.left < 60.dp && send.right >= 300.dp)
        // A slim row: no taller than a touch target.
        assertTrue("action row is slim: $actions", actions.bottom - actions.top <= 52.dp)
        shot("composer-fs2")
    }

    @Test
    fun composerFieldGrowsWithItsTextToTheCap() {
        show { Box(Modifier.width(360.dp)) { composer(images = 0, text = (1..40).joinToString("\n") { "line $it" }) } }
        val field = rule.onNodeWithTag(COMPOSER_FIELD).getUnclippedBoundsInRoot()
        // 40 % of a 640 dp window, then it scrolls; and the expand button shows.
        assertTrue("field grew but stopped at the cap: $field", field.bottom - field.top in 150.dp..260.dp)
        rule.onNodeWithContentDescription("Expand the editor").assertIsDisplayed()
    }

    @Test
    fun singleQuestionIsARadioGroupWithOtherAndSubmit() {
        var sent: String? = null
        show { QuestionCard(askCall(multiQuestion = false), busy = false, onLink = {}) { it, _ -> sent = it } }
        rule.onNodeWithText("Submit").assertIsNotEnabled()
        rule.onNodeWithText("Files").performScrollTo().performClick()
        rule.onNodeWithText("Memory").performScrollTo().performClick()
        rule.onAllNodes(isSelectable() and isSelected()).assertCountEquals(1)
        rule.onNodeWithText("Submit").assertIsEnabled().performClick()
        assertEquals("Memory", sent)
        shot("question-single-fs2")
    }

    @Test
    fun severalQuestionsGoOneAtATimeAndSubmitAll() {
        var sent: String? = null
        show { QuestionCard(askCall(multiQuestion = true), busy = false, onLink = {}) { it, _ -> sent = it } }
        rule.onNodeWithText("SQLite (Recommended)").performScrollTo().performClick()
        rule.onNodeWithText("Submit (1/2)").assertIsNotEnabled()
        rule.onNodeWithText("Next question").performClick()
        // The second question is a multi-select: checkboxes, several at once, and "Other".
        rule.onNodeWithText("Android").performScrollTo().performClick()
        rule.onNodeWithText("iOS").performScrollTo().performClick()
        rule.onAllNodes(isToggleable() and isOn()).assertCountEquals(2)
        rule.onNodeWithTag("question-other").performScrollTo().performTextInput("Desktop")
        rule.onNodeWithText("Submit").assertIsEnabled().performClick()
        assertEquals("Store: SQLite (Recommended)\nPlatforms: Android, iOS, Desktop", sent)
        shot("question-multi-fs2")
    }

    @Test
    fun questionPicksSurviveRecreation() {
        val restore = StateRestorationTester(rule)
        restore.setContent { PooltimeTheme(ThemeMode.Light) { QuestionCard(askCall(multiQuestion = false), busy = false, onLink = {}) { _, _ -> } } }
        rule.onNodeWithText("Files").performScrollTo().performClick()
        restore.emulateSavedInstanceStateRestore()
        rule.onAllNodes(isSelectable() and isSelected()).assertCountEquals(1)
        rule.onNodeWithText("Submit").assertIsEnabled()
    }

    @Test
    fun choiceChipsFillTheReply() {
        var picked: String? = null
        show { ChoiceChips(listOf("Warm it at boot", "Lazy load per screen", "Leave it"), enabled = true) { picked = it } }
        rule.onNodeWithText("Leave it").performScrollTo().performClick()
        assertEquals("Leave it", picked)
    }

    @Test
    fun longCodeLinesDoNotWrapAndScrollSideways() {
        val long = "val answer = listOf(" + (1..30).joinToString(", ") { "\"item$it\"" } + ")"
        show { Box(Modifier.width(360.dp)) { MarkdownText("Before\n\n```kotlin\n$long\nshort()\n```\n\nAfter", {}) } }
        val layouts = mutableListOf<TextLayoutResult>()
        rule.onNodeWithTag(CODE_TEXT).fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(layouts)
        // Two source lines, two laid-out lines: the long one is kept whole, wider than the block.
        assertEquals("code lines", 2, layouts.first().lineCount)
        assertTrue("the long line is wider than the screen", layouts.first().size.width > with(rule.density) { 360.dp.roundToPx() })
        rule.onNodeWithTag(CODE_TEXT).assert(hasScrollAction())
        shot("code-long-line-fs2")
    }

    private fun askCall(multiQuestion: Boolean): ToolCall {
        val store = """{"question": "Which store should drafts use?", "header": "Store", "multiSelect": false,
            "options": [{"label": "SQLite (Recommended)", "description": "Already in the app"},
                        {"label": "Files", "description": "One per draft"}, {"label": "Memory", "description": "Lost on restart"}]}"""
        val platforms = """{"question": "Which platforms first?", "header": "Platforms", "multiSelect": true,
            "options": [{"label": "Android"}, {"label": "iOS"}]}"""
        val qs = if (multiQuestion) "[$store, $platforms]" else "[$store]"
        return ToolCall("q1", "AskUserQuestion", Json.parseToJsonElement("""{"questions": $qs}""") as JsonObject, null)
    }

    @Composable
    private fun composer(images: Int, modifier: Modifier = Modifier, text: String = "") {
        Composer(
            value = TextFieldValue(text + (1..images).joinToString("") { "[Image #$it] " }),
            onValue = {},
            suggestions = emptyList(),
            onPick = {},
            attachments = (1..images).map { AttachmentUi(it, "[Image #$it]", "Image #$it", image = true, state = AttachmentState.Ready, data = "") },
            onAttach = {},
            busy = false,
            enabled = true,
            hint = "Message, / for commands, @ for files",
            onSend = {},
            modifier = modifier,
        )
    }

    /** A plan comes cut at 8 KB; approving it without knowing that is no fair question. */
    @Test
    fun aCutPlanSaysSo() {
        val long = (1..40).joinToString("\n\n") { "Step $it of the plan" }
        var cut by mutableStateOf(true)
        show { PlanCard(ToolCall("p1", "ExitPlanMode", JsonObject(mapOf("plan" to JsonPrimitive(long))), null, truncated = cut), busy = false, onLink = {}, onAnswer = { _, _ -> }) }
        // Before anything is scrolled.
        rule.onNodeWithText(CUT_PLAN).assertIsDisplayed()
        rule.onNodeWithText("Approve").assertIsDisplayed()
        cut = false
        rule.onNodeWithText(CUT_PLAN).assertDoesNotExist()
    }

    @Test
    fun percentAreNotOneTooFew() {
        assertEquals(listOf(0, 28, 29, 57, 99, 100), listOf(0.0, 0.289, 0.29, 0.57, 0.999, 1.0).map(::percent))
    }
}
