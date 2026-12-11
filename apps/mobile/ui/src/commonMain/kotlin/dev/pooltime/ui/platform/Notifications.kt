package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** Asks for permission to show notifications (once; a no-op when already granted or refused). */
@Composable
expect fun rememberNotificationPermission(): () -> Unit
