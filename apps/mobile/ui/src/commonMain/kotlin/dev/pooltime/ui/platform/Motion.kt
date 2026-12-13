package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/**
 * The system asks for less motion (Android: animations off in developer or accessibility settings,
 * "Remove animations"; iOS: Reduce Motion): pulses and moving dots stay still.
 */
@Composable
expect fun reduceMotion(): Boolean
