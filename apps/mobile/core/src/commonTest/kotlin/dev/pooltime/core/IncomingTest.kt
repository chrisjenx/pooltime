package dev.pooltime.core

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class IncomingTest {
    @Test
    fun shortcuts_parse_to_targets() {
        assertEquals(NewTarget.Session, Incoming.parseNew("pooltime://new/session"))
        assertEquals(NewTarget.Chat, Incoming.parseNew("pooltime://new/chat/?from=shortcut"))
        assertNull(Incoming.parseNew("pooltime://new/other"))
        assertNull(Incoming.parseNew("pooltime://session/abc"))
        assertNull(Incoming.parseNew("https://new/session"))
    }

    @Test
    fun shared_text_joins_subject_and_text_once() {
        assertEquals("A page\nhttps://example.com/a", sharedText("A page", "https://example.com/a"))
        assertEquals("https://example.com/a", sharedText("https://example.com/a", " https://example.com/a "))
        assertEquals("", sharedText(null, "  "))
    }

    @Test
    fun an_empty_share_is_ignored_and_long_text_is_cut() {
        Incoming.consumeShared()
        Incoming.share(Shared("  "))
        assertNull(Incoming.shared.value)
        Incoming.share(Shared("x".repeat(Incoming.MAX_SHARED_TEXT + 10)))
        assertEquals(Incoming.MAX_SHARED_TEXT, Incoming.shared.value!!.text.length)
        Incoming.consumeShared()
    }

    @Test
    fun a_share_goes_under_the_draft_with_images_numbered_on() {
        val d = Draft("half typed [Image #1]", listOf(DraftImage(1, "jpg", "AAA")))
        val placed = d.withShared(Shared("https://example.com/a", listOf(sharedJpeg("BBB", 1), sharedJpeg("CCC", 2))), session = true)
        assertEquals("half typed [Image #1]\n\nhttps://example.com/a\n\n[Image #2] [Image #3]", placed.text)
        assertEquals(listOf(1, 2, 3), placed.images.map { it.id })
        assertEquals(listOf("jpg", "jpg", "jpg"), placed.images.map { it.type })
        val chat = Draft().withShared(Shared("text", listOf(sharedJpeg("BBB", 1))), session = false)
        assertEquals("text", chat.text)
        assertEquals("image/jpeg", chat.images.single().type)
    }

    @Test
    fun a_shared_file_over_the_cap_is_refused() {
        fun source(size: Int): (ByteArray) -> Int {
            var left = size
            return { buf -> if (left == 0) -1 else minOf(left, buf.size).also { left -= it } }
        }
        assertEquals(100_000, readCapped(200_000, source(100_000))!!.size)
        assertEquals(200_000, readCapped(200_000, source(200_000))!!.size)
        assertNull(readCapped(200_000, source(200_001)))
        assertEquals(0, readCapped(10, source(0))!!.size)
    }
}
