package dev.pooltime.core

import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.Row
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.ToolResult
import dev.pooltime.core.transcript.groupSummary
import dev.pooltime.core.transcript.groupTools
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs

class ToolGroupsTest {
    private val done = ToolResult("ok", false, 0, null, false)

    private fun tool(key: String, name: String, running: Boolean = false, input: Map<String, String> = emptyMap()) =
        Item.Tool(key, ToolCall("id-$key", name, JsonObject(input.mapValues { JsonPrimitive(it.value) }), if (running) null else done))

    private fun text(key: String) = Item.AssistantText(key, "text $key", false)

    private fun shape(rows: List<Row>) = rows.map {
        when (it) {
            is Row.One -> it.item.key
            is Row.Group -> "G[" + it.members.joinToString(",") { m -> m.key } + "]"
        }
    }

    @Test
    fun consecutive_calls_collapse_and_text_splits_runs() {
        val rows = groupTools(listOf(text("t1"), tool("a", "Bash"), tool("b", "Read"), tool("c", "Bash"), text("t2"), tool("d", "Edit"), text("t3")))
        assertEquals(listOf("t1", "G[a,b,c]", "t2", "d", "t3"), shape(rows))
    }

    @Test
    fun thinking_between_calls_stays_in_the_group_but_trailing_thinking_does_not() {
        val rows = groupTools(listOf(tool("a", "Bash"), Item.Thinking("k", "hmm"), tool("b", "Read"), Item.Thinking("k2", "so"), text("t")))
        assertEquals(listOf("G[a,k,b]", "k2", "t"), shape(rows))
    }

    @Test
    fun subagents_questions_plans_and_todos_are_never_grouped_and_split_runs() {
        val rows = groupTools(
            listOf(
                tool("a", "Bash"), tool("b", "Read"), tool("ag", "Agent"), tool("c", "Grep"), tool("d", "Glob"),
                tool("q", "AskUserQuestion"), tool("e", "Bash"), tool("p", "ExitPlanMode"), tool("f", "Read"), tool("g", "Read"),
                tool("todo", "TodoWrite"), tool("task", "Task"),
            ),
        )
        assertEquals(listOf("G[a,b]", "ag", "G[c,d]", "q", "e", "p", "G[f,g]", "todo", "task"), shape(rows))
    }

    @Test
    fun a_group_keeps_its_key_while_calls_stream_into_it() {
        val first = groupTools(listOf(text("t"), tool("a", "Bash"), tool("b", "Read")))
        val later = groupTools(listOf(text("t"), tool("a", "Bash"), tool("b", "Read"), tool("c", "Edit", running = true)))
        assertEquals((first[1] as Row.Group).key, (later[1] as Row.Group).key)
    }

    @Test
    fun the_summary_counts_tools_and_names_the_running_one() {
        val rows = groupTools(
            listOf(
                tool("a", "Bash"), tool("b", "Read"), tool("c", "Bash"), tool("d", "Read"), tool("e", "Edit"),
                tool("f", "Bash", running = true, input = mapOf("description" to "Run the tests")),
            ),
        )
        val g = assertIs<Row.Group>(rows.single())
        assertEquals("6 tool calls · Bash ×3, Read ×2, Edit", groupSummary(g.calls))
        assertEquals("Run the tests", g.running?.summary)
    }

    @Test
    fun mcp_tools_are_named_by_their_short_name() {
        val g = assertIs<Row.Group>(groupTools(listOf(tool("a", "mcp__srv__lookup"), tool("b", "mcp__srv__lookup"))).single())
        assertEquals("2 tool calls · lookup ×2", groupSummary(g.calls))
    }
}
