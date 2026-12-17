package dev.pooltime.ui

import android.provider.Settings
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import com.github.takahirom.roborazzi.captureRoboImage
import dev.pooltime.core.repo.NotificationPrefs
import dev.pooltime.core.repo.ThemeMode
import dev.pooltime.ui.screens.NotificationSettingsContent
import dev.pooltime.ui.screens.intervalTag
import dev.pooltime.ui.screens.notifyToggleTag
import dev.pooltime.ui.theme.PooltimeTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * Settings > Notifications. Screenshot in `ui/build/outputs/roborazzi/notifications/` with
 * `-Proborazzi.test.record=true`.
 */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], qualifiers = "w360dp-h740dp-xxhdpi")
class NotificationSettingsTest {
    @get:Rule
    val rule = createComposeRule()

    private var prefs by mutableStateOf(NotificationPrefs())

    private fun show(theme: ThemeMode = ThemeMode.Light) {
        rule.setContent {
            PooltimeTheme(theme) { NotificationSettingsContent(prefs, on = true, onChange = { prefs = it }) }
        }
        rule.waitForIdle()
    }

    @Test
    fun interval_options_are_off_5_10_15_30_60() {
        show()
        rule.onRoot().captureRoboImage("build/outputs/roborazzi/notifications/settings.png")
        for (label in listOf("Off", "5", "10", "15", "30", "60")) rule.onNodeWithText(label).assertIsDisplayed()
        rule.onNodeWithTag(intervalTag(15)).assertIsSelected()
        rule.onNodeWithTag(intervalTag(5)).performClick()
        assertEquals(NotificationPrefs(reminderMinutes = 5), prefs)
        rule.onNodeWithTag(intervalTag(null)).performClick()
        assertEquals(NotificationPrefs(reminders = false, reminderMinutes = 5), prefs)
        rule.onNodeWithTag(intervalTag(null)).assertIsSelected()
    }

    @Test
    fun toggles_change_the_settings() {
        show()
        rule.onNodeWithTag(notifyToggleTag("finished")).assertIsOn().performClick()
        assertEquals(NotificationPrefs(finished = false), prefs)
        rule.onNodeWithTag(notifyToggleTag("finished")).assertIsOff()
        rule.onNodeWithTag(notifyToggleTag("needs_input")).performClick()
        assertEquals(NotificationPrefs(needsInput = false, finished = false), prefs)
    }

    @Test
    fun reminders_are_disabled_while_needs_you_is_off() {
        show()
        rule.onNodeWithTag(intervalTag(15)).assertIsEnabled()
        rule.onNodeWithTag(notifyToggleTag("needs_input")).performClick()
        rule.waitForIdle()
        for (m in listOf(null) + NotificationPrefs.INTERVALS) rule.onNodeWithTag(intervalTag(m)).assertIsNotEnabled()
        rule.onNodeWithText("Reminders follow Needs you: switch it on for them.").assertIsDisplayed()
        rule.onNodeWithTag(notifyToggleTag("needs_input")).performClick()
        rule.waitForIdle()
        rule.onNodeWithTag(intervalTag(15)).assertIsEnabled()
    }

    @Test
    fun sound_and_priority_opens_system_channel_settings() {
        show()
        rule.onNodeWithText("Sound & priority…").performClick()
        val started = shadowOf(RuntimeEnvironment.getApplication()).nextStartedActivity
        assertEquals(Settings.ACTION_APP_NOTIFICATION_SETTINGS, started.action)
        assertEquals(RuntimeEnvironment.getApplication().packageName, started.getStringExtra(Settings.EXTRA_APP_PACKAGE))
    }
}
