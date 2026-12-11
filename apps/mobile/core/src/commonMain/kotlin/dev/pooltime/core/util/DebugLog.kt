package dev.pooltime.core.util

/** A line in the platform log (logcat tag `pooltime` / the iOS console). Never pass secrets. */
expect fun debugLog(message: String)
