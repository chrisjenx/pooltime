package dev.pooltime.core.repo

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.net.machineOffline
import dev.pooltime.core.net.TranscriptEvent
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.withContext
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

data class TranscriptState(
    /** The session's own entries, oldest first. */
    val entries: List<TranscriptEntry> = emptyList(),
    /** Subagent entries by agent id, oldest first. */
    val subagents: Map<String, List<TranscriptEntry>> = emptyMap(),
    /** Where older history ends; null once the start is loaded. */
    val before: Long? = null,
    val loaded: Boolean = false,
    /**
     * Why nothing is shown yet: the first page failed, or did not come within the load timeout.
     * Shown with Retry instead of the spinner (attempts go on meanwhile); cleared by a page.
     */
    val loadError: String? = null,
    val loadingOlder: Boolean = false,
    /** The last older page failed: no more are asked for until [TranscriptRepository.retryOlder]. */
    val olderError: String? = null,
    /** Bumped each time an older page request ends (loaded, empty, dropped or failed). */
    val olderLoads: Int = 0,
    val link: Link = Link.Idle,
    /** The session's agent (409) or the server (404/405: no transcript route) predates
     *  transcripts: show the peek instead. */
    val unsupported: Boolean = false,
    /** When the last live batch arrived (ms), for measuring and "updated" labels. */
    val receivedAt: Long = 0,
    /** What is shown came from the device cache; the server's history has not answered yet. */
    val cached: Boolean = false,
    /**
     * Bumped each time the server's history replaced what was shown (the first page, a reconnect
     * from scratch, or a reset after a rewind): the list then goes to the newest message.
     */
    val generation: Int = 0,
)

/**
 * One session's live transcript: the server's `history` page, then each pushed batch, with
 * reconnects that resume from the last position (so nothing is missed or repeated) and paging back
 * on demand. Follows only between [start] and [stop] (the screen being visible).
 */
class TranscriptRepository(
    private val connection: ConnectionRepository,
    sessionId: String,
    private val scope: CoroutineScope,
    private val backoffMin: Duration = 1.seconds,
    private val backoffMax: Duration = 15.seconds,
    /** How long the first page may take before the spinner gives way to an error with Retry. */
    private val loadTimeout: Duration = 30.seconds,
    private val clock: () -> Long = ::nowMs,
    private val log: (String) -> Unit = {},
    private val cache: TranscriptCache? = null,
    /** Where the stream's bytes are read and decoded: off the main thread (pages can be ~1 MB). */
    private val io: CoroutineDispatcher = Dispatchers.Default,
) {
    /** The id the transcript is asked for: the session's, or the one it was followed to ([retarget]). */
    var sessionId: String = sessionId
        private set

    /** The cached copy stays under the id the screen was opened with. */
    private val cacheKey = sessionId

    private val _state = MutableStateFlow(TranscriptState())
    val state: StateFlow<TranscriptState> = _state.asStateFlow()
    private var job: Job? = null
    private var after: Long? = null
    private val seen = HashSet<String>()

    /** When [start] was last called, for the open-time measurements in the debug log. */
    private var startedAt = 0L
    private var saveJob: Job? = null

    fun start() {
        if (job?.isActive == true || _state.value.unsupported) return
        startedAt = clock()
        log("transcript $sessionId: open")
        launchFollow()
    }

    /** Follow from scratch, watching that the first page comes within [loadTimeout]. */
    private fun launchFollow() {
        job = scope.launch {
            if (!_state.value.loaded) showCached()
            val watch = launch {
                delay(loadTimeout)
                _state.update {
                    if (it.loaded || it.loadError != null) it
                    else it.copy(loadError = "The conversation didn't load in ${loadTimeout.inWholeSeconds} s" + (linkReason(it.link)?.let { r -> ": $r" } ?: "."))
                }
            }
            try {
                follow()
            } finally {
                watch.cancel()
            }
        }
    }

    /**
     * Retry now, after the first page failed or did not come: ask again at once from the last
     * position (the attempts already going on may be waiting out a backoff).
     */
    fun retry() {
        if (_state.value.unsupported) return
        log("transcript $sessionId: retry")
        job?.cancel()
        _state.update { it.copy(loadError = null) }
        launchFollow()
    }

    private fun linkReason(link: Link): String? = when (link) {
        is Link.Reconnecting -> link.error?.message
        is Link.Failed -> link.error.message
        else -> null
    }?.takeIf { it.isNotBlank() }

    /**
     * Follow again from the last position, if following now and the stream is not live: after a
     * rewind, a reconnect gets the reset page (a live stream gets it pushed anyway).
     */
    fun reconnect() {
        if (job?.isActive != true || _state.value.link == Link.Live) return
        job?.cancel()
        job = scope.launch { follow() }
    }

    /**
     * Ask for the transcript under [id] from now on (the session was listed under a new id): a
     * live follow starts again from where it was.
     */
    fun retarget(id: String) {
        if (id == sessionId) return
        log("transcript $sessionId: now $id")
        sessionId = id
        if (job?.isActive == true) {
            job?.cancel()
            job = scope.launch { follow() }
        }
    }

    /** Show the device's copy (if nothing is shown yet) without following: the session's machine is offline. */
    fun showCache() {
        if (_state.value.loaded) return
        scope.launch { showCached() }
    }

    fun stop() {
        job?.cancel()
        job = null
        _state.update { it.copy(link = Link.Idle) }
        saveSoon(0)
    }

    /** The device's copy of the newest entries, at once, while the stream connects. */
    private suspend fun showCached() {
        val c = cache ?: return
        val saved = withContext(io) { runCatching { c.load(cacheKey) }.getOrNull() } ?: return
        if (_state.value.loaded) return
        seen.clear()
        _state.update { merge(it.copy(entries = emptyList(), subagents = emptyMap(), before = saved.before), saved.entries).copy(loaded = true, cached = true) }
        log("transcript $sessionId: cached copy shown after ${clock() - startedAt} ms (${saved.entries.size} entries)")
    }

    /** Save the newest entries for the next open, [delayMs] after the last change. */
    private fun saveSoon(delayMs: Long = 2_000) {
        val c = cache ?: return
        saveJob?.cancel()
        saveJob = scope.launch {
            if (delayMs > 0) delay(delayMs)
            val s = _state.value
            if (!s.loaded || s.cached || s.entries.isEmpty()) return@launch
            withContext(io) { runCatching { c.save(cacheKey, s.entries, s.before) } }
        }
    }

    private fun keyOf(e: TranscriptEntry) = (e.agentId ?: "") + "/" + e.uuid.ifEmpty { "o${e.offset}" }

    /** Fold new entries in (dedupe by uuid); older ones go first when [older]. */
    private fun merge(s: TranscriptState, incoming: List<TranscriptEntry>, older: Boolean = false): TranscriptState {
        val fresh = incoming.filter { seen.add(keyOf(it)) }
        if (fresh.isEmpty()) return s
        val (sub, main) = fresh.partition { it.agentId != null }
        val entries = if (main.isEmpty()) s.entries else if (older) main + s.entries else s.entries + main
        val subs = if (sub.isEmpty()) s.subagents else {
            val m = s.subagents.toMutableMap()
            for ((id, list) in sub.groupBy { it.agentId!! }) m[id] = if (older) list + m[id].orEmpty() else m[id].orEmpty() + list
            m
        }
        return s.copy(entries = entries, subagents = subs)
    }

    private suspend fun follow() {
        var wait = backoffMin
        // The server ended a stream it had served: a newer one has taken over.
        var ended = false
        while (true) {
            val api = connection.api() ?: return
            if (!ended) _state.update { if (it.link is Link.Reconnecting) it else it.copy(link = Link.Connecting) }
            ended = false
            var error: ApiError? = null
            var heard = false
            try {
                api.transcript(sessionId, after).flowOn(io).collect { ev ->
                    heard = true
                    wait = backoffMin
                    when (ev) {
                        is TranscriptEvent.History -> {
                            val p = ev.page
                            val resumed = after != null && !p.reset
                            if (!resumed) seen.clear()
                            _state.update {
                                val base = if (resumed) it else it.copy(entries = emptyList(), subagents = emptyMap(), before = p.before, generation = it.generation + 1, olderError = null)
                                merge(base, p.entries).copy(loaded = true, cached = false, link = Link.Live, loadError = null)
                            }
                            after = p.after
                            if (!resumed) log("transcript $sessionId: history (${p.entries.size} entries) after ${clock() - startedAt} ms")
                            saveSoon()
                        }
                        is TranscriptEvent.Entries -> {
                            val now = clock()
                            _state.update { merge(it, ev.push.entries).copy(link = Link.Live, receivedAt = now) }
                            after = ev.push.after
                            saveSoon()
                            log("transcript batch at $now (${ev.push.entries.size} entries)")
                        }
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: ApiError) {
                error = e
            } catch (e: Exception) {
                error = FleetApi.mapNetworkError(e)
            }
            // Asked again at once, and nothing is said of it.
            if (error == null && heard) {
                ended = true
                delay(AGAIN_AFTER_END)
                continue
            }
            // Nothing shown yet: say why rather than spin (the attempts go on, and Retry asks at once).
            if (error != null && !_state.value.loaded && !error.machineOffline()) {
                val why = error.message?.takeIf { it.isNotBlank() } ?: "the server didn't answer"
                _state.update { if (it.loaded) it else it.copy(loadError = "Couldn't load the conversation: $why") }
            }
            // The session's machine is offline: it comes back with it, so keep trying (slowly).
            if (error != null && error.machineOffline()) {
                _state.update { it.copy(link = Link.Reconnecting(error)) }
                delay(backoffMax)
                continue
            }
            if (error is ApiError.Server && error.status in UNSUPPORTED) {
                _state.update { it.copy(unsupported = true, link = Link.Idle) }
                return
            }
            if (error is ApiError.Unauthorized || error is ApiError.VersionMismatch || error is ApiError.CertificateMismatch ||
                (error is ApiError.Server && error.status == 404)
            ) {
                _state.update { it.copy(link = Link.Failed(error)) }
                return
            }
            _state.update { it.copy(link = Link.Reconnecting(error)) }
            delay(wait)
            wait = (wait * 2).coerceAtMost(backoffMax)
        }
    }

    /**
     * Load the page before the oldest entry shown: one request at a time, none after the start or
     * while the last one failed. A page that lands after the history was replaced (a rewind's reset,
     * a reconnect from scratch) belongs to the old rows and is dropped.
     */
    suspend fun loadOlder() {
        val s = _state.value
        val before = s.before ?: return
        if (s.loadingOlder || s.olderError != null) return
        val api = connection.api() ?: return
        val generation = s.generation
        _state.update { it.copy(loadingOlder = true) }
        try {
            val page = api.transcriptPage(sessionId, before = before)
            _state.update {
                val ended = it.copy(loadingOlder = false, olderLoads = it.olderLoads + 1)
                if (it.generation != generation || it.before != before) return@update ended
                // A page that does not go further back is the start: asking again would loop.
                merge(ended, page.entries, older = true).copy(before = page.before?.takeIf { b -> b < before })
            }
        } catch (e: CancellationException) {
            _state.update { it.copy(loadingOlder = false, olderLoads = it.olderLoads + 1) }
            throw e
        } catch (e: Exception) {
            val msg = (e as? ApiError)?.message ?: e.message ?: "the page failed"
            _state.update { it.copy(loadingOlder = false, olderError = msg, olderLoads = it.olderLoads + 1) }
        }
    }

    /** Retry after a failed older page. */
    suspend fun retryOlder() {
        _state.update { it.copy(olderError = null) }
        loadOlder()
    }

    /** Load a subagent's transcript so far (its live entries arrive with the session's). */
    suspend fun loadSubagent(agentId: String) {
        val api = connection.api() ?: return
        try {
            val page = api.transcriptPage(sessionId, agent = agentId, limit = 200)
            _state.update { merge(it, page.entries.map { e -> e.copy(agentId = agentId) }, older = true) }
        } catch (e: Exception) {
            if (e is CancellationException) throw e
        }
    }
}

/** Answers meaning "no transcripts here": an old agent (409) or a server without the route. */
private val UNSUPPORTED = setOf(404, 405, 409)
