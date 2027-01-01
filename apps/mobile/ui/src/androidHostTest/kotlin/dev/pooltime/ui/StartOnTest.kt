package dev.pooltime.ui

import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import app.cash.sqldelight.driver.jdbc.sqlite.JdbcSqliteDriver
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.Repo
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.vm.NewSessionViewModel
import dev.pooltime.ui.screens.NewSessionScreen
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.koin.core.module.dsl.viewModelOf
import org.koin.dsl.module
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** The Machine picker says where a session goes when nothing is picked, once, and offers the rest. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h740dp-xxhdpi")
class StartOnTest {
    @get:Rule
    val rule = createComposeRule()

    private fun machine(name: String, location: String?, online: Boolean) = MachineInfo(
        name = name,
        online = online,
        location = location,
        capabilities = listOf(Capability.DISPATCH),
        repos = listOf(Repo("app", "/Users/me/src/app")),
    )

    private fun newSession(startOn: String?, remoteOnline: Boolean = true, also: MachineInfo? = null) {
        val snapshot = Snapshot(
            machines = listOfNotNull(machine("laptop", "local", true), machine("mini-1", null, remoteOnline), also),
            startOn = startOn,
        )
        rule.setContent {
            PooltimeTheme(ThemeMode.Light) {
                KoinApplicationPreview(
                    application = {
                        modules(
                            FakeFleet.module(snapshot),
                            module {
                                single {
                                    val driver = JdbcSqliteDriver(JdbcSqliteDriver.IN_MEMORY).also { PooltimeDb.Schema.create(it) }
                                    DraftStore(driver, CoroutineScope(SupervisorJob() + Dispatchers.Unconfined))
                                }
                                viewModelOf(::NewSessionViewModel)
                            },
                        )
                    },
                ) {
                    NewSessionScreen(onClose = {}, onStarted = {})
                }
            }
        }
        rule.waitForIdle()
    }

    private fun open(shown: String) {
        rule.onNodeWithText("Machine").performScrollTo()
        rule.onNodeWithText(shown).assertIsDisplayed()
        rule.onNodeWithText("Machine").performClick()
        rule.waitForIdle()
    }

    @Test
    fun the_default_location_is_named_once_beside_the_other() {
        newSession("remote")
        open("Any remote machine (default)")
        rule.onAllNodesWithText("Any remote machine").assertCountEquals(0)
        rule.onNodeWithText("mini-1").assertIsDisplayed()
        rule.onNodeWithText("Any local machine").performClick()
        rule.waitForIdle()
        rule.onNodeWithText("Any local machine").assertIsDisplayed()
    }

    @Test
    fun with_no_remote_online_it_says_the_session_starts_elsewhere() {
        newSession("remote", remoteOnline = false)
        open("Any remote machine (default)")
        rule.onNodeWithText("none online: starts on another machine").assertIsDisplayed()
    }

    @Test
    fun an_older_server_starts_on_any_machine() {
        newSession(null)
        open("Any machine")
        rule.onNodeWithText("Any remote machine").assertIsDisplayed()
        rule.onNodeWithText("Any local machine").assertIsDisplayed()
    }

    /** A repo picked before a machine without it read "Choose…", though the session still went there. */
    @Test
    fun a_repo_the_machine_does_not_have_stays_named() {
        val lamp = Repo("lamp", "/Users/me/src/lamp", project = "example/lamp")
        newSession(null, also = machine("mini-2", null, true).copy(repos = listOf(lamp)))
        rule.onNodeWithText("Repo").performScrollTo().performClick()
        rule.waitForIdle()
        rule.onNodeWithText("lamp", substring = true).performClick()
        open("Any machine")
        rule.onNodeWithText("laptop").performClick()
        rule.waitForIdle()
        rule.onNodeWithText("Choose…").assertDoesNotExist()
        rule.onNodeWithText("lamp", substring = true).assertIsDisplayed()
    }
}
