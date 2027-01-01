package dev.pooltime.core.lists

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.store.FileCache
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable

/** The assistants' lists as they were last read. */
data class ListsState(
    /** The oldest first. Empty: none, or a server that keeps none. */
    val lists: List<OwnerList> = emptyList(),
    /** They were read at least once. */
    val loaded: Boolean = false,
    /** When, by this phone's clock (Unix ms). */
    val at: Long? = null,
    /** Why the newest isn't here; nothing of what is on one. */
    val error: String? = null,
    /** Those that the last reading didn't get: they are as they were before. */
    val old: Set<String> = emptySet(),
)

/**
 * The assistants' lists, for as long as a screen shows them ([watch]). The server tells nobody that one
 * changed, so it is asked: every [OFTEN_MS] while a list is open, else every [SELDOM_MS]. One is read
 * again when its `rev` is another, or when the fleet's sessions are, as where a request stands hangs on
 * both.
 *
 * On the main thread, as its answers ([ListAnswers]).
 */
class Lists(
    private val fleet: StateFlow<SessionsState>,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
    /** Keeps the last ones on the device, for a start without a connection; unencrypted in the app's private cache, as the session list is. */
    private val files: FileCache? = null,
    private val api: suspend () -> FleetApi?,
) {
    /** Each list as it came. */
    private var texts = emptyMap<String, String>()
    private var savedAt = 0L
    private val _state = MutableStateFlow(load())
    val state: StateFlow<ListsState> = _state.asStateFlow()

    private var rows = 0
    private var open = 0
    private var loop: Job? = null
    private var reading: Job? = null

    /** They were asked for while they were being read: what that brings may be older. */
    private var twice = false

    /** The sessions' states that each list was read with, and when. */
    private var readWith = emptyMap<String, Pair<Int, Long>>()

    /** How far each set-up was when its list was read. */
    private var setUps = emptyMap<String, String>()

    init {
        // At once when the connection is there (again).
        scope.launch { fleet.map { it.link == Link.Live && !it.cached && keeps(it.snapshot) }.distinctUntilChanged().collect { if (it && watched) reload() } }
    }

    @Serializable
    private data class Saved(val at: Long = 0, val lists: List<String> = emptyList())

    private fun load(): ListsState {
        val saved = files?.read(FILE)?.let { runCatching { FleetJson.decodeFromString(Saved.serializer(), it) }.getOrNull() } ?: return ListsState()
        val lists = saved.lists.mapNotNull { text -> runCatching { parseList(text) }.getOrNull()?.let { it to text } }
        texts = lists.associate { (l, text) -> l.id to text }
        return ListsState(lists.map { it.first }, loaded = true, at = saved.at)
    }

    private fun save(now: Map<String, String>, at: Long) {
        // They are read every few seconds: when matters less than what.
        if (now == texts && at - savedAt < AGE_MS) return
        texts = now
        savedAt = at
        if (now.isEmpty()) files?.delete(FILE) else files?.write(FILE, FleetJson.encodeToString(Saved.serializer(), Saved(at, now.values.toList())))
    }

    private val watched: Boolean get() = rows + open > 0

    /** A screen shows them: [list] when one is open, else only what each of them needs. */
    fun watch(list: Boolean) {
        if (list) open++ else rows++
        again()
    }

    fun unwatch(list: Boolean) {
        if (list) open-- else rows--
        again()
    }

    private fun again() {
        loop?.cancel()
        loop = if (!watched) null else scope.launch {
            while (true) {
                read()
                delay(if (open > 0) OFTEN_MS else SELDOM_MS)
            }
        }
    }

    /** Ask for them again now: something was sent that changes one. */
    fun reload() {
        if (watched) again() else scope.launch { read() }
    }

    private fun read() {
        if (reading?.isActive == true) {
            twice = true
            return
        }
        reading = scope.launch {
            do {
                twice = false
                readOnce()
            } while (twice)
        }
    }

    private suspend fun readOnce() {
        val s = fleet.value
        if (s.link != Link.Live || s.cached) return
        if (!keeps(s.snapshot)) {
            save(emptyMap(), clock())
            _state.value = ListsState(loaded = true, at = clock())
            return
        }
        try {
            val from = api() ?: return
            val sessions = statesOf(s.snapshot)
            val was = _state.value.lists.associateBy { it.id }
            var error: String? = null
            val old = HashSet<String>()
            val now = clock()
            val with = HashMap(readWith)
            val far = HashMap(setUps)
            val came = HashMap(texts)
            val heads = parseHeads(from.lists())
            val lists = heads.mapNotNull { head ->
                val known = was[head.id]
                val (then, at) = with[head.id] ?: (null to 0L)
                // Where a request stands also changes with the time.
                if (known?.rev == head.rev && far[head.id] == head.setUp && then == sessions && now - at < AGE_MS) return@mapNotNull known
                try {
                    from.list(head.id).let { text -> parseList(text).also { came[head.id] = text } }.also {
                        with[head.id] = sessions to now
                        far[head.id] = head.setUp
                    }
                } catch (e: ListUnreadable) {
                    error = e.message
                    old += head.id
                    known
                } catch (e: ApiError.Unreachable) {
                    // The others may be read all the same.
                    error = e.message
                    old += head.id
                    known
                } catch (e: ApiError.Server) {
                    // Deleted since.
                    if (e.status == 404) return@mapNotNull null
                    error = e.message
                    old += head.id
                    known
                }
            }
            readWith = with
            val its = heads.associate { it.id to it.sessions }
            setUps = far
            save(lists.mapNotNull { l -> came[l.id]?.let { l.id to it } }.toMap(), clock())
            _state.value = ListsState(lists.map { it.copy(sessions = its[it.id]) }, loaded = true, at = clock(), error = error, old = old)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _state.value = _state.value.copy(error = e.message ?: "they could not be read", old = emptySet())
        }
    }

    /** Leaving the fleet leaves nothing of them behind. */
    fun clearAll() {
        reading?.cancel()
        readWith = emptyMap()
        setUps = emptyMap()
        texts = emptyMap()
        savedAt = 0
        files?.delete(FILE)
        _state.value = ListsState()
    }

    private fun keeps(s: Snapshot?): Boolean = s != null && ServerCapability.LISTS in s.serverCapabilities

    /** Stands for which sessions are there and how they are. */
    private fun statesOf(s: Snapshot?): Int =
        s?.sessions.orEmpty().map { listOf(it.sessionId, it.state, it.status, it.needs != null, it.needsYou?.since, it.with != null, it.activity?.kind) }.sortedBy { it.first().toString() }.hashCode()

    companion object {
        private const val FILE = "lists.json"
        const val OFTEN_MS = 5_000L
        const val SELDOM_MS = 30_000L

        /** One is read anew after this, also when nothing seems to have changed. */
        const val AGE_MS = 60_000L
    }
}
