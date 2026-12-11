package dev.pooltime.ui.platform

import android.app.Activity
import android.content.ContextWrapper
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.core.view.WindowCompat

@Composable
actual fun SystemBarsEffect(dark: Boolean) {
    val view = LocalView.current
    var ctx = LocalContext.current
    while (ctx !is Activity && ctx is ContextWrapper) ctx = ctx.baseContext
    val activity = ctx as? Activity ?: return
    SideEffect {
        WindowCompat.getInsetsController(activity.window, view).apply {
            isAppearanceLightStatusBars = !dark
            isAppearanceLightNavigationBars = !dark
        }
    }
}
