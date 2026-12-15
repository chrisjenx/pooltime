package dev.pooltime.ui

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.material3.Text
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeRight
import androidx.compose.ui.unit.dp
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.screens.SwipeActions
import dev.pooltime.ui.theme.PooltimeTheme
import org.koin.compose.KoinApplicationPreview
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * One swipe is one action. The list applies a pin at once (optimistic) while the row is still
 * springing back, and it stays in place (the list is frozen under the finger), so the row
 * recomposes with the changed session mid-swipe. That must not run the action again: it used to
 * pin, unpin, pin… for as long as each new reset animation cancelled the last.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class SwipeActionsTest {
    @get:Rule
    val rule = createComposeRule()

    private var session by mutableStateOf(FakeFleet.sessions().first().copy(pinned = false))
    private val pins = mutableListOf<Boolean>()
    private var stops = 0

    private fun show() = rule.setContent {
        KoinApplicationPreview(application = { modules(FakeFleet.module()) }) {
        PooltimeTheme(ThemeMode.Light) {
            SwipeActions(
                session,
                // What the list does: the row shows the flipped pin at once.
                onPin = { s -> pins += !s.pinned; session = s.copy(pinned = !s.pinned) },
                onStop = { s -> stops++; session = s.copy(finishedAt = (s.finishedAt ?: 0) + 1) },
            ) { Text(session.name, Modifier.fillMaxWidth().height(64.dp).testTag(ROW)) }
        }
        }
    }

    /** Frame by frame, not waitForIdle: with the bug the row never goes idle. */
    private fun settle() {
        repeat(180) { rule.mainClock.advanceTimeByFrame() }
    }

    private fun swipe(right: Boolean) {
        rule.mainClock.autoAdvance = false
        rule.onNodeWithTag(ROW).performTouchInput { if (right) swipeRight() else swipeLeft() }
        settle()
    }

    @Test
    fun aSwipeRightPinsOnceThenUnpinsOnce() {
        show()
        swipe(right = true)
        assertEquals("one swipe, one pin", listOf(true), pins)
        assertTrue(session.pinned)

        swipe(right = true)
        assertEquals("the second swipe unpins, once", listOf(true, false), pins)
        assertTrue(!session.pinned)
    }

    @Test
    fun aSwipeLeftStopsOnce() {
        show()
        swipe(right = false)
        assertEquals(1, stops)
        assertTrue(pins.isEmpty())
    }

    private companion object {
        const val ROW = "row"
    }
}
