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

/**
 * A relative link in a file being viewed (`docs/a.png`, `../notes.md#next`) as an absolute path
 * next to [file]; null for anything with a scheme, an absolute path, or a bare `#anchor`. The agent
 * still decides whether the result may be read.
 */
fun relativeFileLink(file: String, link: String): String? {
    val l = link.trim().substringBefore('#').substringBefore('?')
    if (l.isEmpty() || l.startsWith("/") || ':' in l.substringBefore('/')) return null
    val parts = file.substringBeforeLast('/').split('/').toMutableList()
    for (seg in l.split('/')) {
        when (seg) {
            "", "." -> {}
            ".." -> if (parts.size > 1) parts.removeAt(parts.size - 1)
            else -> parts += seg.replace("%20", " ")
        }
    }
    return parts.joinToString("/").ifEmpty { "/" }
}
