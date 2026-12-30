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
}
