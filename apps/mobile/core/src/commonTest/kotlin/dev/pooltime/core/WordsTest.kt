package dev.pooltime.core

import dev.pooltime.core.board.quoted
import kotlin.test.Test
import kotlin.test.assertEquals

class WordsTest {
    @Test
    fun aQuoteIsCutBetweenCharacters() {
        assertEquals("“Yes”", quoted("Yes"))
        assertEquals("“Yes…”", quoted("Yes\nbut later"))
        // The emoji at the cut goes whole: half of it shows as a broken character.
        assertEquals("“${"a".repeat(46)}…”", quoted("a".repeat(46) + "😀 and more"))
    }
}
