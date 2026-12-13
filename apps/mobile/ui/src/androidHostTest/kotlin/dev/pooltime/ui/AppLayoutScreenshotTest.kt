package dev.pooltime.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.navigation3.runtime.entryProvider
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.nav.NavState
import dev.pooltime.core.nav.Route
import dev.pooltime.core.nav.Tab
import dev.pooltime.core.repo.PaneWidthStore
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.sessions.stateLabel
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.ui.components.SessionColorMark
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.rememberResizableSplit
import dev.pooltime.ui.components.stateColor
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.theme.PooltimeTheme
import dev.pooltime.ui.theme.Spacing
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * The app's chrome with the real session list over [FakeFleet]: the tab switcher under the list
 * (no rail), the session rows, and their colours, on a phone and on an unfolded foldable, in both
 * themes. The open session is a stand-in with the detail screen's header. Screenshots are written
 * to `ui/build/outputs/roborazzi/layout/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35])
class AppLayoutScreenshotTest {
    @get:Rule
    val rule = createComposeRule()

    private var nav by mutableStateOf(NavState())
    private val sessions = FakeFleet.sessions()
    private val longTitle = sessions[0].name

    private fun show(start: NavState = NavState(), theme: ThemeMode = ThemeMode.Light) {
        nav = start
        rule.setContent {
            PooltimeTheme(theme) {
                KoinApplicationPreview(application = { modules(FakeFleet.module()) }) {
                    // As the app: the window behind the panes is the background (the gap between them too).
                    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
                        AppNavDisplay(
                            nav = nav,
                            onBack = { nav.back()?.let { nav = it } },
                            split = rememberResizableSplit(PaneWidthStore(Preferences(MemoryStore()))),
                            provider = entryProvider {
                                entry<Route.Sessions>(metadata = Panes.sessions) {
                                    TabFrame(Tab.Sessions, { nav = nav.select(it) }, needsInput = 1) {
                                        SessionsScreen(selectedId = nav.openSessionId, onOpen = { nav = nav.navigate(Route.Session(it.sessionId)) }, onNew = {}, onSettings = {})
                                    }
                                }
                                entry<Route.Session>(metadata = Panes.session) { r -> DetailStandIn(r.id) }
                                entry<Route.Chats>(metadata = Panes.chats) { TabFrame(Tab.Chat, { nav = nav.select(it) }, needsInput = 1) { Text("chat list") } }
                                entry<Route.Pool> { TabFrame(Tab.Pool, { nav = nav.select(it) }, needsInput = 1) { Text("pool") } }
                            },
                        )
                    }
                }
            }
        }
        rule.mainClock.advanceTimeBy(2_000)
        rule.waitForIdle()
    }

    /** The open session: the detail screen's header (colour, name, state line) over an empty body. */
    @androidx.compose.runtime.Composable
    private fun DetailStandIn(id: String) {
        val s = sessions.first { it.sessionId == id }
        Scaffold(
            topBar = {
                TopAppBar(
                    title = {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            SessionColorMark(s, Modifier.padding(end = Spacing.s), height = 32.dp)
                            Column {
                                Text(s.name, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                Text(stateLabel(s) + " · " + s.machine, style = MaterialTheme.typography.labelMedium, color = stateColor(s), maxLines = 1)
                            }
                        }
                    },
                    navigationIcon = { IconButton(onClick = {}) { Icon(Icons.Default.ArrowBack, "Back") } },
                    expandedHeight = barHeight(),
                    colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
                )
            },
        ) { pad -> Box(Modifier.padding(pad).fillMaxSize()) }
    }

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/layout/$name.png")

    private fun lineCount(text: String): Int {
        val layouts = mutableListOf<TextLayoutResult>()
        rule.onNodeWithText(text, useUnmergedTree = true).fetchSemanticsNode().config[SemanticsActions.GetTextLayoutResult].action?.invoke(layouts)
        return layouts.first().lineCount
    }

    private val open = NavState().navigate(Route.Session(sessions[1].sessionId))

    // Phone (a foldable folded): the switcher is the list's bottom bar.

    @Test
    @Config(qualifiers = "w411dp-h914dp-xxhdpi")
    fun phoneLight() {
        show()
        rule.onNodeWithTag(TAB_BAR).assertIsDisplayed()
        rule.onNodeWithContentDescription("1 needs input", useUnmergedTree = true).assertExists()
        shot("phone-light")
    }

    @Test
    @Config(qualifiers = "w411dp-h914dp-xxhdpi")
    fun phoneDark() {
        show(theme = ThemeMode.Dark)
        shot("phone-dark")
    }

    @Test
    @Config(qualifiers = "w411dp-h914dp-xxhdpi")
    fun phoneHidesTheSwitcherOverASession() {
        show(open)
        rule.onNodeWithTag(TAB_BAR).assertDoesNotExist()
    }

    // Unfolded: no rail; the switcher sits under the list pane only.

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedLight() {
        show(open)
        val bar = rule.onNodeWithTag(TAB_BAR).assertIsDisplayed().getUnclippedBoundsInRoot()
        val title = rule.onNodeWithText(longTitle, useUnmergedTree = true).getUnclippedBoundsInRoot()
        // The open session's name: its row in the list and the detail's header beside it.
        assertEquals(2, rule.onAllNodesWithText(sessions[1].name, useUnmergedTree = true).fetchSemanticsNodes().size)
        assertTrue("the list starts at the window's edge, no rail: $title", title.left < 48.dp)
        assertTrue("the switcher starts at the edge: $bar", bar.left == 0.dp)
        assertTrue("the switcher stays under the list pane: $bar", bar.right < 851.dp / 2 + 48.dp)
        shot("unfolded-light")
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi")
    fun unfoldedDark() {
        show(open, ThemeMode.Dark)
        shot("unfolded-dark")
    }

    @Test
    @Config(qualifiers = "w851dp-h882dp-xhdpi", fontScale = 2.0f)
    fun unfoldedLongTitlesAtFontScale2() {
        show(open)
        assertEquals("a long title wraps to two lines in the pane", 2, lineCount(longTitle))
        shot("unfolded-fs2")
    }

    @Test
    @Config(qualifiers = "w891dp-h411dp-xxhdpi")
    fun landscapePhone() {
        show(open)
        rule.onNodeWithTag(TAB_BAR).assertIsDisplayed()
        shot("landscape-light")
    }

    // Long titles on a compact phone: the name gets the row's whole width and two lines.

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi")
    fun longTitlesAtFontScale1() {
        show()
        val title = rule.onNodeWithText(longTitle, useUnmergedTree = true).getUnclippedBoundsInRoot()
        // The text column runs from 40 dp to 16 dp short of the edge: nothing beside the title.
        assertTrue("the title has the row's width: $title", title.right >= 360.dp - 16.dp - 24.dp)
        assertEquals("a long title shows on two lines", 2, lineCount(longTitle))
        // Compact: a row with a one-line title and summary is no taller than before (about 90 dp).
        val short = rule.onNodeWithText("Release notes", useUnmergedTree = true).getUnclippedBoundsInRoot()
        assertTrue("a short title is one line: $short", short.bottom - short.top <= 32.dp)
        shot("phone360-fs1")
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-xxhdpi", fontScale = 2.0f)
    fun longTitlesAtFontScale2() {
        show()
        assertEquals("a long title shows on two lines at font scale 2", 2, lineCount(longTitle))
        rule.onNodeWithTag(TAB_BAR).assertIsDisplayed()
        shot("phone360-fs2")
    }
}
