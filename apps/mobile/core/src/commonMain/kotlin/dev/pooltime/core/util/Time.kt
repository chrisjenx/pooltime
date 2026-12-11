package dev.pooltime.core.util

import kotlin.time.Clock

fun nowMs(): Long = Clock.System.now().toEpochMilliseconds()
