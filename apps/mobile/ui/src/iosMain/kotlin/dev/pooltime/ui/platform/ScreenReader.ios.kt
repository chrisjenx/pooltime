package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import platform.UIKit.UIAccessibilityIsVoiceOverRunning

@Composable
actual fun rememberScreenReader(): () -> Boolean = { UIAccessibilityIsVoiceOverRunning() }
