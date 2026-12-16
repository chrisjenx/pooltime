package dev.pooltime.core

import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.tunnel.BrowserWebData
import kotlin.test.Test
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** The in-app browser's cookies and storage belong to one machine at a time. */
class BrowserWebDataTest {
    @Test
    fun another_machines_page_starts_from_clean_web_data() {
        val web = BrowserWebData(Preferences(MemoryStore()))
        // Not known whose data the browser holds: clear.
        assertTrue(web.needsClear("laptop"))
        web.cleared("laptop")
        assertFalse(web.needsClear("laptop"), "the same machine keeps its cookies")
        // Every machine's pages are on 127.0.0.1:<port>: another machine must not see them.
        assertTrue(web.needsClear("mini"))
        // Until the clear is done, the old machine's data is still there.
        assertTrue(web.needsClear("mini"))
        web.cleared("mini")
        assertFalse(web.needsClear("mini"))
        assertTrue(web.needsClear("laptop"))
    }
}
