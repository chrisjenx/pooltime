package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import platform.Foundation.NSBundle

@Composable
actual fun appVersion(): String {
    fun said(key: String) = NSBundle.mainBundle.objectForInfoDictionaryKey(key) as? String
    val commit = said("PooltimeCommit")?.takeIf { it.isNotBlank() }
    return (said("CFBundleShortVersionString") ?: "?") + (commit?.let { " ($it)" } ?: "")
}

/** Apps come from the App Store or Xcode there. */
@Composable
actual fun rememberAppInstaller(): AppInstaller? = null
