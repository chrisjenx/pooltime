package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** Light or dark status/navigation bar icons to match the app's theme (not just the system's). */
@Composable
expect fun SystemBarsEffect(dark: Boolean)
