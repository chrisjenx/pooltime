package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.Compaction
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.proto.TranscriptPage
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.NoticeKind
import dev.pooltime.core.transcript.buildItems
import dev.pooltime.core.transcript.compactionDetail
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.transcript.pendingItems
import dev.pooltime.core.transcript.pendingReply
import dev.pooltime.core.transcript.unseenReplies
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Messages queued while Claude worked, a compaction, and replies sent from the phone. Made-up data. */
class QueuedCompactTest {
    private val page = FleetJson.decodeFromString(TranscriptPage.serializer(), Fixtures.transcriptQueuedCompactJson)
    private val items = buildItems(page.entries)

    @Test
    fun queuedMessagesAreTheUsersWordsWhereTheyWereDelivered() {
        val users = items.filterIsInstance<Item.UserText>()
        assertEquals(listOf("Tidy up the settings screen", "Also rename the tab to Preferences", "Here is how it looks now"), users.map { it.text })
        assertEquals(listOf(false, true, true), users.map { it.queued })
        // Delivered with the tool result: after the call, before Claude's next words.
        val at = items.indexOfFirst { it is Item.UserText && it.queued }
        assertIs<Item.Tool>(items[at - 1])
        assertEquals("Renamed the tab to Preferences too.", (items[at + 1] as Item.AssistantText).text)
        // Not a rewind point; the pasted image is counted.
        assertTrue(users.filter { it.queued }.all { it.uuid.isEmpty() })
        assertEquals(1, users.last().images)
        // The queued task notification never shows as words.
        assertTrue(items.none { it is Item.UserText && "task-notification" in it.text })
    }

    @Test
    fun aCompactionIsOneRowHoldingItsSummaryNeverAYouBubble() {
        val compacted = items.filterIsInstance<Item.Compacted>().single()
        assertEquals("manual", compacted.trigger)
        assertEquals(120_500L, compacted.preTokens)
        assertEquals(9_200L, compacted.postTokens)
        assertTrue(compacted.summary!!.startsWith("This session is being continued"))
        assertTrue(items.none { it is Item.UserText && "being continued" in it.text })
        assertEquals("manual · 120.5k → 9.2k", compactionDetail(compacted))
        assertEquals("120.5k tokens before, 9.2k after", dev.pooltime.core.transcript.compactionTokens(compacted))
        // It stands alone, never folded into a run of tool calls.
        assertTrue(groupTools(items).any { it is dev.pooltime.core.transcript.Row.One && it.item == compacted })
    }

    @Test
    fun aSummaryWithoutItsBoundaryOrABoundaryWithoutItsSummaryStillMakeOneRow() {
        val summary = TranscriptEntry(offset = 5, uuid = "s", role = "user", compactSummary = true, blocks = listOf(Block(type = Block.TEXT, text = "## Summary\nDone.")))
        val alone = buildItems(listOf(summary)).single()
        assertIs<Item.Compacted>(alone)
        assertNull(alone.trigger)
        assertEquals("", compactionDetail(alone))
        val boundary = TranscriptEntry(offset = 1, uuid = "b", role = "system", compact = Compaction("auto", 2_000_000, 40_000))
        val bare = buildItems(listOf(boundary)).single()
        assertIs<Item.Compacted>(bare)
        assertNull(bare.summary)
        assertEquals("auto · 2M → 40k", compactionDetail(bare))
        // Two compactions in a row: each summary goes with its own boundary.
        val two = buildItems(listOf(boundary, summary, boundary.copy(offset = 9, uuid = "b2"), summary.copy(offset = 10, uuid = "s2")))
        assertEquals(2, two.size)
        assertTrue(two.all { it is Item.Compacted && it.summary != null && it.trigger == "auto" })
    }

    @Test
    fun aReplySentWhileWorkingIsPendingUntilTheTranscriptHasIt() {
        val before = items.take(2) // the prompt and the tool call
        val p = pendingReply(1, "  Also rename the tab\nto Preferences ", 0, now = 1_000, items = before)
        val pending = listOf(p)
        assertEquals(pending, unseenReplies(pending, before, now = 5_000, working = true))
        val row = pendingItems(pending).single()
        assertTrue(row.pending && !row.queued && row.uuid.isEmpty())
        // Claude Code hands it over mid-turn: it arrives as a queued row, and the pending one goes.
        assertEquals(emptyList(), unseenReplies(pending, items, now = 6_000, working = true))
    }

    @Test
    fun aRepeatedReplyWaitsForANewRowAndAStuckOneSettlesOnceTheSessionIsIdle() {
        // The same words are already in the conversation: only a new row says this one arrived.
        val p = pendingReply(2, "Tidy up the settings screen", 0, now = 0, items = items)
        assertEquals(listOf(p), unseenReplies(listOf(p), items, now = 1_000, working = true))
        val again = items + Item.UserText("new:0", "Tidy up the settings screen", 0, null, queued = true)
        assertEquals(emptyList(), unseenReplies(listOf(p), again, now = 1_000, working = true))
        // Never seen (the transcript wrote it differently): gone once the session idled a while.
        assertEquals(listOf(p), unseenReplies(listOf(p), items, now = 10_000, working = false))
        assertEquals(emptyList(), unseenReplies(listOf(p), items, now = 31_000, working = false))
        assertFalse(unseenReplies(listOf(p), items, now = 600_000, working = true).isEmpty())
    }

    @Test
    fun imageTagsAndSpacingDoNotStopAMatch() {
        val p = pendingReply(3, "[Image #1]\nHere is how it looks now", 1, now = 0, items = emptyList())
        assertEquals(emptyList(), unseenReplies(listOf(p), items, now = 1, working = true))
        // The queued row of an image-only reply, as an older agent sent it: the image's path in the text.
        val img = pendingReply(4, "[Image #1]", 1, now = 0, items = emptyList())
        val queued = listOf(Item.UserText("q", "[Image #1] [Image: source: /tmp/pooltime-images/ab-1.jpg]", 0, null, "", queued = true))
        assertEquals(emptyList(), unseenReplies(listOf(img), queued, now = 1, working = true))
        // Taken when the turn ended, it is an ordinary prompt row with the path in its text.
        val look = pendingReply(5, "[Image #1] look", 1, now = 0, items = emptyList())
        val prompt = listOf(Item.UserText("u:0", "[Image #1] look [Image: source: /tmp/pooltime-images/ab-1.jpg]", 0, null, "u"))
        assertEquals(emptyList(), unseenReplies(listOf(look), prompt, now = 1, working = true))
    }

    /** [items] with prompts typed by a person after them. */
    private fun withPrompts(vararg texts: String) =
        items + texts.mapIndexed { i, t -> Item.UserText("new$i:0", t, 0, null, "new$i") }

    @Test
    fun aReplyWrittenDifferentlyGoesOnceAPromptArrivesAfterItEvenWhileClaudeWorks() {
        // Sent as typed; the transcript has it with a secret masked. The session keeps working
        // (subagents running for hours), so waiting for it to idle would leave the bubble forever.
        val p = pendingReply(6, "use the token: abc123 for staging", 0, now = 0, items = items)
        assertEquals(listOf(p), unseenReplies(listOf(p), items, now = 600_000, working = true))
        val arrived = withPrompts("use the token: ••• for staging")
        assertEquals(emptyList(), unseenReplies(listOf(p), arrived, now = 600_000, working = true))
    }

    @Test
    fun aSlashCommandRunAtTheEndOfTheTurnIsItsArrival() {
        val p = pendingReply(7, "/compact keep the plan", 0, now = 0, items = items)
        val ran = items + Item.Notice("cmd:0", NoticeKind.Command, "/compact keep the plan")
        assertEquals(emptyList(), unseenReplies(listOf(p), ran, now = 1_000, working = true))
    }

    @Test
    fun repliesArriveInTheOrderTheyWereSentEachTakingOnePrompt() {
        // Two replies queued while Claude works; the first is written differently, the second as sent.
        val a = pendingReply(8, "[File #1: notes.pdf] read this", 0, now = 0, items = items)
        val b = pendingReply(9, "then summarise it", 0, now = 1, items = items)
        // Only the first was taken so far: it goes, the second still waits.
        val first = withPrompts("/tmp/up/notes.pdf read this")
        val left = unseenReplies(listOf(a, b), first, now = 2, working = true)
        assertEquals(listOf(b.id), left.map { it.id })
        // And keeps waiting: the first one's prompt is not taken twice.
        assertEquals(listOf(b.id), unseenReplies(left, first, now = 3, working = true).map { it.id })
        assertEquals(emptyList(), unseenReplies(left, withPrompts("/tmp/up/notes.pdf read this", "then summarise it"), now = 4, working = true))
        // A row with the second's words goes to the second even if it comes first.
        val swapped = withPrompts("then summarise it")
        assertEquals(listOf(a.id), unseenReplies(listOf(a, b), swapped, now = 2, working = true).map { it.id })
        // The same words twice: one row each.
        val c = pendingReply(10, "yes", 0, now = 0, items = items)
        val d = pendingReply(11, "yes", 0, now = 1, items = items)
        assertEquals(listOf(d.id), unseenReplies(listOf(c, d), withPrompts("yes"), now = 2, working = true).map { it.id })
    }

    @Test
    fun onlyAPersonsPromptAfterTheReplyCountsAsItsArrival() {
        val p = pendingReply(12, "ship it", 0, now = 0, items = items)
        // Older rows paged in above, Claude's words, tool calls and notes are not the reply.
        val older = listOf(Item.UserText("old:0", "an older prompt", 0, null, "old"))
        val more = older + items + listOf(
            Item.AssistantText("a:0", "On it.", false),
            Item.Notice("n:0", NoticeKind.TaskNote, "check-in"),
            Item.UserText("h:0", "Another agent's words", 0, null, "", person = false),
        )
        assertEquals(listOf(p), unseenReplies(listOf(p), more, now = 600_000, working = true))
        // Sent before the transcript loaded: nothing to tell new rows from old by, so its words decide.
        val early = pendingReply(13, "ship it", 0, now = 0, items = emptyList())
        assertEquals(listOf(early), unseenReplies(listOf(early), withPrompts("ship it now"), now = 600_000, working = true))
    }
}
