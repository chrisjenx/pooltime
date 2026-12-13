package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import platform.UIKit.UIAccessibilityIsReduceMotionEnabled

@Composable
actual fun reduceMotion(): Boolean = UIAccessibilityIsReduceMotionEnabled()
