package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable

/** iOS: the keyboard's mic key dictates into any field, so the composer adds no button of its own. */
@Composable
actual fun rememberDictation(onText: (String) -> Unit): (() -> Unit)? = null
