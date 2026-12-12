package dev.pooltime.core

import dev.pooltime.core.repo.PaneSplit
import dev.pooltime.core.repo.PaneWidthStore
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class PaneSplitTest {
    @Test
    fun listWidthIsClampedBetweenItsMinimumAndRoomForTheDetail() {
        // An unfolded foldable, about 840 dp wide with a 24 dp gap.
        assertEquals(PaneSplit.MIN_LIST_DP, PaneSplit.clampListWidth(100f, 840f, 24f))
        assertEquals(400f, PaneSplit.clampListWidth(400f, 840f, 24f))
        // The detail keeps 320 dp: 840 - 24 - 320 = 496.
        assertEquals(496f, PaneSplit.clampListWidth(800f, 840f, 24f))
    }

    @Test
    fun aWideWindowCapsTheListAtItsShareOfTheWidth() {
        assertEquals(1280f * PaneSplit.MAX_LIST_FRACTION, PaneSplit.clampListWidth(1200f, 1280f, 24f))
    }

    @Test
    fun aWindowTooNarrowForBothMinimumsSplitsInHalf() {
        assertEquals(238f, PaneSplit.clampListWidth(300f, 500f, 24f))
    }

    @Test
    fun bucketsSeparateSizeClassesAndPostures() {
        assertEquals("medium", PaneSplit.bucket(673f, 841f, tabletop = false))
        assertEquals("expanded", PaneSplit.bucket(900f, 700f, tabletop = false))
        assertEquals("expanded-short", PaneSplit.bucket(915f, 412f, tabletop = false))
        assertEquals("expanded-tabletop", PaneSplit.bucket(900f, 700f, tabletop = true))
        assertEquals("large", PaneSplit.bucket(1280f, 800f, tabletop = false))
    }

    @Test
    fun widthsAreSavedPerBucketAndCleared() {
        val prefs = Preferences(MemoryStore())
        val store = PaneWidthStore(prefs)
        assertNull(store.get("medium"))
        store.set("medium", 312.5f)
        store.set("expanded", 400f)
        assertEquals(312.5f, store.get("medium"))
        assertEquals(400f, PaneWidthStore(prefs).get("expanded"))
        store.clear("medium")
        assertNull(store.get("medium"))
        assertEquals(400f, store.get("expanded"))
        prefs.set("pane.list.large", "garbage")
        assertNull(store.get("large"))
    }
}
