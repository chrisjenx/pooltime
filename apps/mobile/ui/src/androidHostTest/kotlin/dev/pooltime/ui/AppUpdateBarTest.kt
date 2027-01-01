package dev.pooltime.ui

import androidx.compose.foundation.layout.Column
import androidx.compose.material3.Surface
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.Density
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.core.update.ApkFile
import dev.pooltime.core.update.AppRelease
import dev.pooltime.core.update.AppUpdateUi
import dev.pooltime.core.update.AppUpdateUi.Step
import dev.pooltime.ui.components.APP_UPDATE_BAR
import dev.pooltime.ui.components.AppUpdateBar
import dev.pooltime.ui.components.AppUpdateOffer
import dev.pooltime.ui.components.AppVersionLine
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * The app's own update in each state: the line over the list and the one in the settings. Screenshots go
 * to `ui/build/outputs/roborazzi/app-update/` with `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h200dp-xxhdpi")
class AppUpdateBarTest {
    @get:Rule
    val rule = createComposeRule()

    private val done = ArrayList<String>()
    private val offered = AppUpdateUi(AppRelease("1.90.0", 1_090_000, 11L shl 20, "key"))

    private fun show(name: String, ui: AppUpdateUi = offered, setting: Boolean = false, theme: ThemeMode = ThemeMode.Light, font: Float = 1f) {
        val offer = AppUpdateOffer(ui, setting, { done += "update" }, { done += "setting" }, { done += "hide" })
        rule.setContent {
            CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, font)) {
                PooltimeTheme(theme) {
                    Surface {
                        Column {
                            AppUpdateBar(offer)
                            AppVersionLine(offer)
                        }
                    }
                }
            }
        }
        rule.waitForIdle()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/app-update/$name.png")
    }

    private fun tap(text: String) = rule.onNodeWithText(text).assertIsDisplayed().performClick()

    @Test
    fun offeredAndPutAway() {
        show("offered")
        rule.onNodeWithText("pooltime 1.90.0 is ready").assertIsDisplayed()
        tap("Update")
        rule.onNodeWithContentDescription("Later").performClick()
        tap("Update to 1.90.0")
        assertEquals(listOf("update", "hide", "update"), done)
    }

    @Test
    fun hiddenOnlyTheSettingsHaveIt() {
        show("hidden", offered.copy(hidden = true))
        assertEquals(0, rule.onAllNodesWithTag(APP_UPDATE_BAR).fetchSemanticsNodes().size)
        rule.onNodeWithText("Update to 1.90.0").assertIsDisplayed()
    }

    @Test
    fun downloading() {
        show("downloading", offered.copy(step = Step.Getting(4L shl 20), wanted = true))
        rule.onNodeWithText("pooltime 1.90.0 · 4 of 11 MB").assertIsDisplayed()
    }

    @Test
    fun androidsSwitch() {
        show("setting", offered.copy(step = Step.Ready(NoFile), wanted = true), setting = true)
        rule.onAllNodes(androidx.compose.ui.test.hasText("Open the setting"))[0].performClick()
        assertEquals(listOf("setting"), done)
    }

    @Test
    fun failed() {
        show("failed", offered.copy(step = Step.Failed(), wanted = true), theme = ThemeMode.Dark)
        rule.onNodeWithText("Couldn't get pooltime 1.90.0").assertIsDisplayed()
    }

    @Test
    fun dark() = show("dark", theme = ThemeMode.Dark)

    @Test
    fun largeFont() {
        show("large-font", font = 1.8f)
        rule.onNodeWithText("pooltime 1.90.0 is ready").assertIsDisplayed()
        rule.onNodeWithText("Update").assertIsDisplayed()
    }

    private object NoFile : ApkFile {
        override val name = "1.apk"
        override val path = "/1.apk"
        override val size = 0L
        override fun append(bytes: ByteArray) = Unit
        override fun delete() = Unit
    }
}
