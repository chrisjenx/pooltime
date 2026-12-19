package dev.pooltime.core

import dev.pooltime.core.fixtures.Fixtures
import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.Compaction
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.proto.TranscriptPage
import dev.pooltime.core.transcript.Item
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
    }
}
