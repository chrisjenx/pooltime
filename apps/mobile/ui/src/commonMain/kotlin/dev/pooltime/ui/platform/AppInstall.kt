package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.runtime.staticCompositionLocalOf

/** The app's version as built: `1.86.0 (b24ce4b)`, the release and the commit. */
@Composable
expect fun appVersion(): String

/** Installing an app from a file, with the system's own installer, which always asks. */
interface AppInstaller {
    /** Whether the system lets this app hand it one ("Allow from this source"). */
    fun allowed(): Boolean

    /** Opens the system's setting for that. */
    fun openSetting()

    /** Opens the system's installer on the file at [path]; false when it can't be opened. */
    fun install(path: String): Boolean
}

/** Null where the app can't be updated from a file (iOS). */
@Composable
expect fun rememberAppInstaller(): AppInstaller?
