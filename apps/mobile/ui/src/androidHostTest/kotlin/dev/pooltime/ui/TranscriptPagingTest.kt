package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToIndex
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.screens.transcript.TranscriptList
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * Paging back through a long conversation: at the top, pages keep loading (without scrolling away
 * and back) until the reader is no longer near the oldest row or the start is reached, and the row
 * being read stays where it was as older rows land above it. Synthetic rows only.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class TranscriptPagingTest {
    @get:Rule
    val rule = createComposeRule()

    /** A server with [total] messages, of which the newest from [from] are loaded. */
    private class Fake(val total: Int, var from: Int, val page: Int) {
        var loads = 0
        var fail = false

        fun ui(loading: Boolean = false, error: String? = null, olderLoads: Int = 0): TranscriptUi {
            val items = (from until total).map { Item.AssistantText("m$it", "Message $it", false) }
            return TranscriptUi(
                items = items,
                rows = groupTools(items),
                loaded = true,
                canLoadOlder = from > 0,
                loadingOlder = loading,
                olderError = error,
                olderLoads = olderLoads,
            )
        }
    }

    private fun showList(fake: Fake, landAtOnce: Boolean): () -> Unit {
        var ui by mutableStateOf(fake.ui())
        var pending = false
        var landed = 0
        val land = {
            if (pending) {
                pending = false
                landed++
                if (fake.fail) {
                    ui = fake.ui(error = "Server not reachable", olderLoads = landed)
                } else {
                    fake.from = maxOf(0, fake.from - fake.page)
                    ui = fake.ui(olderLoads = landed)
                }
            }
        }
        val load = {
            fake.loads++
            pending = true
            ui = ui.copy(loadingOlder = true)
            if (landAtOnce) land()
        }
        val retry = {
            fake.fail = false
            ui = ui.copy(olderError = null)
            load()
        }
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                Box(Modifier.fillMaxSize()) {
                    TranscriptList(ui, LinkHandler { }, { load() }, {}, Modifier.fillMaxSize(), onRetryOlder = { retry() })
                }
            }
        }
        return { rule.runOnIdle { land() } }
    }

    private fun settle(land: () -> Unit, times: Int = 12) = repeat(times) {
        land()
        rule.waitForIdle()
    }

    @Test
    fun atTheTopPagesKeepLoadingUntilTheReaderIsAwayFromTheOldestRow() {
        // Pages smaller than the prefetch distance: one page alone does not fill it.
        val fake = Fake(total = 200, from = 170, page = 3)
        val land = showList(fake, landAtOnce = false)
        rule.onNode(hasScrollAction()).performScrollToIndex(0)
        settle(land)
        // More than one page loaded without any scrolling, then it stopped (not the whole history).
        assertTrue("pages loaded: ${fake.loads}", fake.loads >= 2)
        assertTrue("stops once filled: from=${fake.from}", fake.from > 0)
        val loads = fake.loads
        settle(land)
        assertEquals("no more requests while nothing moves", loads, fake.loads)
        // The row the reader was at stays on screen: older rows went in above it.
        rule.onNodeWithText("Message 170").assertIsDisplayed()
    }

    @Test
    fun aPageThatLandsAtOnceStillLeadsToTheNextOne() {
        val fake = Fake(total = 200, from = 170, page = 2)
        val land = showList(fake, landAtOnce = true)
        rule.onNode(hasScrollAction()).performScrollToIndex(0)
        settle(land)
        assertTrue("pages loaded: ${fake.loads}", fake.loads >= 2)
        rule.onNodeWithText("Message 170").assertIsDisplayed()
    }

    @Test
    fun itStopsAtTheStartOfTheSession() {
        val fake = Fake(total = 30, from = 20, page = 50)
        val land = showList(fake, landAtOnce = false)
        rule.onNode(hasScrollAction()).performScrollToIndex(0)
        settle(land)
        assertEquals(1, fake.loads)
        assertEquals(0, fake.from)
        rule.onNode(hasScrollAction()).performScrollToIndex(0)
        rule.onNodeWithText("Start of the session").assertIsDisplayed()
        settle(land)
        assertEquals(1, fake.loads)
    }

    @Test
    fun aFailedPageShowsRetryAndDoesNotHammer() {
        val fake = Fake(total = 200, from = 170, page = 20).apply { fail = true }
        val land = showList(fake, landAtOnce = false)
        rule.onNode(hasScrollAction()).performScrollToIndex(0)
        settle(land)
        assertEquals(1, fake.loads)
        rule.onNodeWithText("Couldn't load earlier messages", substring = true).assertIsDisplayed()
        rule.onNodeWithText("Retry").performClick()
        settle(land)
        assertTrue(fake.loads >= 2)
        assertTrue("a page came after Retry: from=${fake.from}", fake.from <= 150)
    }
}
