package dev.pooltime.core

import dev.pooltime.core.proto.CommandInfo
import dev.pooltime.core.transcript.SuggestionKind
import dev.pooltime.core.transcript.apply
import dev.pooltime.core.transcript.builtinCommands
import dev.pooltime.core.transcript.mentionSuggestions
import dev.pooltime.core.transcript.slashSuggestions
import dev.pooltime.core.transcript.triggerAt
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

class CompletionTest {
    @Test
    fun triggersAreTheWordAtTheCursor() {
        assertEquals('/', triggerAt("/rev", 4)!!.char)
        assertEquals("rev", triggerAt("/rev", 4)!!.query)
        assertNull(triggerAt("please /rev", 11), "commands only at the start")
        val at = triggerAt("look at @src/ma now", 15)!!
        assertEquals('@', at.char)
        assertEquals("src/ma", at.query)
        assertEquals(8 to 15, at.start to at.end)
        assertNull(triggerAt("plain text", 5))
        assertNull(triggerAt("hello ", 6))
    }

    @Test
    fun slashListsTheMachinesCommandsThenBuiltinsPrefixFirst() {
        assertTrue(builtinCommands.any { it.name == "add-dir" }, "built-ins are embedded")
        val mine = listOf(CommandInfo("review-pr", "command", "Review a PR"), CommandInfo("release", "skill", "Cut a release"))
        val got = slashSuggestions("re", mine, builtins = listOf(CommandInfo("resume", "command", ""), CommandInfo("pre", "command", "")))
        assertEquals(listOf("/review-pr", "/release", "/resume", "/pre"), got.map { it.label })
        assertEquals(SuggestionKind.Skill, got[1].kind)
    }

    @Test
    fun mentionsAndApplyingASuggestion() {
        val got = mentionSuggestions("ap", listOf("src/app.rs"), listOf("mini-1"), listOf("app", "tools"))
        assertEquals(listOf("src/app.rs", "app"), got.map { it.label })
        val t = triggerAt("open @ap please", 8)!!
        val (text, cursor) = apply("open @ap please", t, got[0])
        assertEquals("open @src/app.rs please", text)
        assertEquals(17, cursor)
    }
}
