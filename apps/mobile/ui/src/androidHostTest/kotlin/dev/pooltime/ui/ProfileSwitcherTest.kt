package dev.pooltime.ui

import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import app.cash.sqldelight.driver.jdbc.sqlite.JdbcSqliteDriver
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.ProfileFilterStore
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.sessions.ProfileFilter
import dev.pooltime.core.vm.NewSessionViewModel
import dev.pooltime.ui.screens.NewSessionScreen
import dev.pooltime.ui.screens.PROFILE_CHIP
import dev.pooltime.ui.screens.PROFILE_TAG
import dev.pooltime.ui.screens.SessionsScreen
import dev.pooltime.ui.screens.profileOptionTag
import dev.pooltime.ui.theme.PooltimeTheme
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.koin.compose.KoinApplicationPreview
import org.koin.compose.koinInject
import org.koin.core.module.dsl.viewModelOf
import org.koin.dsl.module
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * The profile chip and sheet over the session list, the rows' profile tags and the new-session
 * profile picker, over [FakeFleet.profiles] (a laptop serving Personal and Work, and an older agent
 * whose sessions have no profile). Screenshots go to `ui/build/outputs/roborazzi/profiles/` with
 * `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h740dp-xxhdpi")
class ProfileSwitcherTest {
    @get:Rule
    val rule = createComposeRule()

    private var store: ProfileFilterStore? = null

    private fun list(snapshot: Snapshot = FakeFleet.profiles(), theme: ThemeMode = ThemeMode.Light) {
        rule.setContent {
            PooltimeTheme(theme) {
                KoinApplicationPreview(application = { modules(FakeFleet.module(snapshot)) }) {
                    store = koinInject()
                    SessionsScreen(onOpen = {}, onNew = {}, onSettings = {})
                }
            }
        }
        rule.waitForIdle()
    }

    private fun shot(name: String) = rule.onRoot().captureRoboImage("build/outputs/roborazzi/profiles/$name.png")

    @Test
    fun chip_opens_sheet_and_switching_filters_the_list() {
        list()
        shot("list-all")
        rule.onNodeWithTag(PROFILE_CHIP).assertIsDisplayed().performClick()
        rule.waitForIdle()
        // All, then each profile with what it would show (the older agent's session counts in both).
        rule.onNodeWithTag(profileOptionTag(null)).assertIsDisplayed().assertTextContains("All profiles")
        rule.onNodeWithText("2 need you · 2 working").assertIsDisplayed() // Personal
        rule.onNodeWithText("2 need you · 1 working").assertIsDisplayed() // Work
        shot("sheet")
        rule.onNodeWithTag(profileOptionTag("claude-work")).performClick()
        rule.waitForIdle()

        // The chip says Work and only Work's sessions (and the profileless one) are listed.
        rule.onNodeWithTag(PROFILE_CHIP).assertIsDisplayed().assertTextContains("Work")
        rule.onNodeWithText("Review the vendor contract", substring = true).assertIsDisplayed()
        rule.onNodeWithText("Old agent: nightly build", substring = true).assertIsDisplayed()
        rule.onAllNodesWithText("Plan the trip", substring = true).assertCountEquals(0)
        check(store!!.current() == ProfileFilter.Only("claude-work")) { "the choice is remembered" }
    }

    @Test
    fun rows_tagged_only_in_all_with_several_profiles() {
        list()
        // All, two profiles: every row with a profile carries its tag (the older agent's has none).
        rule.onAllNodesWithTag(PROFILE_TAG, useUnmergedTree = true).assertCountEquals(5)
        store!!.set(ProfileFilter.Only("claude-personal"))
        rule.waitForIdle()
        rule.onAllNodesWithTag(PROFILE_TAG, useUnmergedTree = true).assertCountEquals(0)
    }

    @Test
    fun one_profile_has_no_chip_and_no_tags() {
        val one = FakeFleet.profiles().let { s ->
            s.copy(
                machines = s.machines.map { m -> m.copy(profiles = m.profiles.take(1)) },
                sessions = s.sessions.filter { it.profile != "claude-work" },
            )
        }
        list(one)
        rule.onAllNodesWithTag(PROFILE_CHIP).assertCountEquals(0)
        rule.onAllNodesWithTag(PROFILE_TAG, useUnmergedTree = true).assertCountEquals(0)
    }

    private fun newSession(filter: ProfileFilter, theme: ThemeMode = ThemeMode.Light) {
        val snapshot = FakeFleet.profiles()
        rule.setContent {
            PooltimeTheme(theme) {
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
                    val s: ProfileFilterStore = koinInject()
                    store = s
                    s.set(filter)
                    val vm: NewSessionViewModel = org.koin.compose.viewmodel.koinViewModel()
                    vm.setMachine("laptop")
                    NewSessionScreen(onClose = {}, onStarted = {}, vm = vm)
                }
            }
        }
        rule.waitForIdle()
    }

    @Test
    fun new_session_picker_defaults_to_filter() {
        newSession(ProfileFilter.Only("claude-work"))
        rule.onNodeWithText("Claude profile").assertIsDisplayed()
        rule.onNodeWithText("Work").assertIsDisplayed()
        shot("new-session-work")
    }

    @Test
    fun new_session_picker_defaults_to_the_machine_default_in_all() {
        newSession(ProfileFilter.All)
        rule.onNodeWithText("Claude profile").assertIsDisplayed()
        rule.onNodeWithText("Personal (default)").assertIsDisplayed()
    }

    @Test
    fun screenshots_dark() {
        list(theme = ThemeMode.Dark)
        shot("list-all-dark")
        rule.onNodeWithTag(PROFILE_CHIP).performClick()
        rule.waitForIdle()
        shot("sheet-dark")
    }
}
