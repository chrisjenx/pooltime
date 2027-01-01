package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.click
import androidx.compose.ui.test.filter
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onAllNodesWithContentDescription
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.unit.dp
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.proto.Compaction
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.HeldBy
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.KeptUi
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.components.CODE_TEXT
import dev.pooltime.ui.components.FILE_LINK
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.screens.transcript.ItemRow
import dev.pooltime.ui.screens.transcript.LocalTranscriptLive
import dev.pooltime.ui.screens.transcript.QUESTION_SUBMIT
import dev.pooltime.ui.screens.transcript.QuestionCard
import dev.pooltime.ui.screens.transcript.Subagents
import dev.pooltime.ui.screens.transcript.TranscriptList
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * The question card's markdown and links, the work-item rows (background work linked to its
 * notification, never a "you said" bubble), harness notices and the "working…" row. Synthetic data.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class TranscriptRowsTest {
    @get:Rule
    val rule = createComposeRule()

    private fun show(content: @Composable () -> Unit) = rule.setContent { PooltimeTheme(ThemeMode.Light) { content() } }

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/$name.png")

    private val question = """{"questions": [{"question": "Which redirect should win when both `next` and a saved path are set? See **docs/auth.md**.",
        "header": "Redirect", "multiSelect": false,
        "options": [{"label": "The `next` parameter (Recommended)", "description": "Keeps deep links; spec in [the notes](docs/redirects.md)"},
                    {"label": "The saved return path", "description": "What `/Users/me/src/app/login.ts` does today"}]}]}"""

    private fun askCall() = ToolCall("q1", "AskUserQuestion", Json.parseToJsonElement(question) as JsonObject, null)

    @Test
    fun theQuestionIsMarkdownWithTappableFileLinksAndASubmitInView() {
        val opened = ArrayList<String>()
        var sent: String? = null
        show { Box(Modifier.width(411.dp)) { QuestionCard(askCall(), busy = false, onLink = { opened += it }) { it, _ -> sent = it } } }
        // Inline code shows without its backticks.
        rule.onAllNodesWithText("`next`", substring = true).assertCountEquals(0)
        // Links in the descriptions open through the file opener.
        rule.onNodeWithText("Keeps deep links; spec in the notes", substring = true, useUnmergedTree = true).performScrollTo().clickOnText("the notes")
        assertEquals(listOf(FILE_LINK + "docs/redirects.md"), opened)
        // Rows are big enough to hit, and Submit is on screen without scrolling the card.
        rule.onNodeWithText("The saved return path", useUnmergedTree = true).performScrollTo().performClick()
        rule.onNodeWithTag(QUESTION_SUBMIT).assertIsDisplayed().assertIsEnabled().performClick()
        assertEquals("The saved return path", sent)
        shot("question-markdown")
    }

    private var n = 0
    private fun at(sec: Int) = "2026-12-13T10:00:${sec.toString().padStart(2, '0')}.000Z"
    private fun entry(role: String, sec: Int, vararg blocks: Block) = TranscriptEntry(offset = (n++).toLong(), uuid = "u$n", at = at(sec), role = role, blocks = blocks.toList())
    private fun text(t: String) = Block(type = Block.TEXT, text = t)

    private val entries by lazy {
        listOf(
            entry("user", 0, text("Build it")),
            entry("assistant", 1, Block(type = Block.TOOL_USE, id = "toolu_1", name = "Bash", input = buildJsonObject { put("command", "make app"); put("run_in_background", true); put("description", "Build the app") })),
            entry("user", 2, Block(type = Block.TOOL_RESULT, toolUseId = "toolu_1", text = "Command running in background with ID: bk7x2m9q1. Output is being written to: /tmp/claude-1000/tasks/bk7x2m9q1.output")),
            entry("user", 3, text("<system-reminder>The user switched models.</system-reminder>")),
            entry("user", 4, text("<command-name>/review</command-name>\n<command-message>review</command-message>\n<command-args>src/auth</command-args>")),
            entry("user", 30, text("<task-notification>\n<task-id>bk7x2m9q1</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n<status>completed</status>\n<summary>Background command \"Build the app\" completed (exit code 0)</summary>\n</task-notification>")),
            entry("user", 31, text("[Request interrupted by user]")),
        )
    }

    @Test
    fun harnessMessagesAreNeverUserBubblesAndBackgroundWorkShowsItsEnd() {
        val items = buildItems(entries)
        show {
            Box(Modifier.width(411.dp)) {
                CompositionLocalProvider(LocalTranscriptLive provides true) {
                    androidx.compose.foundation.layout.Column { for (i in items) ItemRow(i, LinkHandler { }, Subagents {}) }
                }
            }
        }
        rule.onAllNodesWithText("task-notification", substring = true).assertCountEquals(0)
        rule.onAllNodesWithText("system-reminder>", substring = true).assertCountEquals(0)
        rule.onNodeWithText("Build it").assertIsDisplayed()
        // The background shell: its kind, its description and how long it ran until its notification.
        rule.onNodeWithContentDescription("Background shell").assertIsDisplayed()
        rule.onNodeWithText("29s").assertIsDisplayed()
        rule.onNodeWithText("/review src/auth").assertIsDisplayed()
        rule.onNodeWithText("system reminder ▸").assertIsDisplayed()
        rule.onNodeWithText("Interrupted").assertIsDisplayed()
        // Expanded: what the work reported.
        rule.onNodeWithText("Build the app").performClick()
        rule.onNodeWithText("Finished").assertIsDisplayed()
        shot("work-items")
    }

    @Test
    fun aRunningCallSpinsAndTheTranscriptSaysItIsWorking() {
        val items = buildItems(entries.take(3))
        val ui = TranscriptUi(items = items, rows = groupTools(items), loaded = true, working = true, live = true)
        show { Box(Modifier.fillMaxSize()) { TranscriptList(ui, LinkHandler { }, {}, {}, Modifier.fillMaxSize()) } }
        rule.onNodeWithContentDescription("running").assertIsDisplayed()
        rule.onNodeWithContentDescription("Claude is working").assertExists()
        shot("working")
    }

    @Test
    fun aStoppedSessionShowsNoSpinnerOrWorkingRow() {
        val items = buildItems(entries.take(3))
        val ui = TranscriptUi(items = items, rows = groupTools(items), loaded = true, working = false, live = false)
        show { Box(Modifier.fillMaxSize()) { TranscriptList(ui, LinkHandler { }, {}, {}, Modifier.fillMaxSize()) } }
        rule.onAllNodesWithContentDescription("running").assertCountEquals(0)
        rule.onAllNodesWithContentDescription("Claude is working").assertCountEquals(0)
    }

    @Test
    fun pathsInToolOutputAreLinks() {
        val opened = ArrayList<String>()
        val items = buildItems(
            listOf(
                entry("assistant", 0, Block(type = Block.TOOL_USE, id = "t1", name = "Bash", input = buildJsonObject { put("command", "ls docs/design") })),
                entry("user", 1, Block(type = Block.TOOL_RESULT, toolUseId = "t1", text = "Wrote docs/design/mock.html and /tmp/out/report.png")),
            ),
        )
        show { Box(Modifier.width(411.dp)) { ItemRow(items.single(), LinkHandler { opened += it }, Subagents {}) } }
        rule.onNodeWithText("ls docs/design", substring = true).performClick()
        rule.onAllNodesWithTag(CODE_TEXT, useUnmergedTree = true).filter(hasText("Wrote", substring = true)).onFirst()
            .clickOnText("docs/design/mock.html")
        assertEquals(listOf(FILE_LINK + "docs/design/mock.html"), opened)
    }

    @Test
    fun aCompactionIsOneCollapsedRowThatOpensToItsSummary() {
        val items = buildItems(
            listOf(
                entry("assistant", 0, text("Renamed the tab.")),
                TranscriptEntry(offset = 900, uuid = "c1", role = "system", compact = Compaction("auto", 168_000, 12_400)),
                TranscriptEntry(offset = 901, uuid = "c2", role = "user", compactSummary = true, blocks = listOf(text("This session is being continued from a previous conversation.\n\n## Summary\n\n1. **Request**: tidy the settings screen."))),
                entry("assistant", 5, text("Carrying on with the tests.")),
            ),
        )
        val ui = TranscriptUi(items = items, rows = groupTools(items), loaded = true)
        show { Box(Modifier.fillMaxSize()) { TranscriptList(ui, LinkHandler { }, {}, {}, Modifier.fillMaxSize()) } }
        rule.onNodeWithText("Conversation compacted").assertIsDisplayed()
        rule.onNodeWithText("auto · 168k → 12.4k").assertIsDisplayed()
        // Collapsed: the summary is not on screen, and never as the user's bubble.
        rule.onAllNodesWithText("being continued", substring = true).assertCountEquals(0)
        shot("compact-collapsed")
        rule.onNodeWithText("Conversation compacted").performClick()
        rule.onNodeWithText("Summary").assertIsDisplayed()
        rule.onNodeWithText("168k tokens before, 12.4k after").assertIsDisplayed()
        rule.onNodeWithText("being continued", substring = true).assertIsDisplayed()
        shot("compact-open")
    }

    @Test
    fun queuedMessagesAndKeptOnesSayWhereTheyAre() {
        val items = buildItems(
            listOf(
                entry("user", 0, text("Tidy up the settings screen")),
                entry("assistant", 1, Block(type = Block.TOOL_USE, id = "t1", name = "Bash", input = buildJsonObject { put("command", "npm test"); put("description", "Run the tests") })),
                entry("user", 2, Block(type = Block.TOOL_RESULT, toolUseId = "t1", text = "12 passed")),
                TranscriptEntry(offset = 50, uuid = "q1", at = at(3), role = "user", origin = "human", queued = true, blocks = listOf(text("Also rename the tab to Preferences"))),
                entry("assistant", 4, text("Renaming it too.")),
            ),
        ) + Item.UserText("pending:1", "And bump the version", 0, null, pending = true, kept = KeptUi("1", Delivery.Held(HeldBy.Work)))
        val ui = TranscriptUi(items = items, rows = groupTools(items), loaded = true, working = true, live = true)
        show { Box(Modifier.fillMaxSize()) { TranscriptList(ui, LinkHandler { }, {}, {}, Modifier.fillMaxSize()) } }
        rule.onNodeWithText("Also rename the tab to Preferences").assertIsDisplayed()
        rule.onNodeWithText("queued").assertIsDisplayed()
        rule.onNodeWithText("And bump the version").assertIsDisplayed()
        rule.onNodeWithText("Sent · Claude reads it at its next step").assertIsDisplayed()
        // Only the one handed over mid-turn is marked so.
        rule.onAllNodesWithText("queued", substring = true).assertCountEquals(1)
        shot("queued")
    }

    /** Taps the middle of [sub] in this text node (a link span inside it). */
    private fun SemanticsNodeInteraction.clickOnText(sub: String) {
        fun layout() = mutableListOf<TextLayoutResult>().also { fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(it) }.first()
        val shown = layout().layoutInput.text.text
        val at = shown.indexOf(sub)
        assertTrue("'$sub' in $shown", at >= 0)
        // A code block shows its text at once, and gets its links from another thread.
        rule.waitUntil("a link on '$sub'", 10_000) { layout().layoutInput.text.hasLinkAnnotations(at, at + sub.length) }
        val layout = layout()
        val box = layout.getBoundingBox(at + sub.length / 2)
        performTouchInput { click(box.center) }
        rule.waitForIdle()
    }
}
