package dev.pooltime.core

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
}
