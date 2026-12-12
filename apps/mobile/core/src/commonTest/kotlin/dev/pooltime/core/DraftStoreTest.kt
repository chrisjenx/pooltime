package dev.pooltime.core

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.DraftStore
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlin.test.Test
import kotlin.test.assertEquals

class DraftStoreTest {
    @Test
    fun a_draft_is_written_after_a_pause_and_read_back_by_a_new_store() = runTest {
        val driver = testDriver()
        val store = DraftStore(driver, backgroundScope, debounceMs = 300, clock = { 1L })
        store.update("session:a", Draft("hello"))
        store.update("session:a", Draft("hello world", listOf(DraftImage(1, "png", "AAAA"))))
        advanceTimeBy(100)
        runCurrent()
        // Not written yet: a typing burst writes once.
        assertEquals(Draft(), DraftStore(driver, backgroundScope).load("session:a"))
        advanceTimeBy(300)
        runCurrent()
        // A new store over the same database (the app after process death) gets it back.
        assertEquals(Draft("hello world", listOf(DraftImage(1, "png", "AAAA"))), DraftStore(driver, backgroundScope).load("session:a"))
    }

    @Test
    fun load_sees_a_pending_write_and_flush_writes_it_now() = runTest {
        val driver = testDriver()
        val store = DraftStore(driver, backgroundScope, debounceMs = 300)
        store.update("chat:c", Draft("typing"))
        assertEquals(Draft("typing"), store.load("chat:c"))
        store.flush()
        assertEquals(Draft("typing"), DraftStore(driver, backgroundScope).load("chat:c"))
    }

    @Test
    fun clear_deletes_it_and_cancels_a_pending_write() = runTest {
        val driver = testDriver()
        val store = DraftStore(driver, backgroundScope, debounceMs = 300)
        store.update("new-session", Draft("x"))
        store.flush()
        store.update("new-session", Draft("xy"))
        store.clear("new-session")
        advanceTimeBy(1_000)
        runCurrent()
        assertEquals(Draft(), DraftStore(driver, backgroundScope).load("new-session"))
    }

    @Test
    fun an_empty_draft_is_not_kept() = runTest {
        val driver = testDriver()
        val store = DraftStore(driver, backgroundScope, debounceMs = 0)
        store.update("chat:c", Draft("x"))
        store.flush()
        store.update("chat:c", Draft("  "))
        store.flush()
        assertEquals(emptyList(), store.keys())
    }

    @Test
    fun drafts_are_separate_per_key() = runTest {
        val store = DraftStore(testDriver(), backgroundScope, debounceMs = 0)
        store.update("session:a", Draft("a"))
        store.update("session:b", Draft("b"))
        store.flush()
        assertEquals("a", store.load("session:a").text)
        assertEquals("b", store.load("session:b").text)
    }
}
