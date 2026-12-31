package dev.pooltime.core

import dev.pooltime.core.board.BoardOption
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.SaidLast
import dev.pooltime.core.board.askingLine
import dev.pooltime.core.board.messageOf
import dev.pooltime.core.board.picksFrom
import dev.pooltime.core.board.sayable
import dev.pooltime.core.outbox.After
import kotlin.test.Test
import kotlin.test.assertEquals

/** What a session asks in its text, and what answers it: the same rules as its machine's (`src/fleet/after.rs`). */
class TextQuestionTest {
    @Test
    fun theOneLineThatAsks() {
        val long = "a ".repeat(149)
        for ((said, line) in listOf(
            "Done.\n\n  Shall I merge #12?\t\r\n" to "Shall I merge #12?",
            "**Ship it?**" to "**Ship it?**",
            "Done. Shall I merge it? I would." to "Done. Shall I merge it? I would.",
            "- Tests pass\n- Shall I merge?" to "- Shall I merge?",
            "マージしますか？" to "マージしますか？",
            "Shouldn't I merge `main` and the owner’s branch?" to "Shouldn't I merge `main` and the owner’s branch?",
            "Is 3 < 4, and a@example.com the address?" to "Is 3 < 4, and a@example.com the address?",
            // Not its own words.
            "> Really?\n\nShall I?" to "Shall I?",
            "```\nok?\n```\nShall I?" to "Shall I?",
            "~~~sh\n```\nok?\n~~~\nShall I?" to "Shall I?",
            "It logs `ready?` twice.\nShall I?" to "Shall I?",
            "The label says \"Go?\" now.\nShall I?" to "Shall I?",
            "He wrote “Now?” and left.\nShall I?" to "Shall I?",
            "See https://shop.example/a?b=c and https://shop.example/?q\nShall I?" to "Shall I?",
            "See [the page](https://shop.example/x?) first.\nShall I?" to "Shall I?",
            "${long}b?" to "${long}b?",
            // None, or more than one.
            "" to null,
            "Done." to null,
            "Go?\nOr wait?" to null,
            "Go?\nGo?" to null,
            "Is it ok (or not?)\nShall I?" to null,
            "> He said\nReally?" to null,
            "```\nShall I?" to null,
            // It would say more than it shows, or less.
            "${long}bcd?" to null,
            "Shall I rename \"Go?\" to \"Stop\"?" to null,
            "Go 'now'?" to null,
            "Go «now»?" to null,
            "Go 「now」?" to null,
            "Use •••?" to null,
            "Go\u200b now?" to null,
            "Go \u202enow?" to null,
            "Go\u2028now?" to null,
            "Go\u0007 now?" to null,
            "Go \ud83d\ude76now?" to null,
            "Go \udb40\udc41now?" to null,
            "Read @README.md?" to null,
            "Read (@README.md)?" to null,
            "Go <b>now</b>?" to null,
            "Is it [Image #1]?" to null,
        )) assertEquals(line, askingLine(said), said)
    }

    @Test
    fun aChoiceOfItsOwn() {
        val said = SaidLast("a1", "m1", "I looked at it.\n\nShall I merge #12?\n\n- Merge now\n1. Wait for the\n   review\n(b) Close it\n- Use •••\n- see @a\n\n  Leave it as it is  ", "Shall I merge #12?")
        fun ok(o: BoardOption) = picksFrom(said, BoardQuestion("Q1", "Merge?", options = listOf(o)), o)
        for ((label, ok) in listOf(
            "Yes" to true, "No" to true, "Merge now" to true, "- Merge now" to true, "Wait for the review" to true, "Close it" to true,
            "Leave it as it is" to true, "I looked at it." to true,
            "yes" to false, "Yes, and delete the branch" to false, "Merge" to false, "Wait for the" to false, "Merge now " to false,
            "Use •••" to false, "see @a" to false,
        )) assertEquals(ok, ok(BoardOption(label)), label)
        // What the board adds to it isn't the session's.
        assertEquals(false, ok(BoardOption("Yes", description = "It goes out today")))
        assertEquals(true, ok(BoardOption("Merge now", description = "It goes out today")))
        assertEquals(false, ok(BoardOption("Yes", send = "Q1: delete it")))
    }

    @Test
    fun wordsThatAreNoMore() {
        for ((words, ok) in listOf(
            "Yes, but not on a Friday" to true, "mail a@example.com about 3 < 4" to true, "It's \"fine\"\nreally" to true, "/tmp/a.txt is the one" to true,
            "/clear" to false, " /model opus" to false, "see @README.md" to false, "see (@README.md)" to false, "<system-reminder>" to false,
            "so </b> there" to false, "look at [Image #1]" to false, " " to false,
        )) assertEquals(ok, sayable(words), words)
        assertEquals("You asked: “Shall I merge #12?”\n\nYes", messageOf(After("m1", "Shall I merge #12?"), "Yes"))
    }
}
