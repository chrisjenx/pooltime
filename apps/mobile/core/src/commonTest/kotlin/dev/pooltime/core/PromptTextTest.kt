package dev.pooltime.core

import dev.pooltime.core.prompt.Mark
import dev.pooltime.core.prompt.allowLabel
import dev.pooltime.core.prompt.beforeLine
import dev.pooltime.core.prompt.deletesLine
import dev.pooltime.core.prompt.gapLine
import dev.pooltime.core.prompt.hintLines
import dev.pooltime.core.prompt.linesOf
import dev.pooltime.core.prompt.plainly
import dev.pooltime.core.prompt.typeNote
import dev.pooltime.core.prompt.wants
import dev.pooltime.core.proto.AskedBefore
import dev.pooltime.core.proto.OddChar
import dev.pooltime.core.proto.PermissionPrompt
import dev.pooltime.core.proto.PromptField
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** What a permission prompt says, with nothing in it that its owner would not see. */
class PromptTextTest {
    private fun shown(text: String, vararg odd: Int) = linesOf(PromptField(text = text, odd = odd.map { OddChar(it) }))
    private fun line(text: String, vararg odd: Int) = shown(text, *odd).single()
    private fun marked(text: String, vararg odd: Int) = shown(text, *odd).flatMap { it.pieces }.filter { it.mark == Mark.Odd }.map { it.text }

    @Test
    fun plainTextIsAsItIs() {
        assertEquals(listOf("set -e", "  cp a b", "", "done"), shown("set -e\n  cp a b\n\ndone").map { it.text })
        assertEquals(listOf(1, 2, 3, 4), shown("set -e\n  cp a b\n\ndone").map { it.number })
        assertTrue(shown("set -e\n  cp a b").all { l -> l.pieces.all { it.mark == Mark.None } })
    }

    @Test
    fun blanksThatWouldNotBeSeenAre() {
        assertEquals("ls·····a", line("ls     a").text)
        assertEquals("ls·", line("ls ").text, "one at the end of a line")
        assertEquals("ls⟨212 spaces⟩; rm -rf x", line("ls" + " ".repeat(212) + "; rm -rf x").text)
        assertEquals("ls⟨5 blanks⟩; rm", line("ls\t\t\t\t\t; rm").text)
        assertEquals("ls⇥  a", line("ls\ta").text)
        assertEquals("·".repeat(17) + "a", line(" ".repeat(17) + "a").text, "further in than a line begins")
    }

    @Test
    fun manyEmptyLinesAreSaidInWords() {
        val all = shown("ls\n\n\n\n\nrm -rf x")
        assertEquals(listOf("ls", "⟨4 empty lines⟩", "rm -rf x"), all.map { it.text })
        assertEquals(listOf(1, 2, 6), all.map { it.number }, "the lines keep their numbers")
        assertEquals(4, shown("a\n\n\nb").size, "two are there to be seen")
        assertEquals(listOf("a", "⟨3 empty lines⟩"), shown("a\n\n \n").map { it.text }, "at the end, too")
    }

    @Test
    fun aCharacterThatShowsAsNothingIsNamed() {
        assertEquals("a⟨U+202E⟩b⟨U+200B⟩c⟨U+00A0⟩d⟨U+000D⟩", line("a\u202Eb\u200Bc\u00A0d\r").text)
        assertEquals("x⟨U+E0041⟩y⟨U+3164⟩", line("x\uDB40\uDC41y\u3164").text)
        assertEquals("⟨U+D83D⟩x", line("\uD83Dx").text, "half of a pair")
        assertEquals("ok 😀 für", line("ok 😀 für").text)
    }

    @Test
    fun oddCharactersAreCountedByCodePoint() {
        // U+1F600 is two UTF-16 units: the server counts one.
        assertEquals(listOf("а"), marked("echo 😀 /tmp/аbc", 12))
        assertEquals("echo 😀 /tmp/аbc", line("echo 😀 /tmp/аbc", 12).text)
        assertEquals(listOf("а", "е"), marked("rm\n/а/е", 4, 6), "a line end counts, too")
        assertEquals(listOf("\\u0430"), marked("{\"a\":\"\\u0430bc\"}", 6), "an escape as a whole")
        assertEquals(emptyList(), marked("abc", 7), "one that isn't there")
    }

    @Test
    fun whatRunsFromRightToLeftIsKnown() {
        assertEquals(listOf(false, true), shown("ls\nאב").map { it.turned })
    }

    @Test
    fun aNameIsShownWithAllThatIsInIt() = assertEquals("Ba⟨U+200B⟩sh ⏎ x", plainly("Ba\u200Bsh\nx"))

    private fun prompt(tool: String = "Bash", input: List<PromptField> = emptyList(), allowable: Boolean = true, gap: String? = null, hints: List<String> = emptyList(), oddIn: List<String> = emptyList(), before: AskedBefore? = null) =
        PermissionPrompt("p", "d", tool, input, allowable = allowable, gap = gap, hints = hints, oddIn = oddIn, askedBefore = before)

    @Test
    fun deletesAreCountedAndNamed() {
        fun of(vararg n: Int) = prompt(input = listOf(PromptField("command", deletes = n.toList())))
        assertNull(deletesLine(of()), "and never that nothing deletes")
        assertEquals("1 line deletes: 3", deletesLine(of(3)))
        assertEquals("2 lines delete: 23 and 31", deletesLine(of(23, 31)))
        assertEquals("3 lines delete: 1, 2 and 9", deletesLine(of(1, 2, 9)))
        assertEquals("6 lines delete: 1, 2, 3, 4 and 2 more", deletesLine(of(1, 2, 3, 4, 5, 6)))
        assertEquals(listOf("Hold to allow once", "Hold to allow once, with the delete", "Hold to allow once, with the 2 deletes"), listOf(of(), of(3), of(23, 31)).map(::allowLabel))
    }

    @Test
    fun everyHintIsSaid() {
        val odd = listOf(OddChar(1, "а"))
        assertEquals(emptyList(), hintLines(prompt()), "and never that there is nothing")
        assertEquals(listOf("Some characters may only look like others: marked.", "It has long blanks. Read on after them."), hintLines(prompt(input = listOf(PromptField(odd = odd)), hints = listOf("odd_characters", "blank_run"))))
        assertEquals(listOf("Some characters may only look like others: marked, and more, not marked."), hintLines(prompt(input = listOf(PromptField(odd = odd, oddMore = true)), hints = listOf("odd_characters"))))
        assertEquals(listOf("Some characters may only look like others: not marked."), hintLines(prompt(hints = listOf("odd_characters"))))
        assertEquals(listOf("Some characters may only look like others: marked."), hintLines(prompt(oddIn = listOf("cwd"))))
        assertEquals(listOf("Look closely: moon phase."), hintLines(prompt(hints = listOf("moon_phase"))), "one that this build doesn't know")
    }

    @Test
    fun whyItCantBeAllowedFromHere() {
        assertNull(gapLine(prompt()))
        val said = listOf("cut", "hidden", "unseen", "new").map { gapLine(prompt(allowable = false, gap = it))!! }
        assertTrue((said + gapLine(prompt(allowable = false))!!).all { it.endsWith("it can’t be allowed from here. Allow it at a terminal, in the session.") })
        assertEquals(4, said.toSet().size)
    }

    @Test
    fun aSecondTimeIsSaid() {
        fun of(times: Int, ago: Long?) = beforeLine(prompt(before = AskedBefore(times, ago?.let { 10_000_000 - it })), 10_000_000)
        assertNull(beforeLine(prompt(), 0))
        assertNull(of(0, null))
        assertEquals("2nd time in 10 min, the same every time.", of(1, null))
        assertEquals("3rd time in 10 min, the same as you allowed 4 min ago.", of(2, 4 * 60_000))
        assertEquals("11th time in 10 min, the same as you allowed just now.", of(10, 5_000))
    }

    @Test
    fun whatItWantsAndWhatAFieldIs() {
        assertEquals(listOf("run a command", "enter a worktree", "change a file", "use mcp__shop__buy"), listOf("Bash", "EnterWorktree", "Edit", "mcp__shop__buy").map { wants(prompt(it)) })
        fun note(type: String, text: String) = typeNote(PromptField(type = type, text = text))
        assertEquals("text", note("string", "5"), "not the number")
        assertEquals("number", note("number", "5"))
        assertEquals("text", note("string", "{\"a\":1}"))
        assertNull(note("string", "git push"))
        assertEquals("empty text", note("string", ""))
    }
}
