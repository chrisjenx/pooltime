package dev.pooltime.ui

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** The folded Automated group in the session list, and the row menu that tags a session. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h740dp-xxhdpi")
class AutomatedSessionsTest {
    @get:Rule
    val rule = createComposeRule()

    private fun session(name: String, state: SessionState, automated: Automated? = null) = FleetSession(
        machine = "mini-1",
        sessionId = name,
        name = name,
        state = state,
        detail = "asked in the thread",
        automated = automated,
    )

    private fun list(vararg caps: String) {
        val snap = Snapshot(
            sessions = listOf(
                session("fix login", SessionState.Working),
                session("item 1", SessionState.Blocked, Automated(waitingOn = "chat")),
                session("item 2", SessionState.Working, Automated()),
            ),
            serverCapabilities = caps.toList(),
        )
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                KoinApplicationPreview(application = { modules(FakeFleet.module(snap)) }) { SessionsScreen(onOpen = {}, onNew = {}, onSettings = {}) }
            }
        }
        rule.waitForIdle()
    }

    @Test
    fun the_group_starts_folded_and_opens_on_a_tap() {
        list(ServerCapability.AUTOMATED)
        rule.onNodeWithText("Automated").assertIsDisplayed()
        rule.onNodeWithText("1 waiting · 1 working").assertIsDisplayed()
        rule.onNodeWithText("2 automated").assertIsDisplayed()
        rule.onNodeWithText("item 1").assertDoesNotExist()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/automated/folded.png")
        rule.onNodeWithText("Automated").performClick()
        rule.waitForIdle()
        rule.onNodeWithText("item 1").assertIsDisplayed()
        rule.onNodeWithText("waiting on chat · asked in the thread").assertIsDisplayed()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/automated/open.png")
    }

    @Test
    fun the_row_menu_marks_a_session_automated_when_the_server_can() {
        list(ServerCapability.AUTOMATED)
        rule.onNodeWithText("fix login").performTouchInput { longClick() }
        rule.onNodeWithText("Mark automated").assertIsDisplayed()
    }

    @Test
    fun an_older_server_offers_no_tagging() {
        list()
        rule.onNodeWithText("fix login").performTouchInput { longClick() }
        rule.onNodeWithText("Pin").assertIsDisplayed()
        rule.onNodeWithText("Mark automated").assertDoesNotExist()
    }
}
