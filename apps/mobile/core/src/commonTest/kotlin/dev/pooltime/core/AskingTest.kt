package dev.pooltime.core

import dev.pooltime.core.board.BoardInfo
import dev.pooltime.core.board.FileAt
import dev.pooltime.core.board.questionFile
import dev.pooltime.core.markdown.MdBlock
import dev.pooltime.core.markdown.asking
import dev.pooltime.core.markdown.parseMarkdown
import dev.pooltime.core.markdown.plainText
import dev.pooltime.core.markdown.withoutMarks
import dev.pooltime.core.proto.FleetSession
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** Which sentence of a question asks, its text without marks, and which machine has the files it links to. */
class AskingTest {
    private fun ask(text: String): String? {
        val blocks = parseMarkdown(text)
        val a = asking(blocks) ?: return null
        val spans = when (val b = blocks[a.block]) {
            is MdBlock.Paragraph -> b.text
            is MdBlock.Heading -> b.text
            is MdBlock.ListItem -> b.text
            else -> error("$b asks nothing")
        }
        return plainText(spans).substring(a.range)
    }

    @Test
    fun theLastSentenceWithAQuestionMarkOfItsOwnAsks() {
        for ((text, want) in listOf(
            "Go on?" to "Go on?",
            "It works. Shall I merge it? Pictures: [a.html](/w/a.html)." to "Shall I merge it?",
            "It works. **Shall I merge `a.b`?** One. Two. Three." to "Shall I merge a.b?",
            "Do I\ngo on? Tell me." to "Do I\ngo on?",
            "Which, e.g. The new one? Yes." to "Which, e.g. The new one?",
            "First?\n\nOr second?\n\nIt is late." to "Or second?",
            "可以删除吗？好。" to "可以删除吗？",
            // One of a list only where no other asks.
            "Why?\n- One\n- Which?" to "Why?",
            "Two things:\n1. The list\n2. Go on?" to "Go on?",
            // Neither what is quoted nor code does.
            "Refund it? They wrote: \"Can I get it back?\"" to "Refund it?",
            "Run this? `is it ok?`" to "Run this?",
            "Run this?\n```\nwhat?\n```" to "Run this?",
            "Is it today's one? Fine." to "Is it today's one?",
            "See https://a.example/x?b=c now. Is it fine? Yes." to "Is it fine?",
            "The 5\" card is done. Shall I merge it?" to "Shall I merge it?",
            "It works. Shall I merge it? iOS is ready. Android too." to "Shall I merge it?",
            "Say so. Is \"why?\" fine or not?" to "Is \"why?\" fine or not?",
            // The only one, whatever it ends in.
            "Pick a name" to "Pick a name",
        )) assertEquals(want, ask(text), text)
        for (none in listOf("It is late. Tell me whether it may go.", "", "```\nwhat?\n```", "> Can I have it?", "One\n\nTwo")) assertNull(ask(none), none)
    }

    @Test
    fun withoutMarksALinkIsItsName() {
        assertEquals("Is this fine? See pictures.html", withoutMarks("Is **this** fine? See [pictures.html](/home/user/a/pictures.html)"))
        assertEquals("Two:\n• a\n2. b", withoutMarks("Two:\n- `a`\n2. b\n"))
        assertEquals("snake_case_name * 2", withoutMarks("snake_case_name * 2"))
    }

    @Test
    fun aFileIsOnTheMachineOfTheSessionThatAsks() {
        val keeper = FleetSession(machine = "mini-1", sessionId = "keeper", cwd = "/home/user/git/shop")
        val asker = FleetSession(machine = "mini-2", sessionId = "asker", cwd = "/home/user/git/shop/.claude/worktrees/cards")
        val its = "/home/user/git/shop/.claude/worktrees/cards/.scratch/a.png"
        assertEquals(FileAt("mini-2", its, "asker"), questionFile(its, keeper, asker))
        assertEquals(FileAt("mini-2", its, "asker"), questionFile(".scratch/a.png", keeper, asker))
        assertEquals(FileAt("mini-2", "/tmp/a.png", "asker"), questionFile("/tmp/a.png", keeper, asker))
        assertEquals(FileAt("mini-2", "~/a.png", "asker"), questionFile("~/a.png", keeper, asker))
        // The keeper's own, beside the asker's work tree.
        assertEquals(FileAt("mini-1", "/home/user/git/shop/docs/a.png", "keeper"), questionFile("/home/user/git/shop/docs/a.png", keeper, asker))
        assertEquals("mini-1", questionFile("/home/user/git/shop/docs/a.png", keeper, asker.copy(projectDir = keeper.cwd))?.machine)
        // Beside its board.
        val kept = keeper.copy(board = BoardInfo(path = "/home/user/.claude/jobs/k/tmp/board.json"))
        assertEquals("mini-1", questionFile("/home/user/.claude/jobs/k/tmp/a.html", kept, asker)?.machine)
        // The asker went into a folder of its work tree, or out of it.
        assertEquals("mini-2", questionFile(its, keeper, asker.copy(cwd = asker.cwd + "/apps"))?.machine)
        assertEquals("mini-2", questionFile(its, keeper, asker.copy(cwd = "/home/user"))?.machine)
        // Both in the same folder.
        assertEquals("mini-2", questionFile("/home/user/git/shop/a.png", keeper, asker.copy(cwd = keeper.cwd))?.machine)
        assertEquals(FileAt("mini-1", its, "keeper"), questionFile(its, keeper, null))
        assertNull(questionFile("a.png", keeper, asker.copy(cwd = "")))
    }
}
