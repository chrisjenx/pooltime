package dev.pooltime.core

import dev.pooltime.core.util.relativeFileLink
import dev.pooltime.core.util.webLink
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class LinksTest {
    @Test
    fun only_web_links_open() {
        assertEquals("https://github.com/example/app/pull/1", webLink("https://github.com/example/app/pull/1"))
        assertEquals("HTTP://example.com/a", webLink(" HTTP://example.com/a "))
        assertNull(webLink("javascript:alert(1)"))
        assertNull(webLink("intent://scan#Intent;scheme=zxing;end"))
        assertNull(webLink("file:///etc/passwd"))
        assertNull(webLink("pooltime://join/ptj1.x"))
        assertNull(webLink("tel:123"))
        assertNull(webLink("https:example.com"))
        assertNull(webLink("https://exa mple.com"))
        assertNull(webLink("relative/path"))
    }

    @Test
    fun relative_links_resolve_next_to_the_viewed_file() {
        val f = "/Users/me/src/app/README.md"
        assertEquals("/Users/me/src/app/docs/screens/login.png", relativeFileLink(f, "docs/screens/login.png"))
        assertEquals("/Users/me/src/notes.md", relativeFileLink(f, "../notes.md#next"))
        assertEquals("/Users/me/src/app/a b.md", relativeFileLink(f, "./a%20b.md"))
        assertEquals(null, relativeFileLink(f, "https://example.com/a"))
        assertEquals(null, relativeFileLink(f, "mailto:user@example.com"))
        assertEquals(null, relativeFileLink(f, "/etc/hosts"))
        assertEquals(null, relativeFileLink(f, "#section"))
    }
}
