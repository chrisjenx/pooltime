package dev.pooltime.core

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Links the app opens: `pooltime://join/<code>` (or `?code=<code>`) fills in a join code, so a
 * code can arrive from another app or a link instead of being typed.
 */
object DeepLinks {
    private val _joinCode = MutableStateFlow<String?>(null)
    val joinCode: StateFlow<String?> = _joinCode.asStateFlow()

    /** Handles [url]; false when it is not one of ours. */
    fun handle(url: String): Boolean {
        val code = parseJoin(url) ?: return false
        _joinCode.value = code
        return true
    }

    fun consume() {
        _joinCode.value = null
    }

    fun parseJoin(url: String): String? {
        val rest = url.trim().removePrefix("pooltime://").takeIf { it != url.trim() } ?: return null
        if (!rest.startsWith("join")) return null
        val q = rest.substringAfter("code=", "").substringBefore('&')
        val path = rest.removePrefix("join").trimStart('/').substringBefore('?')
        return (q.ifEmpty { path }).takeIf { it.startsWith("ptj1.") }
    }
}
