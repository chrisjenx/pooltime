package dev.pooltime.ui

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Text
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfo
import androidx.compose.material3.adaptive.layout.AnimatedPane
import androidx.compose.material3.adaptive.layout.ListDetailPaneScaffold
import androidx.compose.material3.adaptive.layout.ListDetailPaneScaffoldDefaults
import androidx.compose.material3.adaptive.layout.ListDetailPaneScaffoldRole
import androidx.compose.material3.adaptive.layout.ThreePaneScaffoldDestinationItem
import androidx.compose.material3.adaptive.layout.calculatePaneScaffoldDirective
import androidx.compose.material3.adaptive.layout.calculateThreePaneScaffoldValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipe
import androidx.compose.ui.test.doubleClick
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.width
import androidx.compose.ui.unit.height
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.repo.PaneSplit
import dev.pooltime.core.repo.PaneWidthStore
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.ui.components.PANE_HANDLE_TAG
import dev.pooltime.ui.components.PaneHandleTouchTarget
import dev.pooltime.ui.components.rememberResizableSplit
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** The handle between the list and the detail pane on an unfolded foldable (about 840 dp wide). */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w840dp-h900dp-xhdpi")
class PaneHandleTest {
    @get:Rule
    val rule = createComposeRule()

    private val prefs = Preferences(MemoryStore())
    private val store = PaneWidthStore(prefs)

    private fun show() = rule.setContent {
        PooltimeTheme(ThemeMode.Light) {
            val split = rememberResizableSplit(store)
            val info = currentWindowAdaptiveInfo()
            ListDetailPaneScaffold(
                directive = calculatePaneScaffoldDirective(info),
                value = calculateThreePaneScaffoldValue(
                    2,
                    ListDetailPaneScaffoldDefaults.adaptStrategies(),
                    ThreePaneScaffoldDestinationItem<Any>(ListDetailPaneScaffoldRole.Detail),
                ),
                listPane = { AnimatedPane { Box(Modifier.fillMaxSize().testTag("list")) { Text("Sessions") } } },
                detailPane = { AnimatedPane { Box(Modifier.fillMaxSize().testTag("detail")) { Text("Conversation") } } },
                paneExpansionDragHandle = split.handle,
                paneExpansionState = split.state,
            )
        }
    }

    private fun listWidth() = rule.onNodeWithTag("list").getUnclippedBoundsInRoot().width.value

    @Test
    fun handleIsShownWithA48dpTouchTarget() {
        show()
        val handle = rule.onNodeWithTag(PANE_HANDLE_TAG).getUnclippedBoundsInRoot()
        assertTrue("handle ${handle.width} wide", handle.width >= PaneHandleTouchTarget)
        assertTrue(handle.height >= PaneHandleTouchTarget)
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/pane-handle.png")
    }

    @Test
    fun dragIsClampedSavedAndDoubleTapResets() {
        show()
        val default = listWidth()
        val bucket = PaneSplit.bucket(840f, 900f, tabletop = false)
        // Far to the left: the list stops at its minimum.
        rule.onNodeWithTag(PANE_HANDLE_TAG).performTouchInput { swipe(center, Offset(-2000f, center.y), 400) }
        rule.mainClock.advanceTimeBy(2000)
        rule.waitForIdle()
        assertEquals(PaneSplit.MIN_LIST_DP, listWidth(), 2f)
        val saved = store.get(bucket)
        assertNotNull(saved)
        assertEquals(PaneSplit.MIN_LIST_DP, saved!!, 2f)
        // Far to the right: the detail keeps its minimum.
        rule.onNodeWithTag(PANE_HANDLE_TAG).performTouchInput { swipe(center, Offset(center.x + 4000f, center.y), 400) }
        rule.mainClock.advanceTimeBy(2000)
        rule.waitForIdle()
        val max = PaneSplit.clampListWidth(10_000f, 840f, 24f)
        assertEquals(max, listWidth(), 2f)
        // Double tap: the default split, and nothing saved.
        rule.onNodeWithTag(PANE_HANDLE_TAG).performTouchInput { doubleClick() }
        rule.mainClock.advanceTimeBy(2000)
        rule.waitForIdle()
        assertEquals(default, listWidth(), 2f)
        assertNull(store.get(bucket))
    }

    @Test
    fun aSavedWidthIsRestored() {
        store.set(PaneSplit.bucket(840f, 900f, tabletop = false), 300f)
        show()
        rule.waitForIdle()
        assertEquals(300f, listWidth(), 2f)
    }
}
