package dev.pooltime.core.util

actual fun debugLog(message: String) {
    platform.Foundation.NSLog("pooltime: %@", message)
}
