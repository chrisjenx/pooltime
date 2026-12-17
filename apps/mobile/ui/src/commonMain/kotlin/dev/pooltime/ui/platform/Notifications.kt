package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** Asks for permission to show notifications (once; a no-op when already granted or refused). */
@Composable
expect fun rememberNotificationPermission(): () -> Unit

/**
 * Opens the system's settings for the app's notifications: on Android the page listing its
 * channels (one per category: sound, vibration, importance), on iOS the app's settings.
 */
@Composable
expect fun rememberOpenNotificationSettings(): () -> Unit
