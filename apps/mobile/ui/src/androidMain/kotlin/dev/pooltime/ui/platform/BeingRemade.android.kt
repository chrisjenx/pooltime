package dev.pooltime.ui.platform

import android.app.Activity
import android.content.ContextWrapper
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext

@Composable
actual fun rememberBeingRemade(): () -> Boolean {
    val context = LocalContext.current
    return remember(context) {
        var ctx = context
        while (ctx !is Activity && ctx is ContextWrapper) ctx = ctx.baseContext
        val activity = ctx as? Activity
        { activity?.isChangingConfigurations == true }
    }
}
