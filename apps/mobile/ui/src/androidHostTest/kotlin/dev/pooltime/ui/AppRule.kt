package dev.pooltime.ui

import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.ui.test.junit4.AndroidComposeTestRule
import androidx.test.ext.junit.rules.ActivityScenarioRule
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import androidx.window.layout.WindowInfoTrackerDecorator
import androidx.window.layout.WindowLayoutInfo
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

/** [test] on a phone that is half open and lies flat, its fold at 1200 px. */
@Suppress("RestrictedApi")
fun lyingFlat(test: () -> Unit) {
    val fold = object : FoldingFeature {
        override val bounds = android.graphics.Rect(0, 1200, 1233, 1200)
        override val isSeparating = true
        override val occlusionType = FoldingFeature.OcclusionType.NONE
        override val orientation = FoldingFeature.Orientation.HORIZONTAL
        override val state = FoldingFeature.State.HALF_OPENED
    }
    WindowInfoTracker.overrideDecorator(object : WindowInfoTrackerDecorator {
        override fun decorate(tracker: WindowInfoTracker) = object : WindowInfoTracker by tracker {
            private val info = kotlinx.coroutines.flow.flowOf(WindowLayoutInfo(listOf(fold)))
            override fun windowLayoutInfo(activity: android.app.Activity) = info
            override fun windowLayoutInfo(context: android.content.Context) = info
        }
    })
    try {
        test()
    } finally {
        WindowInfoTracker.reset()
    }
}
