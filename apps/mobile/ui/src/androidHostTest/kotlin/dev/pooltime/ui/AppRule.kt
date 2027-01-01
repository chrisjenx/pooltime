package dev.pooltime.ui

import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.ui.test.junit4.AndroidComposeTestRule
import androidx.test.ext.junit.rules.ActivityScenarioRule
import org.koin.core.KoinApplication

/**
 * Takes the whole app off the screen, then closes what it was made of. The rule itself ends the app only
 * after a test's `@After`: with [koin] closed by then, whatever the app still composed in between failed.
 */
fun AndroidComposeTestRule<ActivityScenarioRule<ComponentActivity>, ComponentActivity>.endApp(koin: KoinApplication?) {
    activityRule.scenario.onActivity { it.setContent {} }
    waitForIdle()
    koin?.close()
}
