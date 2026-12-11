package dev.pooltime.core.util

/**
 * [url] when it is an `http`/`https` link, else null. Links in transcripts, model answers and
 * server data are untrusted: other schemes (`intent:`, `javascript:`, `file:`, custom app schemes)
 * are never handed to the system.
 */
fun webLink(url: String): String? {
    val u = url.trim()
    val scheme = u.substringBefore(':', "").lowercase()
    if (scheme != "http" && scheme != "https") return null
    val rest = u.substring(scheme.length + 1)
    return u.takeIf { rest.startsWith("//") && rest.length > 2 && u.none { it.isWhitespace() || it.isISOControl() } }
}
