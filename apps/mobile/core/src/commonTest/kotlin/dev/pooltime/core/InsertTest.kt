package dev.pooltime.core

import dev.pooltime.core.drafts.Inserted
import dev.pooltime.core.drafts.insertOnOwnLine
import dev.pooltime.core.drafts.removeOwnLine
import kotlin.test.Test
import kotlin.test.assertEquals

class InsertTest {
    private val tag = "[Image #1]"

    @Test
    fun anImageGoesOnItsOwnLineAtTheCursor() {
        // Empty composer.
        assertEquals(Inserted(tag, tag.length), insertOnOwnLine("", 0, 0, tag))
        // At the end of a line of text: a break before, none after.
        assertEquals(Inserted("Look\n$tag", 5 + tag.length), insertOnOwnLine("Look ", 5, 5, tag))
        // Mid-line: breaks both sides, the spaces at the cut go, the cursor goes to the next line.
        val mid = insertOnOwnLine("Look at this and fix", 12, 12, tag)
        assertEquals("Look at this\n$tag\nand fix", mid.text)
        assertEquals("Look at this\n$tag\n".length, mid.cursor)
        // At the start of a line: no break before.
        assertEquals("a\n$tag\nb", insertOnOwnLine("a\nb", 2, 2, tag).text)
        // Already on an empty line: nothing extra.
        assertEquals("a\n$tag\nb", insertOnOwnLine("a\n\nb", 2, 2, tag).text)
        // At the very start of text.
        assertEquals("$tag\nhello", insertOnOwnLine("hello", 0, 0, tag).text)
    }

    @Test
    fun aSelectionIsReplacedAndBadPositionsMeanTheEnd() {
        assertEquals("Use\n$tag\none", insertOnOwnLine("Use THIS one", 4, 8, tag).text)
        assertEquals("text\n$tag", insertOnOwnLine("text", -1, -1, tag).text)
        assertEquals("text\n$tag", insertOnOwnLine("text", 99, 99, tag).text)
    }

    @Test
    fun twoImagesInARowStackUnderEachOther() {
        val one = insertOnOwnLine("Compare", 7, 7, "[Image #1]")
        val two = insertOnOwnLine(one.text, one.cursor, one.cursor, "[Image #2]")
        assertEquals("Compare\n[Image #1]\n[Image #2]", two.text)
    }

    @Test
    fun removingATagTakesItsLine() {
        assertEquals(Inserted("a\nb", 2), removeOwnLine("a\n$tag\nb", tag, 2 + tag.length + 1))
        assertEquals(Inserted("a", 1), removeOwnLine("a\n$tag", tag, 1))
        assertEquals("look at that", removeOwnLine("look at $tag that", tag, 0).text)
        assertEquals(Inserted("x", 1), removeOwnLine("x", tag, 5))
    }
}
