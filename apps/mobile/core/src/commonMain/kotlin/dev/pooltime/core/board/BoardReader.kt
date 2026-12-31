package dev.pooltime.core.board

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** Whose board [s] publishes: its job, which stays when the session's id changes. */
fun boardKey(s: FleetSession): String = s.jobId.ifEmpty { s.sessionId }

/**
 * The newest board of each session that someone looks at ([watch]) or that an answer waits for
 * ([needed]), whether its screen is open or not. A file is fetched when the version on its session
 * is another than the one read, never by polling; the version is made of the content, so the board
 * read is the newest one exactly while the session's live row names its version ([current]).
 *
 * One thread, as [BoardAnswers].
 */
class BoardReader(
    private val fleet: StateFlow<SessionsState>,
    private val connection: ConnectionRepository,
    private val cache: BoardCache,
    private val scope: CoroutineScope,
    private val compute: CoroutineDispatcher = Dispatchers.Default,
    private val clock: () -> Long = ::nowMs,
) {
    /** What is known of a board. [error]: why the newest isn't here. */
    data class Reading(val board: Board? = null, val version: String? = null, val at: Long? = null, val error: String? = null)

    private class Place(first: Reading) {
        /** The board last read; [reading] has it once the answers were held against it ([onRead]). */
        var newest = first
        val reading = MutableStateFlow(first)
        var watchers = 0

        /** The version last asked for: a failure is tried again after a wait, not on the next snapshot. */
        var tried: String? = null
        var tries = 0
        var live = false

        /** The session is there and has published no board since then. */
        var noneSince: Long? = null

        /** It isn't tried again by itself. */
        var gaveUp = false
        var turning = false
        var loading: Job? = null
        var retry: Job? = null
    }

    private val places = HashMap<String, Place>()

    /** The boards that answers on this device wait for. */
    var needed: () -> Set<String> = { emptySet() }

    /** Told whose board was read anew, before [reading] has it. */
    var onRead: (String) -> Unit = {}

    init {
        scope.launch { fleet.collect { look() } }
    }

    private fun place(key: String): Place = places.getOrPut(key) {
        Place(
            cache.load(key)?.let { saved ->
                // It was read before it was kept.
                runCatching { Reading(parseBoard(saved.text), saved.version, saved.at) }.getOrNull()
            } ?: Reading(),
        )
    }

    fun reading(key: String): StateFlow<Reading> = place(key).reading.asStateFlow()

    fun watch(key: String) {
        place(key).watchers++
        look(key)
    }

    fun unwatch(key: String) {
        places[key]?.let { it.watchers-- }
    }

    /** The session that publishes board [key], as the fleet lists it now. */
    fun session(key: String): FleetSession? {
        val snap = fleet.value.snapshot ?: return null
        val here = snap.sessions.filter { boardKey(it) == key }
        return here.firstOrNull { boardOf(it) != null } ?: here.firstOrNull() ?: snap.offlineSessions.firstOrNull { boardKey(it) == key }
    }

    /** That session (the one that publishes board [key]), while what is known of it is the server's and current. */
    fun live(key: String): FleetSession? {
        val f = fleet.value
        if (f.link != Link.Live || f.cached) return null
        return session(key)?.takeIf { s -> f.snapshot?.sessions?.any { it.sessionId == s.sessionId } == true }
    }

    /** The board of [key] when it is known to be the newest; null while that isn't known. */
    fun current(key: String): Board? {
        if (withdrawn(key)) return Board("", emptyList())
        val version = boardOf(live(key))?.version ?: return null
        return place(key).newest.takeIf { it.version == version }?.board
    }

    /** A newer board of [key] was read, and [reading] has it in a moment: the answers were held against it already. */
    fun turning(key: String): Boolean = place(key).turning

    /** The newest board of [key] that was read, also from this device: its session or machine may be away. */
    fun known(key: String): Board? = current(key) ?: place(key).newest.board

    /**
     * The session of [key] has had no board for a while: it took its questions back. Not at once, as
     * a session that was moved or started again writes its board a moment later.
     */
    fun withdrawn(key: String): Boolean = live(key).let { s -> s != null && boardOf(s) == null } && places[key]?.noneSince?.let { clock() - it >= WITHDRAWN_MS } == true

    private fun lookForNone(key: String, p: Place, s: FleetSession?) {
        if (s == null || boardOf(s) != null) {
            p.noneSince = null
        } else if (p.noneSince == null) {
            val since = clock()
            p.noneSince = since
            scope.launch {
                delay(WITHDRAWN_MS)
                if (p.noneSince == since) onRead(key)
            }
        }
    }

    /** Fetch what is missing: the fleet changed, or what is [needed] did. */
    fun look() {
        for (key in places.filterValues { it.watchers > 0 }.keys + needed()) look(key)
    }

    private fun look(key: String) {
        val p = place(key)
        val s = live(key)
        val was = p.live
        p.live = s != null
        lookForNone(key, p, s)
        if (s != null && (!was || boardOf(s)?.version != p.tried || (p.gaveUp && key in needed()))) {
            p.tries = 0
            fetch(key)
        }
    }

    /** Ask for the list again now. */
    fun reload(key: String) {
        val p = place(key)
        p.tries = 0
        p.retry?.cancel()
        p.reading.value = p.reading.value.copy(error = null)
        fetch(key)
    }

    /** Get the file if its version is another than the one read. One at a time; the newest version wins. */
    private fun fetch(key: String) {
        val p = place(key)
        val s = live(key) ?: return
        val info = boardOf(s) ?: return
        if (p.loading?.isActive == true) return
        p.tried = info.version
        p.gaveUp = false
        p.retry?.cancel()
        val now = p.reading.value
        if (info.version == now.version && now.board != null) {
            p.reading.value = now.copy(error = null)
            return
        }
        p.loading = scope.launch {
            var again = false
            try {
                val api = connection.api() ?: error("not joined")
                val text = withTimeout(FETCH_MS) { api.file(s.machine, info.path, s.sessionId) }.decodeToString()
                val read = withContext(compute) { parseBoard(text) }
                val at = clock()
                p.newest = Reading(read, info.version, at)
                p.tries = 0
                val snap = fleet.value.snapshot
                // Only a copy: on a full disk there is none.
                runCatching { cache.save(key, BoardCache.Saved(text, info.version, at), snap?.let { it.sessions + it.offlineSessions }.orEmpty().map(::boardKey)) }
                p.turning = true
                try {
                    onRead(key)
                } finally {
                    p.turning = false
                }
                p.reading.value = p.newest
            } catch (e: TimeoutCancellationException) {
                failed(p, "${s.machine} didn't send it in ${FETCH_MS / 1000} s")
                again = true
            } catch (e: CancellationException) {
                throw e
            } catch (e: BoardUnreadable) {
                failed(p, e.message)
            } catch (e: Exception) {
                failed(p, e.message ?: "it could not be read")
                again = true
            }
            p.loading = null
            when {
                // It changed again meanwhile.
                boardOf(live(key))?.version.let { it != null && it != p.tried } -> {
                    p.tries = 0
                    fetch(key)
                }
                again && (p.tries < RETRIES.size || key in needed()) -> {
                    val wait = RETRIES[minOf(p.tries++, RETRIES.lastIndex)]
                    p.retry = scope.launch {
                        delay(wait)
                        fetch(key)
                    }
                }
                else -> p.gaveUp = again
            }
        }
    }

    private fun failed(p: Place, why: String?) {
        p.reading.value = p.reading.value.copy(error = why)
    }

    /** Leaving the fleet leaves none of its content behind. */
    fun clearAll() {
        for (p in places.values) {
            p.loading?.cancel()
            p.retry?.cancel()
        }
        places.clear()
        cache.clearAll()
    }

    companion object {
        /** So long a session may be without its board before its questions count as taken back. */
        const val WITHDRAWN_MS = 60_000L

        /** A board is at most 256 KiB. */
        private const val FETCH_MS = 30_000L

        /** Waits before a list that could not be fetched is tried again by itself; the last one again and again while an answer waits for it. */
        private val RETRIES = listOf(2_000L, 5_000L, 15_000L, 30_000L)
    }
}
