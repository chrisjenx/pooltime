package dev.pooltime.ui

import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.components.OfflineBanner
import dev.pooltime.ui.screens.OFFLINE_ROW
import dev.pooltime.ui.screens.SESSIONS_COUNTS
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * Sessions of an offline machine in the list (their own group, last, each marked offline or
 * reconnecting) and the session screen's banner. Screenshots go to
 * `ui/build/outputs/roborazzi/offline/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h740dp-xxhdpi")
class OfflineSessionsTest {
    @get:Rule
    val rule = createComposeRule()

    private val now = System.currentTimeMillis()

    private fun session(id: String, name: String, machine: String, state: SessionState, offlineSince: Long? = null) = FleetSession(
        machine = machine,
        sessionId = "$id-0000-0000-0000-000000000000",
        name = name,
        cwd = "/home/user/src/app",
        state = state,
        status = SessionStatus.Busy,
        startedAt = now - 600_000,
        offlineSince = offlineSince,
    )

    private val snapshot = Snapshot(
        machines = listOf(
            MachineInfo(name = "laptop", online = true),
            MachineInfo(name = "mini-1", online = false),
            MachineInfo(name = "mini-2", online = true),
        ),
        sessions = listOf(session("a1", "Release notes", "laptop", SessionState.Working)),
        offlineSessions = listOf(
            session("b1", "Watch the release channel", "mini-1", SessionState.Working, offlineSince = now - 120_000),
            session("b2", "Nightly build", "mini-2", SessionState.Blocked, offlineSince = now - 600_000),
        ),
    )

    @Test
    fun offline_rows_are_listed_last_and_marked() {
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                KoinApplicationPreview(application = { modules(FakeFleet.module(snapshot)) }) {
                    SessionsScreen(onOpen = {}, onNew = {}, onSettings = {})
                }
            }
        }
        rule.waitForIdle()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/offline/list.png")
        rule.onNodeWithText("Offline").assertIsDisplayed()
        rule.onAllNodesWithTag(OFFLINE_ROW).assertCountEquals(2)
        rule.onNodeWithText("offline since", substring = true).assertIsDisplayed()
        rule.onNodeWithText("reconnecting…").assertIsDisplayed()
        // Not counted: one working, nothing waiting (the offline blocked one is not "need input").
        rule.onNodeWithText("1 working").assertIsDisplayed()
        rule.onNodeWithTag(SESSIONS_COUNTS).assertIsDisplayed()
        rule.onAllNodesWithText("need input", substring = true).assertCountEquals(0)
    }

    @Test
    fun session_screen_banner_says_offline() {
        val text = "mini-1 is offline since 14:05 — this session reconnects when it's back"
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) { OfflineBanner(text) }
        }
        rule.waitForIdle()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/offline/banner.png")
        rule.onNodeWithText(text).assertIsDisplayed()
    }
}
