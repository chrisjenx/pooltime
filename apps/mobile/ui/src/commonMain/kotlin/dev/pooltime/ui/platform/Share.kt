package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** Opens the system share sheet with some text. */
@Composable
expect fun rememberShare(): (String) -> Unit
