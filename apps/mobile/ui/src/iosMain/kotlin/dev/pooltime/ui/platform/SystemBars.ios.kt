package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** iOS picks the status bar style from the window's interface style, which follows the system. */
@Composable
actual fun SystemBarsEffect(dark: Boolean) = Unit
