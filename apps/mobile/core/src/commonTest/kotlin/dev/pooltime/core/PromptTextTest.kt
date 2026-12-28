package dev.pooltime.core

import dev.pooltime.core.prompt.Mark
import dev.pooltime.core.prompt.allowLabel
import dev.pooltime.core.prompt.beforeLine
import dev.pooltime.core.prompt.deletesLine
import dev.pooltime.core.prompt.gapLine
import dev.pooltime.core.prompt.hintLines
import dev.pooltime.core.prompt.lineId
import dev.pooltime.core.prompt.linesOf
import dev.pooltime.core.prompt.mainField
import dev.pooltime.core.prompt.plainly
import dev.pooltime.core.prompt.readSoFar
import dev.pooltime.core.prompt.spoken
import dev.pooltime.core.prompt.straight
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
        assertEquals("a<U+202E>b<U+200B>c<U+00A0>d<U+000D>", line("a\u202Eb\u200Bc\u00A0d\r").text)
        assertEquals("x<U+E0041>y<U+3164>", line("x\uDB40\uDC41y\u3164").text)
        assertEquals("<U+D83D>x", line("\uD83Dx").text, "half of a pair")
        assertEquals("ok 😀 für", line("ok 😀 für").text)
    }

    @Test
    fun whatMeltsIntoTheOneBeforeItIsNamed() {
        assertEquals("a =<U+0338> b", line("a =\u0338 b").text)
        assertEquals("e<U+0301>x<U+0336>-<U+20DD>", line("e\u0301x\u0336-\u20DD").text)
        // Beyond the first 65536, a skin tone, a flag, and a part of a syllable.
        assertEquals("a<U+1E8D0> 👍<U+1F3FD> <U+1F1E9><U+1F1EA> 가<U+11A8>", line("a\uD83A\uDCD0 👍🏽 🇩🇪 가\u11A8").text)
        assertEquals("für 漢字 한글 שלום café →", line("für 漢字 한글 שלום café →").text)
        // The server marks some of them: they are still spelled out.
        assertEquals(listOf("<U+0338>"), marked("=\u0338", 1))
    }

    @Test
    fun namesRunLeftToRight() {
        assertEquals("~/git/shop", straight("~/git/shop"))
        assertEquals("\u202D~/git/\u05D0\u05D1/x\u202C", straight("~/git/\u05D0\u05D1/x"))
    }

    private fun call(vararg fields: Pair<String, String>, deletes: List<Int> = emptyList()) =
        PermissionPrompt("p", "d", "Bash", fields.map { (n, t) -> PromptField(n, "string", t, deletes = if (n == "command") deletes else emptyList()) }, allowable = true)

    private fun read(p: PermissionPrompt, vararg seen: Pair<Int, IntRange>, all: Boolean = false): String? {
        val ids = seen.flatMap { (f, r) -> r.map { lineId(f, it) } }.toSet()
        return readSoFar(p, p.input.map(::linesOf), all) { it in ids }?.let { it.text + if (it.gap) " (gap)" else "" }
    }

    @Test
    fun itSaysWhichLinesWereSeen() {
        val p = call("command" to (1..40).joinToString("\n") { "echo $it" })
        assertEquals("40 lines not seen yet", read(p))
        assertEquals("Lines 1–28 of 40 seen", read(p, 0 to 1..28))
        assertEquals("Lines 27–38 of 40 not seen yet (gap)", read(p, 0 to 1..26, 0 to 39..40))
        assertEquals("Line 27 of 40 not seen yet (gap)", read(p, 0 to 1..26, 0 to 28..40))
        assertEquals("Lines 1–9 of 40 not seen yet (gap)", read(p, 0 to 10..12))
        assertEquals("There is more to read", read(p, 0 to 1..40), "the folder, say")
        assertEquals("All 40 lines seen", read(p, all = true))
        assertNull(read(call("command" to "ls\nls"), all = true))
        // Empty lines said in one count as all of them.
        assertEquals("Lines 2–6 of 7 not seen yet (gap)", read(call("command" to "a\n\n\n\n\nb\nc"), 0 to 1..1, 0 to 7..7))
        assertEquals("Lines 1–5 of 7 seen", read(call("command" to "a\n\n\n\n\nb\nc"), 0 to 1..2))
    }

    @Test
    fun theMainFieldIsMeantAndOthersAreNamed() {
        val long = (1..60).joinToString("\n")
        val p = call("other" to long, "command" to "a\nb\nc")
        assertEquals("command", mainField(p)!!.name)
        assertEquals("3 lines not seen yet", read(p))
        assertEquals("Lines 1–2 of 3 seen", read(p, 0 to 1..60, 1 to 1..2))
        assertEquals("other: lines 1–9 of 60 seen", read(p, 0 to 1..9, 1 to 1..3))
        assertEquals("other: all 60 lines seen", read(p, all = true))
        assertEquals("file_path", mainField(call("content" to long, "file_path" to "a.kt"))!!.name)
        assertNull(mainField(call("content" to long)))
    }

    @Test
    fun whatAllowLetsThroughCanBeHeard() {
        assertEquals("Bash. 1 line deletes: 2. ls ⏎ rm -rf x", spoken(call("command" to "ls\nrm -rf x", deletes = listOf(2))))
        assertEquals("Bash. " + "a".repeat(120) + "…", spoken(call("command" to "a".repeat(500))))
        assertTrue("It has long blanks" in spoken(PermissionPrompt("p", "d", "Bash", listOf(PromptField("command", "string", "ls")), hints = listOf("blank_run"))))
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
    fun aNameIsShownWithAllThatIsInIt() = assertEquals("Ba<U+200B>sh ⏎ x", plainly("Ba\u200Bsh\nx"))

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
        // One that is spelled out looks like no other.
        val joined = OddChar(3, "\u0338")
        assertEquals(listOf("Spelled out: 1 character that would be drawn on another."), hintLines(prompt(input = listOf(PromptField(odd = listOf(joined))), hints = listOf("odd_characters"))))
        assertEquals(
            listOf("Some characters may only look like others: marked.", "Spelled out: 2 characters that would be drawn on others."),
            hintLines(prompt(input = listOf(PromptField(odd = odd + joined + joined)), hints = listOf("odd_characters"))),
        )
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
        assertEquals(listOf("run a command", "enter a worktree", "change a file (Edit)", "change a file (Write)", "use mcp__shop__buy"), listOf("Bash", "EnterWorktree", "Edit", "Write", "mcp__shop__buy").map { wants(prompt(it)) })
        fun note(type: String, text: String) = typeNote(PromptField(type = type, text = text))
        assertEquals("text", note("string", "5"), "not the number")
        assertEquals("number", note("number", "5"))
        assertEquals("text", note("string", "{\"a\":1}"))
        assertNull(note("string", "git push"))
        assertEquals("empty text", note("string", ""))
    }
}
