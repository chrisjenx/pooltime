package dev.pooltime.ui

import androidx.activity.BackEventCompat
import androidx.activity.ComponentActivity
import androidx.compose.material3.Text
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.navigation3.runtime.entryProvider
import dev.pooltime.core.nav.NavState
import dev.pooltime.core.nav.Route
import dev.pooltime.core.nav.Tab
import dev.pooltime.core.repo.PaneWidthStore
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.store.MemoryStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.ui.components.rememberResizableSplit
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * System back (the button and the predictive gesture) through the app's real [AppNavDisplay], its
 * pane metadata and [NavState], with stand-in screens. "Left the app" is the activity finishing:
 * the system's default when nothing in the app takes the back event.
 */
@GraphicsMode(GraphicsMode.Mode.NATIVE)
abstract class BackNavigationHarness {
    @get:Rule
    val rule = createAndroidComposeRule<ComponentActivity>()

    var nav by mutableStateOf(NavState())

    fun show(start: NavState) {
        nav = start
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                AppNavDisplay(
                    nav = nav,
                    onBack = { nav.back()?.let { nav = it } },
                    split = rememberResizableSplit(PaneWidthStore(Preferences(MemoryStore()))),
                    provider = entryProvider {
                        entry<Route.Sessions>(metadata = Panes.sessions) { Text("session list") }
                        entry<Route.Session>(metadata = Panes.session) { Text("session ${it.id}") }
                        entry<Route.File>(metadata = Panes.file) { Text("file ${it.path}") }
                        entry<Route.Settings> { Text("settings") }
                        entry<Route.Chats>(metadata = Panes.chats) { Text("chat list") }
                        entry<Route.Chat>(metadata = Panes.chat) { Text("chat ${it.id}") }
                        entry<Route.Pool> { Text("pool") }
                        entry<Route.NewSession> { Text("new session") }
                    },
                )
            }
        }
        settle()
    }

    private fun settle() {
        rule.mainClock.advanceTimeBy(2_000)
        rule.waitForIdle()
    }

    fun pressBack() {
        rule.runOnUiThread { rule.activity.onBackPressedDispatcher.onBackPressed() }
        settle()
    }

    /** A predictive back swipe from the left edge, released past the middle. */
    fun swipeBack() {
        val d = rule.activity.onBackPressedDispatcher
        rule.runOnUiThread { d.dispatchOnBackStarted(BackEventCompat(0f, 800f, 0f, BackEventCompat.EDGE_LEFT)) }
        rule.mainClock.advanceTimeBy(100)
        for (p in listOf(0.2f, 0.5f, 0.8f)) {
            rule.runOnUiThread { d.dispatchOnBackProgressed(BackEventCompat(p * 600f, 800f, p, BackEventCompat.EDGE_LEFT)) }
            rule.mainClock.advanceTimeBy(100)
        }
        rule.runOnUiThread { d.onBackPressed() }
        settle()
    }

    val left: Boolean get() = rule.activity.isFinishing

    fun assertAt(vararg routes: Route) {
        assertEquals(routes.toList(), nav.visible)
        assertFalse("back left the app at ${nav.visible}", left)
    }

    fun shown(text: String) = rule.onNodeWithText(text).assertIsDisplayed()

    fun gone(text: String) = rule.onNodeWithText(text).assertDoesNotExist()

    // The same walks in every posture; the subclasses add what each posture shows.

    fun backFromSessionReturnsToListThenLeaves() {
        show(NavState().navigate(Route.Session("a")))
        shown("session a")
        pressBack()
        assertAt(Route.Sessions)
        shown("session list")
        gone("session a")
        pressBack()
        assertTrue("back from the list leaves the app", left)
    }

    fun backFromDeepLinkedSessionReturnsToList() {
        // A tapped notification on a cold start: the session over the list, nothing else behind it.
        show(NavState().openSession("a"))
        shown("session a")
        pressBack()
        assertAt(Route.Sessions)
        shown("session list")
    }

    fun backFromFilePopsToItsSession() {
        show(NavState().navigate(Route.Session("a")).navigate(Route.File("m", "/b")))
        shown("file /b")
        pressBack()
        assertAt(Route.Sessions, Route.Session("a"))
        shown("session a")
        pressBack()
        assertAt(Route.Sessions)
    }

    fun backFromChatReturnsToChatListThenSessions() {
        show(NavState().navigate(Route.Chat("c")))
        shown("chat c")
        pressBack()
        assertAt(Route.Sessions, Route.Chats)
        shown("chat list")
        pressBack()
        assertAt(Route.Sessions)
        assertEquals(Tab.Sessions, nav.tab)
        shown("session list")
        pressBack()
        assertTrue(left)
    }

    fun swipeBackFromSessionReturnsToList() {
        show(NavState().navigate(Route.Session("a")))
        swipeBack()
        assertAt(Route.Sessions)
        shown("session list")
    }

    fun backFromAnotherTabSessionGoesToItsTabFirst() {
        // A session open in Sessions, then a chat: back closes the chat, then its list, then Sessions
        // shows the session again.
        show(NavState().navigate(Route.Session("a")).navigate(Route.Chat("c")))
        pressBack()
        assertAt(Route.Sessions, Route.Session("a"), Route.Chats)
        pressBack()
        assertAt(Route.Sessions, Route.Session("a"))
        pressBack()
        assertAt(Route.Sessions)
    }
}

/** A phone, or a foldable folded: one pane. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w411dp-h891dp-xxhdpi")
class BackSinglePaneTest : BackNavigationHarness() {
    @Test fun session() = backFromSessionReturnsToListThenLeaves()

    @Test fun deepLink() = backFromDeepLinkedSessionReturnsToList()

    @Test fun file() = backFromFilePopsToItsSession()

    @Test fun chat() = backFromChatReturnsToChatListThenSessions()

    @Test fun predictiveSwipe() = swipeBackFromSessionReturnsToList()

    @Test fun otherTab() = backFromAnotherTabSessionGoesToItsTabFirst()

    @Test
    fun theListIsNotShownBesideTheSession() {
        show(NavState().navigate(Route.Session("a")))
        gone("session list")
    }
}

/**
 * A foldable unfolded (and, per test, a phone in landscape): the list and the open session side by
 * side. Back clears the session (the detail pane shows its placeholder), and only then leaves.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "w840dp-h900dp-xhdpi")
class BackTwoPaneTest : BackNavigationHarness() {
    @Test
    fun session() {
        backFromSessionReturnsToListThenLeaves()
    }

    @Test
    fun sessionClearsToThePlaceholder() {
        show(NavState().navigate(Route.Session("a")))
        shown("session list")
        shown("session a")
        pressBack()
        assertAt(Route.Sessions)
        shown("session list")
        shown("Pick a session to read it here")
    }

    @Test
    @Config(qualifiers = "w891dp-h411dp-xxhdpi")
    fun landscapePhone() {
        backFromSessionReturnsToListThenLeaves()
    }

    @Test fun deepLink() = backFromDeepLinkedSessionReturnsToList()

    @Test fun file() = backFromFilePopsToItsSession()

    @Test
    fun chat() {
        backFromChatReturnsToChatListThenSessions()
    }

    @Test
    fun chatClearsToThePlaceholder() {
        show(NavState().navigate(Route.Chat("c")))
        shown("chat list")
        pressBack()
        assertAt(Route.Sessions, Route.Chats)
        shown("Pick a conversation, or start a new one")
    }

    @Test fun predictiveSwipe() = swipeBackFromSessionReturnsToList()

    @Test fun otherTab() = backFromAnotherTabSessionGoesToItsTabFirst()
}
