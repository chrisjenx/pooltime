package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/**
 * Whether the screen stops only to be made again at once (Android: the phone was turned or folded, or
 * another configuration change), so it is not being left. Always false on iOS, which keeps it.
 */
@Composable
expect fun rememberBeingRemade(): () -> Boolean
