package dev.pooltime.core.util

actual fun debugLog(message: String) {
    // Never pass a Kotlin String through NSLog's varargs (`%@`): Kotlin/Native does not bridge
    // it there and NSLog dereferences garbage. Escape it into the format string instead.
    platform.Foundation.NSLog("pooltime: " + message.replace("%", "%%"))
}
