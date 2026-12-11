package dev.pooltime.ui

import androidx.compose.ui.window.ComposeUIViewController
import dev.pooltime.core.coreModule
import dev.pooltime.core.platformModule
import org.koin.core.context.startKoin
import platform.UIKit.UIViewController

private var started = false

/** The app's root view controller, hosted by the SwiftUI shell in `iosApp/`. */
fun MainViewController(): UIViewController {
    if (!started) {
        startKoin { modules(platformModule(), coreModule) }
        started = true
    }
    return ComposeUIViewController { PooltimeApp() }
}
