package dev.pooltime.core.net

/** One server-sent event: `event` is null when the stream named none (the default `message`). */
data class SseEvent(val event: String?, val data: String, val id: String? = null)

/**
 * Incremental SSE parser (the event-stream format of the HTML spec): feed it text as it arrives in
 * any chunking; complete events come out. LF, CR and CRLF line ends, `:` comments, multi-line `data`.
 */
class SseParser(private val maxLine: Int = DEFAULT_MAX_LINE) {
    private val line = StringBuilder()
    private var skipLf = false
    private var event: String? = null
    private val data = StringBuilder()
    private var hasData = false
    private var id: String? = null

    fun push(chunk: String): List<SseEvent> {
        val out = ArrayList<SseEvent>()
        for (c in chunk) {
            if (skipLf) {
                skipLf = false
                if (c == '\n') continue
            }
            when (c) {
                '\r' -> {
                    skipLf = true
                    endLine(out)
                }
                '\n' -> endLine(out)
                else -> {
                    if (line.length >= maxLine) throw SseException("event stream line longer than $maxLine")
                    line.append(c)
                }
            }
        }
        return out
    }

    /** The end of the stream: a last event without its blank line is dropped, as the spec says. */
    fun finish() {
        line.clear()
        reset()
    }

    private fun endLine(out: MutableList<SseEvent>) {
        val l = line.toString()
        line.clear()
        if (l.isEmpty()) {
            if (hasData) out += SseEvent(event, data.toString(), id)
            reset()
            return
        }
        if (l.startsWith(':')) return
        val colon = l.indexOf(':')
        val field = if (colon < 0) l else l.substring(0, colon)
        var value = if (colon < 0) "" else l.substring(colon + 1)
        if (value.startsWith(' ')) value = value.substring(1)
        when (field) {
            "event" -> event = value
            "data" -> {
                if (hasData) data.append('\n')
                data.append(value)
                hasData = true
            }
            "id" -> id = value
        }
    }

    private fun reset() {
        event = null
        data.clear()
        hasData = false
    }

    companion object {
        const val DEFAULT_MAX_LINE: Int = 16 shl 20
    }
}

class SseException(message: String) : Exception(message)
