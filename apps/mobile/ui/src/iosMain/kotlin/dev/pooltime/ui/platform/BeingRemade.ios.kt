package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

@Composable
actual fun rememberBeingRemade(): () -> Boolean = { false }
