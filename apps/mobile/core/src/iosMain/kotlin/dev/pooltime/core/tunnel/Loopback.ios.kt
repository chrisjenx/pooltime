package dev.pooltime.core.tunnel

/** Port tunnels are Android only for now (an `NWListener` version is a later phase). */
actual fun loopbackListeners(): LocalListenerFactory = LocalListenerFactory {
    throw UnsupportedOperationException("port tunnels are not available on iOS yet")
}

actual val loopbackSupported: Boolean = false
