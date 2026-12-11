package dev.pooltime.core

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * Links the app opens: `pooltime://join/<code>` (or `?code=<code>`) fills in a join code, so a
 * code can arrive from another app or a link instead of being typed. `pooltime://session/<id>`
 * (a "waiting" notification) opens that session.
 */
object DeepLinks {
    private val _joinCode = MutableStateFlow<String?>(null)
    val joinCode: StateFlow<String?> = _joinCode.asStateFlow()

    private val _session = MutableStateFlow<String?>(null)
    val session: StateFlow<String?> = _session.asStateFlow()

    fun consumeSession() {
        _session.value = null
    }

    /** Handles [url]; false when it is not one of ours. */
    fun handle(url: String): Boolean {
        parseSession(url)?.let {
            _session.value = it
            return true
        }
        val code = parseJoin(url) ?: return false
        _joinCode.value = code
        return true
    }

    fun consume() {
        _joinCode.value = null
    }

    fun parseSession(url: String): String? {
        val rest = url.trim().removePrefix("pooltime://session/").takeIf { it != url.trim() } ?: return null
        return rest.substringBefore('?').trim('/').takeIf { it.isNotEmpty() && '/' !in it }?.let(::percentDecode)
    }

    private fun percentDecode(s: String): String {
        if ('%' !in s) return s
        val out = ArrayList<Byte>()
        var i = 0
        while (i < s.length) {
            val b = if (s[i] == '%' && i + 3 <= s.length) s.substring(i + 1, i + 3).toIntOrNull(16) else null
            if (b != null) {
                out += b.toByte()
                i += 3
            } else {
                out += s[i].toString().encodeToByteArray().toList()
                i++
            }
        }
        return out.toByteArray().decodeToString()
    }

    fun parseJoin(url: String): String? {
        val rest = url.trim().removePrefix("pooltime://").takeIf { it != url.trim() } ?: return null
        if (!rest.startsWith("join")) return null
        val q = rest.substringAfter("code=", "").substringBefore('&')
        val path = rest.removePrefix("join").trimStart('/').substringBefore('?')
        return (q.ifEmpty { path }).takeIf { it.startsWith("ptj1.") }
    }
}
