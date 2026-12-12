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

    /** The id in `pooltime://session/<id>`: a session id as Claude Code writes them (ASCII letters,
     *  digits, `-` and `_`, starting with a letter or digit), else null. */
    fun parseSession(url: String): String? {
        val rest = url.trim().removePrefix("pooltime://session/").takeIf { it != url.trim() } ?: return null
        val id = rest.substringBefore('?').substringBefore('#').trimEnd('/')
        val ok = id.length in 1..128 && id[0].isAsciiAlnum() && id.all { it.isAsciiAlnum() || it == '-' || it == '_' }
        return id.takeIf { ok }
    }

    private fun Char.isAsciiAlnum() = this in 'a'..'z' || this in 'A'..'Z' || this in '0'..'9'

    fun parseJoin(url: String): String? {
        val rest = url.trim().removePrefix("pooltime://").takeIf { it != url.trim() } ?: return null
        if (!rest.startsWith("join")) return null
        val q = rest.substringAfter("code=", "").substringBefore('&')
        val path = rest.removePrefix("join").trimStart('/').substringBefore('?')
        return (q.ifEmpty { path }).takeIf { dev.pooltime.core.proto.JoinCode.looksLikeCode(it) }
    }
}
