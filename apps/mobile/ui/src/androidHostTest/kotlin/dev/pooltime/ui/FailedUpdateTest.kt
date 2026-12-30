package dev.pooltime.ui

import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.Density
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.proto.UpdateProblem
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.components.UPDATE_BAR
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
 * A failed update over the session list, with Dismiss. Screenshots go to
 * `ui/build/outputs/roborazzi/update/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h740dp-xxhdpi")
class FailedUpdateTest {
    @get:Rule
    val rule = createComposeRule()

    private val failed = UpdateProblem(
        machine = "mini-2",
        version = "1.71.0",
        title = "mini-2: update to 1.71.0 failed",
        body = "Still on 1.70.0. 2 other machines wait. Run pooltime fleet update to try again, or the next release tries by itself.",
    )
    private val away = UpdateProblem(
        machine = "mini-2",
        version = "1.71.0",
        offline = true,
        title = "mini-2: offline since its update to 1.71.0",
        body = "2 other machines wait. Check that it is on, then run pooltime agent doctor on it.",
    )

    private fun show(p: UpdateProblem, theme: ThemeMode, fontScale: Float, name: String) {
        rule.setContent {
            CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale)) {
                PooltimeTheme(theme) {
                    KoinApplicationPreview(application = { modules(FakeFleet.module(FakeFleet.snapshot().copy(updateProblem = p))) }) {
                        SessionsScreen(onOpen = {}, onNew = {}, onSettings = {})
                    }
                }
            }
        }
        rule.waitForIdle()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/update/$name.png")
        rule.onNodeWithText(p.title).assertIsDisplayed()
        rule.onNodeWithText(p.body).assertIsDisplayed()
    }

    @Test
    fun it_shows_until_dismissed() {
        show(failed, ThemeMode.Light, 1f, "failed")
        rule.onNodeWithTag(UPDATE_BAR).assertIsDisplayed()
        rule.onNodeWithText("Dismiss").performClick()
        rule.waitForIdle()
        rule.onAllNodesWithTag(UPDATE_BAR).assertCountEquals(0)
    }

    @Test
    fun one_that_is_away() = show(away, ThemeMode.Dark, 1f, "offline")

    @Test
    fun at_a_large_font() = show(failed, ThemeMode.Dark, 1.8f, "large-font")
}
