package dev.pooltime.ui.platform

import android.app.Activity
import android.content.ContextWrapper
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat

@Composable
actual fun SystemBarsEffect(dark: Boolean) {
    val view = LocalView.current
    var ctx = LocalContext.current
    while (ctx !is Activity && ctx is ContextWrapper) ctx = ctx.baseContext
    // Inside a full-screen dialog the dialog's own window draws the bars.
    val window = (view.parent as? DialogWindowProvider)?.window ?: (ctx as? Activity)?.window ?: return
    SideEffect {
        WindowCompat.getInsetsController(window, view).apply {
            isAppearanceLightStatusBars = !dark
            isAppearanceLightNavigationBars = !dark
        }
    }
}
