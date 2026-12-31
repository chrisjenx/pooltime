package dev.pooltime.core.board

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.LastMessage
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

/**
 * What sessions said last, for those that a board has a question of in their text ([look]). It is read
 * from the session's machine once, and again when its row says that the session did something since.
 *
 * One thread, as [BoardAnswers].
 */
class LastSaid(
    private val scope: CoroutineScope,
    /** Counts ms, whatever the wall clock does. */
    private val ticks: () -> Long,
    /** Asks the machine; null where it can't tell. */
    private val peek: suspend (session: String) -> LastMessage?,
) {
    /** [last] null: it is known that there is none to answer. */
    class Read(val last: LastMessage?) {
        /** The line of it that asks. */
        val line: String? by lazy { last?.let { askingLine(it.text) } }

        /** It may ask something; so may what isn't known. */
        val asks: Boolean by lazy { last?.let { asksAnything(it.text) } ?: true }
    }

    private class Place {
        var read: Read? = null

        /** The session as its row was when it was asked. */
        var row: List<Any?>? = null
        var failed: Long? = null
        var again = false

        /** So many times it was read. */
        var times = 0
        var loading: Job? = null
    }

    private val places = HashMap<String, Place>()
    private val _changes = MutableStateFlow(0)

    /** The sessions that were asked. */
    val sessions: Set<String> get() = places.keys

    /** Something was read, or couldn't be; [onRead] was told before. */
    val changes: StateFlow<Int> = _changes.asStateFlow()
    var onRead: () -> Unit = {}

    fun of(session: String): Read? = places[session]?.read

    /** Nothing is known of [session] yet, and will be in a moment. */
    fun reading(session: String): Boolean = places[session]?.let { it.read == null && it.loading?.isActive == true } == true

    /** Read it where that may tell something new; [now]: whatever is known. */
    fun look(s: FleetSession, now: Boolean = false) {
        val p = places.getOrPut(s.sessionId) { Place() }
        val row = listOf(s.machine, s.state, s.status, s.activity?.kind, s.needs, s.finishedAt, s.detail)
        val retry = p.failed?.let { ticks() - it >= RETRY_MS } == true
        if (!now && row == p.row && !retry) return
        p.row = row
        if (p.loading?.isActive == true) {
            // What is on its way may be older than this.
            p.again = true
            return
        }
        p.loading = scope.launch {
            do {
                p.again = false
                try {
                    p.read = Read(peek(s.sessionId))
                    p.times++
                    p.failed = null
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Exception) {
                    // What it said before may be over.
                    p.read = null
                    p.failed = ticks()
                }
            } while (p.again)
            p.loading = null
            onRead()
            _changes.value++
        }
    }

    /** Read it anew: the number of that reading, for [since]. */
    fun ask(s: FleetSession): Int {
        look(s, now = true)
        return places.getValue(s.sessionId).let { it.times + if (it.again) 2 else 1 }
    }

    /** What reading [number], or one after it, found; null while there is none. */
    fun since(session: String, number: Int): Read? = places[session]?.takeIf { it.times >= number }?.read

    /** [session] is at something: what it said before is read again once it isn't. */
    fun stale(session: String) {
        places[session]?.row = null
    }

    fun clear() {
        places.values.forEach { it.loading?.cancel() }
        places.clear()
    }

    companion object {
        private const val RETRY_MS = 10_000L
    }
}
