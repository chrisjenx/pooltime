package dev.pooltime.ui

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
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

/** The new-session form's "No project" choice: offered where a machine can start one, and no subfolder with it. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h740dp-xxhdpi")
class NoProjectTest {
    @get:Rule
    val rule = createComposeRule()

    private fun newSession(home: Boolean) {
        val snapshot = Snapshot(
            machines = listOf(
                MachineInfo(
                    name = "mini-1",
                    online = true,
                    capabilities = listOf(Capability.DISPATCH) + if (home) listOf(Capability.HOME_FOLDER) else emptyList(),
                    repos = listOf(Repo("app", "/Users/me/src/app"), Repo("tools", "/Users/me/src/tools")),
                ),
            ),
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

    @Test
    fun picking_no_project_hides_the_subfolder() {
        newSession(home = true)
        rule.onNodeWithText("Folder in the repo (optional)").assertIsDisplayed()
        rule.onNodeWithText("Choose…").performClick()
        rule.waitForIdle()
        rule.onNodeWithText("a new folder on the machine", substring = true).assertIsDisplayed()
        rule.onNodeWithText("No project").performClick()
        rule.waitForIdle()
        rule.onNodeWithText("No project").assertIsDisplayed()
        rule.onNodeWithText("Folder in the repo (optional)").assertDoesNotExist()
    }

    @Test
    fun no_project_is_not_offered_by_an_older_agent() {
        newSession(home = false)
        rule.onNodeWithText("Choose…").performClick()
        rule.waitForIdle()
        rule.onNodeWithText("app  ·  mini-1").assertIsDisplayed()
        rule.onNodeWithText("No project").assertDoesNotExist()
    }
}
