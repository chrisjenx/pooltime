package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import platform.UIKit.UIActivityViewController
import platform.UIKit.UIApplication

@Composable
actual fun rememberShare(): (String) -> Unit = remember {
    { text ->
        var vc = UIApplication.sharedApplication.keyWindow?.rootViewController
        while (vc?.presentedViewController != null) vc = vc.presentedViewController
        vc?.presentViewController(UIActivityViewController(listOf(text), null), animated = true, completion = null)
    }
}
