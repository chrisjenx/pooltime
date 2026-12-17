package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.dp
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.backgroundWork
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.screens.transcript.BACKGROUND_BAR
import dev.pooltime.ui.screens.transcript.BACKGROUND_ITEM
import dev.pooltime.ui.screens.transcript.BackgroundBar
import dev.pooltime.ui.screens.transcript.BackgroundSheetContent
import dev.pooltime.ui.screens.transcript.ItemRow
import dev.pooltime.ui.screens.transcript.LocalTranscriptLive
import dev.pooltime.ui.screens.transcript.Subagents
import dev.pooltime.ui.theme.PooltimeTheme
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

/** The "Background · N running" row, its sheet, and task notifications as compact rows. Synthetic data. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class BackgroundWorkTest {
    @get:Rule
    val rule = createComposeRule()

    private fun show(content: @Composable () -> Unit) = rule.setContent { PooltimeTheme(ThemeMode.Light) { content() } }

    private var n = 0
    private fun at(sec: Int) = "2026-12-13T10:00:${sec.toString().padStart(2, '0')}.000Z"
    private fun entry(role: String, sec: Int, vararg blocks: Block, origin: String? = null) =
        TranscriptEntry(offset = (n++).toLong(), uuid = "u$n", at = at(sec), role = role, blocks = blocks.toList(), origin = origin)
    private fun use(id: String, name: String, vararg kv: Pair<String, Any>) = Block(
        type = Block.TOOL_USE, id = id, name = name,
        input = buildJsonObject {
            for ((k, v) in kv) when (v) {
                is Boolean -> put(k, v)
                else -> put(k, v.toString())
            }
        },
    )
    private fun result(id: String, t: String) = Block(type = Block.TOOL_RESULT, toolUseId = id, text = t)

    private val mcpNotice = "<task-notification>\n<task-id>kmcp00001</task-id>\n<status>completed</status>\n" +
        "<summary>MCP task kmcp00001 (builder/gradle) completed.</summary>\n" +
        "<result>{\"duration_s\":12,\"exit_code\":0,\"log_path\":\"/Users/me/src/app/build/run-1.log\",\"status\":\"passed\",\"tail\":[\"> Task :app:test\",\"BUILD SUCCESSFUL in 12s\"]}</result>\n" +
        "</task-notification>"

    private val entries = listOf(
        entry("assistant", 0, use("t_sh", "Bash", "command" to "make test", "description" to "Run the tests", "run_in_background" to true)),
        entry("user", 1, result("t_sh", "Command running in background with ID: bsh0001. Output is being written to: /tmp/claude-1000/tasks/bsh0001.output")),
        entry("assistant", 2, use("t_ag", "Agent", "description" to "Review the diff", "prompt" to "Review it", "run_in_background" to true)),
        entry("user", 3, Block(type = Block.TOOL_RESULT, toolUseId = "t_ag", text = "Async agent launched successfully.\nagentId: a1b2c3d4e5f6", agentId = "a1b2c3d4e5f6")),
        entry(
            "user", 20,
            Block(type = Block.TEXT, text = "<task-notification>\n<task-id>a1b2c3d4e5f6</task-id>\n<status>completed</status>\n<summary>Agent \"Review the diff\" completed</summary>\n<result>Two nits.</result>\n</task-notification>"),
            origin = "task-notification",
        ),
        // Its start is on an older page: the report stands alone.
        entry("user", 25, Block(type = Block.TEXT, text = mcpNotice), origin = "task-notification"),
    )

    @Test
    fun theBarCountsRunningWorkAndOpensTheList() {
        val work = backgroundWork(buildItems(entries))
        var opened = 0
        show { Column(Modifier.width(411.dp)) { BackgroundBar(work, live = true) { opened++ } } }
        rule.onNodeWithText("Background · 1 running · 2 done").assertIsDisplayed()
        rule.onNodeWithTag(BACKGROUND_BAR).performClick()
        assertEquals(1, opened)
    }

    @Test
    fun noBarWhenNothingRunsOrTheSessionStopped() {
        val finished = backgroundWork(buildItems(entries.drop(2)))
        val stopped = backgroundWork(buildItems(entries))
        show {
            Column(Modifier.width(411.dp)) {
                BackgroundBar(finished, live = true) {}
                BackgroundBar(stopped, live = false) {}
            }
        }
        rule.onAllNodesWithTag(BACKGROUND_BAR).assertCountEquals(0)
    }

    @Test
    fun theSheetListsEachPieceOfWorkWithItsKindStateAndReport() {
        val work = backgroundWork(buildItems(entries))
        show { Box(Modifier.width(411.dp)) { BackgroundSheetContent(work, live = true, onLink = LinkHandler { }) } }
        rule.onAllNodesWithTag(BACKGROUND_ITEM).assertCountEquals(3)
        rule.onNodeWithText("Run the tests").assertIsDisplayed()
        rule.onNodeWithText("Background shell · running", substring = true).assertIsDisplayed()
        rule.onNodeWithText("Subagent · done · 18s").assertIsDisplayed()
        rule.onNodeWithText("builder/gradle").assertIsDisplayed()
        // A finished one's summary shows; tapping opens its result, the tail as output lines.
        rule.onNodeWithText("Agent \"Review the diff\" completed").assertIsDisplayed()
        rule.onNodeWithText("builder/gradle").performClick()
        rule.onNodeWithText("BUILD SUCCESSFUL in 12s", substring = true, useUnmergedTree = true).assertIsDisplayed()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/background-sheet.png")
    }

    @Test
    fun anMcpTaskReportIsACompactRowNotABubble() {
        val items = buildItems(entries.takeLast(1))
        show {
            Box(Modifier.width(411.dp)) {
                CompositionLocalProvider(LocalTranscriptLive provides true) {
                    Column { for (i in items) ItemRow(i, LinkHandler { }, Subagents {}) }
                }
            }
        }
        rule.onAllNodesWithText("task-notification", substring = true).assertCountEquals(0)
        rule.onNodeWithContentDescription("MCP task").assertIsDisplayed()
        // Collapsed: only the summary line; the JSON is a tap away.
        rule.onAllNodesWithText("BUILD SUCCESSFUL", substring = true, useUnmergedTree = true).assertCountEquals(0)
        rule.onNodeWithText("MCP task kmcp00001 (builder/gradle) completed.").performClick()
        rule.onNodeWithText("BUILD SUCCESSFUL in 12s", substring = true, useUnmergedTree = true).assertIsDisplayed()
        assertTrue(rule.onAllNodesWithText("\"tail\"", substring = true, useUnmergedTree = true).fetchSemanticsNodes().isEmpty())
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/mcp-task-row.png")
    }
}
