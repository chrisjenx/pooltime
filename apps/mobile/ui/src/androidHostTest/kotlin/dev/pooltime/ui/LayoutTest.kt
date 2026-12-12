package dev.pooltime.ui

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
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.PastedImage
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
    fun composerImageChipsScrollSideways() {
        show { Box(Modifier.width(360.dp)) { composer(images = 4) } }
        // Four chips are wider than the phone: the last one is reached by scrolling, not cut off.
        rule.onNodeWithText("Image #4").performScrollTo().assertIsDisplayed()
        val chip = rule.onNodeWithText("Image #4").getUnclippedBoundsInRoot()
        assertTrue("the chip is on screen after scrolling: $chip", chip.right <= 360.dp)
    }

    @Test
    fun longPlanScrollsInsideItsCard() {
        val plan = (1..40).joinToString("\n\n") { "Step $it of the plan" }
        show { PlanCard(ToolCall("p1", "ExitPlanMode", JsonObject(mapOf("plan" to JsonPrimitive(plan))), null), busy = false, onLink = {}, onAnswer = {}) }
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

    @Composable
    private fun composer(images: Int, modifier: Modifier = Modifier) {
        Composer(
            value = TextFieldValue(""),
            onValue = {},
            suggestions = emptyList(),
            onPick = {},
            images = (1..images).map { PastedImage(it, "png", "") },
            onRemoveImage = {},
            onAttach = {},
            busy = false,
            enabled = true,
            hint = "Message, / for commands, @ for files",
            onSend = {},
            modifier = modifier,
        )
    }
}
