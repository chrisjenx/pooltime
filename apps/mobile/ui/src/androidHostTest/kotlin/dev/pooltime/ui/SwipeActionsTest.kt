package dev.pooltime.ui

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.material3.Text
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performTouchInput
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

    private fun show() = rule.setContent {
        KoinApplicationPreview(application = { modules(FakeFleet.module()) }) {
        PooltimeTheme(ThemeMode.Light) {
            SwipeActions(
                session,
                // What the list does: the row shows the flipped pin at once.
                onPin = { s -> pins += !s.pinned; session = s.copy(pinned = !s.pinned) },
            ) { Text(session.name, Modifier.fillMaxWidth().height(64.dp).testTag(ROW)) }
        }
        }
    }

    /** Frame by frame, not waitForIdle: with the bug the row never goes idle. */
    private fun settle() {
        repeat(180) { rule.mainClock.advanceTimeByFrame() }
    }

    private fun swipeRowRight() {
        rule.mainClock.autoAdvance = false
        rule.onNodeWithTag(ROW).performTouchInput { swipeRight() }
        settle()
    }

    @Test
    fun aSwipeRightPinsOnceThenUnpinsOnce() {
        show()
        swipeRowRight()
        assertEquals("one swipe, one pin", listOf(true), pins)
        assertTrue(session.pinned)

        swipeRowRight()
        assertEquals("the second swipe unpins, once", listOf(true, false), pins)
        assertTrue(!session.pinned)
    }

    /**
     * A left swipe stopped the session, and it was too easy to do by accident. Now the row does not
     * move left at all: no red "Stop" under the finger, and nothing runs when it lets go (the row
     * has no stop action to run; stopping is in the long-press menu and the session's own menu).
     */
    @Test
    fun aSwipeLeftDoesNothing() {
        show()
        rule.mainClock.autoAdvance = false
        val before = rule.onNodeWithTag(ROW).getUnclippedBoundsInRoot().left
        rule.onNodeWithTag(ROW).performTouchInput {
            down(centerRight - Offset(8f, 0f))
            moveBy(Offset(-width * 0.6f, 0f))
        }
        settle()
        rule.onNodeWithText("Stop").assertDoesNotExist()
        assertEquals("the row stays put", before, rule.onNodeWithTag(ROW).getUnclippedBoundsInRoot().left)
        rule.onNodeWithTag(ROW).performTouchInput { up() }
        settle()
        assertTrue(pins.isEmpty())
        assertTrue(!session.pinned)
    }

    private companion object {
        const val ROW = "row"
    }
}
