package dev.pooltime.ui.components

import androidx.compose.ui.window.DialogProperties

actual fun fullScreenDialogProperties(): DialogProperties =
    DialogProperties(usePlatformDefaultWidth = false, dismissOnClickOutside = false, decorFitsSystemWindows = false)
