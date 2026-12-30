package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** Whether a screen reader takes the touches now, asked anew each time. */
@Composable
expect fun rememberScreenReader(): () -> Boolean
