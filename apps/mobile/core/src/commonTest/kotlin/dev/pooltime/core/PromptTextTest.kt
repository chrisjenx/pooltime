package dev.pooltime.core

import dev.pooltime.core.prompt.Mark
import dev.pooltime.core.prompt.allowLabel
import dev.pooltime.core.prompt.beforeLine
import dev.pooltime.core.prompt.deletesLine
import dev.pooltime.core.prompt.folderLine
import dev.pooltime.core.prompt.gapLine
import dev.pooltime.core.prompt.hintLine
import dev.pooltime.core.prompt.lineId
import dev.pooltime.core.prompt.linesLine
import dev.pooltime.core.prompt.linesOf
import dev.pooltime.core.prompt.mainField
import dev.pooltime.core.prompt.othersLine
import dev.pooltime.core.prompt.plainly
import dev.pooltime.core.prompt.readLabel
import dev.pooltime.core.prompt.spoken
import dev.pooltime.core.prompt.straight
import dev.pooltime.core.prompt.typeNote
import dev.pooltime.core.prompt.wants
import dev.pooltime.core.proto.AskedBefore
import dev.pooltime.core.proto.FleetSession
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

    private fun read(p: PermissionPrompt, vararg seen: Pair<Int, IntRange>): String {
        val ids = seen.flatMap { (f, r) -> r.map { lineId(f, it) } }.toSet()
        return readLabel(p, p.input.map(::linesOf)) { it in ids }
    }

    @Test
    fun itSaysWhichLinesWerePassedOver() {
        val p = call("command" to (1..40).joinToString("\n") { "echo $it" })
        for (seen in listOf(1..0, 1..28, 1..40)) assertEquals("Read to the end to allow", read(p, 0 to seen))
        assertEquals("Read lines 27–38 to allow", read(p, 0 to 1..26, 0 to 39..40))
        assertEquals("Read line 27 to allow", read(p, 0 to 1..26, 0 to 28..40))
        assertEquals("Read lines 1–9 to allow", read(p, 0 to 10..12))
        // Empty lines said in one count as all of them.
        assertEquals("Read lines 2–6 to allow", read(call("command" to "a\n\n\n\n\nb\nc"), 0 to 1..1, 0 to 7..7))
        assertEquals("Read to the end to allow", read(call("command" to "a\n\n\n\n\nb\nc"), 0 to 1..2))
    }

    @Test
    fun theMainFieldIsMeantAndOthersAreNamed() {
        val long = (1..60).joinToString("\n")
        val p = call("other" to long, "command" to "a\nb\nc")
        assertEquals("command", mainField(p)!!.name)
        assertEquals("Read line 2 to allow", read(p, 0 to 1..60, 1 to 1..1, 1 to 3..3))
        assertEquals("Read lines 10–59 of other to allow", read(p, 0 to 1..9, 0 to 60..60))
        // The one after it was on screen, but not its own end.
        assertEquals("Read lines 10–60 of other to allow", read(p, 0 to 1..9, 1 to 1..3))
        assertEquals("Read to the end to allow", read(p, 0 to 1..60, 1 to 1..2))
        assertEquals("Read to the end to allow", read(call("description" to "a\nb", "command" to "a\nb\nc"), 1 to 1..2), "what it says is no line of these")
        assertEquals("file_path", mainField(call("content" to long, "file_path" to "a.kt"))!!.name)
        assertNull(mainField(call("content" to long)))
    }

    @Test
    fun whatAllowLetsThroughCanBeHeard() {
        assertEquals("Bash. 1 line deletes: 2. ls ⏎ rm -rf x", spoken(call("command" to "ls\nrm -rf x", deletes = listOf(2)), null))
        assertEquals("Bash. " + "a".repeat(120) + "…", spoken(call("command" to "a".repeat(500)), null))
        assertTrue("long blanks" in spoken(PermissionPrompt("p", "d", "Bash", listOf(PromptField("command", "string", "ls")), hints = listOf("blank_run")), null))
        val p = PermissionPrompt("p", "d", "Bash", listOf(PromptField("command", "string", "ls")), agent = "general-purpose")
        assertEquals("Bash. ls. Asked by its subagent general-purpose. In ~/git/other", spoken(p, "In ~/git/other"))
    }

    @Test
    fun theFolderGoesWithoutSayingOnlyInTheUsualCase() {
        val shop = "/home/user/git/shop"
        val tree = "$shop/.claude/worktrees/art"
        fun of(cwd: String, runsIn: String, bar: String = shop, odd: List<String> = emptyList()) =
            folderLine(PermissionPrompt("p", "d", "Bash", cwd = cwd, oddIn = odd), FleetSession("mini-2", "s1", "j1", cwd = runsIn, projectDir = shop), bar)
        assertNull(of(shop, shop))
        assertNull(of("", shop))
        assertEquals("In ~/git/shop", of(shop, tree), "back in the main checkout, out of its worktree")
        assertEquals("In ~/git/shop/.claude/worktrees/art", of(tree, tree), "the bar names the other one")
        assertEquals("In ~/git/shop", of(shop, shop, bar = "/home/user/git/cart"))
        assertEquals("In ~/git/shop", of(shop, shop, odd = listOf("cwd")))
        assertEquals("In /home/other/git/shop", of("/home/other/git/shop", shop), "not the session's own home")
    }

    @Test
    fun ofOneThatIsntShownWholeItSaysWhatIsMissing() {
        fun of(n: Int, gap: String = "hidden", vararg more: PromptField) =
            prompt(input = listOf(PromptField("command", "string", (1..n).joinToString("\n") { "echo $it" })) + more, allowable = false, gap = gap)
        fun lines(p: PermissionPrompt) = linesOf(p.input[0]).let { linesLine(p, it.take(8), it) }
        assertEquals("Lines 1–8 of 60", lines(of(60)))
        assertNull(lines(of(8)))
        assertEquals("Lines 1–8 of at least 60", lines(of(60, "cut")), "only so many came")
        assertEquals("Lines 1–8 of at least 60", lines(of(60, "hidden", PromptField("content", "string", "x".repeat(32_000)))), "it may be cut, too")
        val gap = prompt(input = listOf(PromptField("command", "string", "a\n\n\n\n\nb\nc\nd")), allowable = false)
        assertEquals("Lines 1–6 of 8", linesOf(gap.input[0]).let { linesLine(gap, it.take(3), it) }, "empty lines count")

        fun others(vararg names: String) = of(1, "hidden", *names.map { PromptField(it, "string", "x") }.toTypedArray()).let { othersLine(it, it.input[0]) }
        assertNull(others())
        assertEquals("Also: timeout", others("timeout"))
        assertEquals("Also: a, b, c, d", others("a", "b", "c", "d"))
        assertEquals("Also: a, b, c, d and 2 more", others("a", "b", "c", "d", "e", "f"))
        assertEquals("Also: a and 1 more", others("a", ""), "one that had no room")
        assertEquals("Also: 1 more", others(""))
        assertEquals("Also: ${"n".repeat(30)}…", others("n".repeat(31)))
        assertEquals("Also: ti<U+200B>me", others("ti\u200Bme"))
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
        fun part(allowable: Boolean, gap: String?, more: Int = 0) =
            deletesLine(prompt(input = listOf(PromptField("command", deletes = listOf(3)), PromptField("content", text = "x".repeat(more))), allowable = allowable, gap = gap))
        assertEquals("At least 1 line deletes: 3", part(false, "cut"), "only what came was checked")
        assertEquals("At least 1 line deletes: 3", part(false, "hidden", more = 32_000), "it may be cut, too")
        assertEquals("1 line deletes: 3", part(false, "hidden"))
        assertEquals("1 line deletes: 3", part(true, null, more = 32_000), "all of it came")
        assertEquals(listOf("Hold to allow once", "Hold to allow once, with the delete", "Hold to allow once, with the 2 deletes"), listOf(of(), of(3), of(23, 31)).map(::allowLabel))
    }

    @Test
    fun everyHintIsSaid() {
        val odd = listOf(OddChar(1, "а"))
        fun said(vararg hints: String, odd: List<OddChar> = emptyList(), more: Boolean = false, oddIn: List<String> = emptyList()) =
            hintLine(prompt(input = listOf(PromptField(odd = odd, oddMore = more)), hints = hints.toList(), oddIn = oddIn))
        assertNull(said(), "and never that there is nothing")
        assertEquals("Look closely: possible look-alike letters, marked; long blanks, more comes after.", said("odd_characters", "blank_run", odd = odd))
        assertEquals("Look closely: possible look-alike letters, marked, and more, not marked.", said("odd_characters", odd = odd, more = true))
        assertEquals("Look closely: possible look-alike letters, not marked.", said("odd_characters"))
        assertEquals("Look closely: possible look-alike letters, marked.", said(oddIn = listOf("cwd")))
        // One that is spelled out looks like no other, and is seen by itself.
        val joined = OddChar(3, "\u0338")
        assertNull(said("odd_characters", odd = listOf(joined)))
        assertEquals("Look closely: possible look-alike letters, marked.", said("odd_characters", odd = odd + joined))
        assertEquals("Look closely: moon phase.", said("moon_phase"), "one that this build doesn't know")
    }

    @Test
    fun whyItCantBeAllowedFromHere() {
        assertNull(gapLine(prompt()))
        val said = listOf("cut", "hidden", "unseen", "new").map { gapLine(prompt(allowable = false, gap = it))!! }
        assertTrue((said + gapLine(prompt(allowable = false))!!).all { it.endsWith(": allow it at a terminal.") })
        assertEquals(4, said.toSet().size)
        assertEquals("Too long to show or check whole: allow it at a terminal.", said[0])
        assertTrue(said.drop(1).none { "check" in it }, "of the others all came")
    }

    /** A newer agent says `cut` of one that has something hidden as well, an older one only `hidden`. */
    @Test
    fun oneThatIsCutAndHasSomethingHiddenSaysBoth() {
        fun of(gap: String, text: String = "TOKEN=••• ./sync", name: String = "command") =
            prompt(input = listOf(PromptField(name, "string", text, deletes = listOf(9)), PromptField("content", "string", "x".repeat(32_000))), allowable = false, gap = gap)
        assertEquals("Too long to show or check whole, and something like a password may be hidden: allow it at a terminal.", gapLine(of("cut")))
        assertEquals(gapLine(of("cut")), gapLine(of("cut", "ls", "TOKEN=•••")), "in a name")
        assertEquals("Too long to show or check whole: allow it at a terminal.", gapLine(of("cut", "echo • a")))
        assertEquals("Something like a password in it is hidden: allow it at a terminal.", gapLine(of("hidden")))
        for (gap in listOf("cut", "hidden")) assertEquals("At least 1 line deletes: 9", deletesLine(of(gap)))
    }

    @Test
    fun oneAllowedLatelyIsSaid() {
        fun of(times: Int, ago: Long?) = beforeLine(prompt(before = AskedBefore(times, ago?.let { 10_000_000 - it })), 10_000_000)
        assertNull(beforeLine(prompt(), 0))
        assertNull(of(0, null))
        assertNull(of(1, null))
        assertEquals("Same as you allowed 4m ago", of(1, 4 * 60_000))
        assertEquals("Same as you allowed just now", of(1, 5_000))
        assertNull(of(2, 8 * 60_000), "it may have been denied after that")
    }

    @Test
    fun whatItWantsAndWhatAFieldIs() {
        assertEquals(listOf("run a command", "enter a worktree", "change a file (Edit)", "change a file (Write)", "use mcp__shop__buy"), listOf("Bash", "EnterWorktree", "Edit", "Write", "mcp__shop__buy").map { wants(prompt(it)) })
        fun note(type: String, text: String) = typeNote(PromptField(type = type, text = text))
        assertEquals("text", note("string", "5"), "not the number")
        assertNull(note("number", "5"))
        assertEquals("object", note("object", "{\"a\":1}"))
        assertEquals("text", note("string", "{\"a\":1}"))
        assertNull(note("string", "git push"))
        assertEquals("empty text", note("string", ""))
    }
}
