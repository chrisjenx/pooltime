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
import androidx.compose.ui.semantics.AccessibilityAction
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsPropertyKey
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeRight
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
import dev.pooltime.ui.screens.SESSIONS_COUNTS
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
    fun long_press_opens_sheet_and_switching_filters_the_list() {
        list()
        shot("list-all")
        rule.onNodeWithTag(PROFILE_CHIP).assertIsDisplayed().performTouchInput { longClick() }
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

    private fun chipSays(label: String) = rule.onNodeWithTag(PROFILE_CHIP).assertTextContains(label)

    @Test
    fun tap_flips_between_the_last_two() {
        list()
        // Nothing before yet: a tap goes to the next profile (All, then Personal).
        rule.onNodeWithTag(PROFILE_CHIP).performClick()
        rule.waitForIdle()
        chipSays("Personal")
        rule.onNodeWithText("Showing Personal").assertIsDisplayed()
        rule.onAllNodesWithTag(profileOptionTag(null)).assertCountEquals(0) // no sheet

        // Work picked (say from the sheet): taps now flip Work <-> Personal.
        store!!.set(ProfileFilter.Only("claude-work"))
        rule.waitForIdle()
        rule.onNodeWithTag(PROFILE_CHIP).performClick()
        rule.waitForIdle()
        chipSays("Personal")
        rule.onNodeWithTag(PROFILE_CHIP).performClick()
        rule.waitForIdle()
        chipSays("Work")
        rule.onNodeWithText("Showing Work").assertIsDisplayed()
        rule.onAllNodesWithText("Plan the trip", substring = true).assertCountEquals(0)
        rule.onAllNodesWithTag(profileOptionTag(null)).assertCountEquals(0)
    }

    @Test
    fun chip_offers_both_actions_to_accessibility() {
        list()
        // Tap and long press are both actions with their own labels, so TalkBack users get either.
        fun labelled(action: SemanticsPropertyKey<AccessibilityAction<() -> Boolean>>, label: String) =
            SemanticsMatcher("$label action") { it.config.getOrNull(action)?.label == label }
        val chip = rule.onNode(hasClickAction() and hasTestTag(PROFILE_CHIP))
        chip.assert(labelled(SemanticsActions.OnClick, "Switch profile"))
        chip.assert(labelled(SemanticsActions.OnLongClick, "Choose profile"))
        chip.performSemanticsAction(SemanticsActions.OnLongClick)
        rule.waitForIdle()
        rule.onNodeWithTag(profileOptionTag(null)).assertIsDisplayed()
    }

    @Test
    fun header_swipe_cycles_profiles() {
        list()
        // Left on the counts row: the next (All, then Personal).
        rule.onNodeWithTag(SESSIONS_COUNTS).performTouchInput { swipeLeft() }
        rule.waitForIdle()
        chipSays("Personal")
        check(store!!.current() == ProfileFilter.Only("claude-personal"))
        // Left on the title: Work, then (wrapping) All.
        rule.onNodeWithText("Sessions").performTouchInput { swipeLeft() }
        rule.waitForIdle()
        chipSays("Work")
        rule.onNodeWithText("Sessions").performTouchInput { swipeLeft() }
        rule.waitForIdle()
        chipSays("All")
        // Right goes back the other way.
        rule.onNodeWithTag(SESSIONS_COUNTS).performTouchInput { swipeRight() }
        rule.waitForIdle()
        chipSays("Work")
        rule.onNodeWithText("Showing Work").assertIsDisplayed()
        // A tap on the header is still a tap: the grouping toggle works and the profile stays.
        rule.onNodeWithText("By folder").performClick()
        rule.waitForIdle()
        rule.onNodeWithText("By state").assertIsDisplayed()
        chipSays("Work")
    }

    @Test
    fun row_swipe_still_acts_on_the_row_not_the_profile() {
        list()
        fun profileUnchanged() {
            rule.onAllNodesWithText("Showing", substring = true).assertCountEquals(0)
            chipSays("All")
            check(store!!.current() == ProfileFilter.All)
            check(store!!.previous() == null)
        }
        // Left on a row: nothing (rows have no left swipe), and the profile did not change.
        rule.onNodeWithText("Plan the trip", substring = true).performTouchInput { swipeLeft() }
        rule.waitForIdle()
        rule.onAllNodesWithText("not joined", substring = true).assertCountEquals(0)
        profileUnchanged()
        // Right on a row: the pin ran (it reports back: not joined, in a test), and the profile did not change.
        rule.onNodeWithText("Plan the trip", substring = true).performTouchInput { swipeRight() }
        rule.waitForIdle()
        rule.onNodeWithText("not joined", substring = true).assertIsDisplayed()
        profileUnchanged()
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
        rule.onNodeWithTag(PROFILE_CHIP).performTouchInput { longClick() }
        rule.waitForIdle()
        shot("sheet-dark")
    }
}
