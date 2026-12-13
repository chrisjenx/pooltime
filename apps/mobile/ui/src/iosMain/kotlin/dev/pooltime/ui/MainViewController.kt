package dev.pooltime.ui

import androidx.compose.ui.window.ComposeUIViewController
import dev.pooltime.core.coreModule
import dev.pooltime.core.platformModule
import org.koin.core.context.startKoin
import dev.pooltime.core.notify.AppForeground
import platform.Foundation.NSNotificationCenter
import platform.Foundation.NSOperationQueue
import platform.UIKit.UIApplication
import platform.UIKit.UIApplicationDidEnterBackgroundNotification
import platform.UIKit.UIApplicationState
import platform.UIKit.UIApplicationWillEnterForegroundNotification
import platform.UIKit.UIViewController

private var started = false

/** Keeps [AppForeground] with the application's state: no system notifications while it is on screen. */
private fun followForeground() {
    val center = NSNotificationCenter.defaultCenter
    AppForeground.set(UIApplication.sharedApplication.applicationState != UIApplicationState.UIApplicationStateBackground)
    center.addObserverForName(UIApplicationWillEnterForegroundNotification, null, NSOperationQueue.mainQueue) { _ -> AppForeground.set(true) }
    center.addObserverForName(UIApplicationDidEnterBackgroundNotification, null, NSOperationQueue.mainQueue) { _ -> AppForeground.set(false) }
}

/** The app's root view controller, hosted by the SwiftUI shell in `iosApp/`. */
fun MainViewController(): UIViewController {
    if (!started) {
        startKoin { modules(platformModule(), coreModule) }
        followForeground()
        started = true
    }
    return ComposeUIViewController { PooltimeApp() }
}
