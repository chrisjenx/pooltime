package dev.pooltime.ui

import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.ui.test.junit4.AndroidComposeTestRule
import androidx.test.ext.junit.rules.ActivityScenarioRule
import dev.pooltime.core.notify.AppForeground
import org.koin.core.KoinApplication

/**
 * Takes the whole app off the screen, then closes what it was made of, also after a test that failed. The
 * rule itself ends the app only after a test's `@After`: with [koin] closed by then, whatever the app still
 * composed in between failed.
 */
fun AndroidComposeTestRule<ActivityScenarioRule<ComponentActivity>, ComponentActivity>.endApp(koin: KoinApplication?) {
    try {
        // A test that stopped the clock and failed: without it the app would stay.
        mainClock.autoAdvance = true
        activityRule.scenario.onActivity { it.setContent {} }
        waitForIdle()
    } finally {
        // The next test would find this one's: the modules keep what they made until then.
        koin?.close()
        AppForeground.set(false)
    }
}
