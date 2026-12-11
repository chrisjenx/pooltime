package dev.pooltime.core.util

actual fun debugLog(message: String) {
    android.util.Log.d("pooltime", message)
}
