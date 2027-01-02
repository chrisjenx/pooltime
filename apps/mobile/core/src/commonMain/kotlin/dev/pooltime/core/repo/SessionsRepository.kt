package dev.pooltime.core.repo

import dev.pooltime.core.model.withModelChange
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.outbox.After
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.ShownQuestion
import dev.pooltime.core.prompt.withoutCall
import dev.pooltime.core.proto.Activity
import dev.pooltime.core.proto.ActivityKind
import dev.pooltime.core.proto.Automated
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MoveRecord
import dev.pooltime.core.proto.MoveStarted
import dev.pooltime.core.proto.MoveStep
import dev.pooltime.core.proto.Moving
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.MovePhase
import dev.pooltime.core.sessions.movePhase
import dev.pooltime.core.sessions.sameFlag
import dev.pooltime.core.store.FileCache
import dev.pooltime.core.sessions.asksAnew
import dev.pooltime.core.sessions.byItsBoard
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.Duration.Companion.milliseconds

/** The pause before following again after the server ended a stream that had answered. */
internal val AGAIN_AFTER_END = 200.milliseconds

/** How the live stream to the fleet server stands. */
sealed interface Link {
    /** Not following (not joined, or the app is in the background). */
    data object Idle : Link
    data object Connecting : Link
    data object Live : Link

    /** The stream dropped; retrying after a backoff. */
    data class Reconnecting(val error: ApiError?) : Link

    /** Retrying would not help (revoked token, protocol mismatch, certificate changed). */
    data class Failed(val error: ApiError) : Link
}

data class SessionsState(
    /** The last snapshot (from the stream, or the cache until the stream answers), with pending
     *  optimistic changes applied. */
    val snapshot: Snapshot? = null,
    val link: Link = Link.Idle,
    /** Unix ms of the last snapshot from the server. */
    val updatedAt: Long? = null,
    /** The snapshot shown came from the device cache, not (yet) from the server. */
    val cached: Boolean = false,
)

/** An action already shown in the list while the server and agent carry it out. */
private class Pending(val sessionId: String, val change: (FleetSession) -> FleetSession?) {
    /** Unix ms after which server snapshots win again; null while the command is in flight. */
    var until: Long? = null
}

/** News seen on this device, up to that of [at], until the server says so too. */
private class SeenNews(val at: Long) {
    /** Unix ms of the last try, and whether one is under way or the server took it. */
    var tried: Long? = null
    var going = false
    var taken = false
}

/**
 * The fleet's sessions, pushed by the server over `/fleet/v1/events` (SSE): no polling. The stream
 * reconnects with backoff and every (re)connect starts with a full snapshot, so nothing is missed.
 * [start]/[stop] follow the app's foreground; the last snapshot is cached on the device so the list
 * shows at once on launch. Session actions are applied to the list immediately (optimistic) and the
 * server's snapshots take over once the agent has had time to report the result.
 */
class SessionsRepository(
    private val connection: ConnectionRepository,
    private val scope: CoroutineScope,
    private val backoffMin: Duration = 1.seconds,
    private val backoffMax: Duration = 15.seconds,
    private val cache: FileCache? = null,
    /** How long an applied action outlives its command's answer (the agent's next report). */
    private val settleMs: Long = 4_000,
    private val log: (String) -> Unit = {},
    private val clock: () -> Long = ::nowMs,
) {
    private val _state = MutableStateFlow(loadCached())
    val state: StateFlow<SessionsState> = _state.asStateFlow()
    private var job: Job? = null
    /** The snapshot without the [pending] changes: the server's last, or the device's copy until then. */
    private var server: Snapshot? = _state.value.snapshot
    /** How many snapshots of the server's have come in; under [lock]. */
    private var lists = 0
    private val pending = mutableListOf<Pending>()

    /** By session id; under [lock]. */
    private val seenNews = HashMap<String, SeenNews>()

    /** Guards [server], [seenNews] and [pending]: the stream and actions touch them from different coroutines. */
    private val lock = Mutex()

    private fun loadCached(): SessionsState {
        val text = cache?.read(CACHE) ?: return SessionsState()
        val snap = runCatching { FleetJson.decodeFromString(Snapshot.serializer(), text) }.getOrNull() ?: return SessionsState()
        return SessionsState(snapshot = snap.read(), cached = true)
    }

    /** As everything here takes it: see [byItsBoard]. */
    private fun Snapshot.read() = copy(sessions = sessions.map(::byItsBoard), offlineSessions = offlineSessions.map(::byItsBoard))

    /** The only way a snapshot of the server's comes in; under [lock]. */
    private fun take(snap: Snapshot): Snapshot = snap.read().also {
        server = it
        lists++
    }

    /** Start (or resume) following the stream; a no-op while it already runs. */
    fun start() {
        if (job?.isActive == true) return
        job = scope.launch { follow() }
    }

    /** Pause (app in the background): the last snapshot stays for an instant resume. */
    fun stop() {
        job?.cancel()
        job = null
        _state.update { it.copy(link = Link.Idle) }
    }

    /** After leaving or re-joining: forget the old fleet. */
    fun reset() {
        stop()
        server = null
        pending.clear() // stopped: nothing else touches it now
        seenNews.clear()
        cache?.delete(CACHE)
        _state.value = SessionsState()
    }

    private suspend fun follow() {
        var wait = backoffMin
        // The server ended a stream it had served: a newer one has taken over.
        var ended = false
        while (true) {
            val api = connection.api() ?: run {
                _state.update { it.copy(link = Link.Idle) }
                return
            }
            if (!ended) _state.update { if (it.link is Link.Reconnecting) it else it.copy(link = Link.Connecting) }
            ended = false
            var error: ApiError? = null
            var heard = false
            try {
                api.events().collect { snap ->
                    heard = true
                    wait = backoffMin
                    onServerSnapshot(snap)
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
            if (error.isFatal()) {
                _state.update { it.copy(link = Link.Failed(error!!)) }
                return
            }
            _state.update { it.copy(link = Link.Reconnecting(error)) }
            delay(wait)
            wait = (wait * 2).coerceAtMost(backoffMax)
        }
    }

    private suspend fun onServerSnapshot(snap: Snapshot) {
        val now = clock()
        log("snapshot received at $now (${snap.sessions.size} sessions)")
        lock.withLock {
            _state.value = SessionsState(applyPending(take(snap), now), Link.Live, now)
            tellSeen(now)
        }
        val kept = snap.copy(sessions = snap.sessions.map(::withoutCall), offlineSessions = snap.offlineSessions.map(::withoutCall))
        cache?.write(CACHE, FleetJson.encodeToString(Snapshot.serializer(), kept))
    }

    private fun applyPending(snap: Snapshot, now: Long): Snapshot {
        pending.removeAll { p -> p.until?.let { it < now } == true }
        if (pending.isEmpty() && seenNews.isEmpty()) return snap
        fun seen(s: FleetSession): FleetSession {
            val upTo = seenNews[s.sessionId]?.at ?: return s
            val news = s.news?.takeIf { !it.seen && it.at <= upTo } ?: return s
            return s.copy(news = news.copy(seen = true))
        }
        fun changed(rows: List<FleetSession>) = rows.mapNotNull { s ->
            pending.filter { it.sessionId == s.sessionId }.fold(seen(s) as FleetSession?) { acc, p -> acc?.let(p.change) }
        }
        return snap.copy(sessions = changed(snap.sessions), offlineSessions = changed(snap.offlineSessions))
    }

    private suspend fun republish() = lock.withLock {
        val base = server ?: _state.value.snapshot ?: return@withLock
        _state.update { it.copy(snapshot = applyPending(base, clock())) }
    }

    private fun ApiError?.isFatal() =
        this is ApiError.Unauthorized || this is ApiError.VersionMismatch || this is ApiError.CertificateMismatch

    /** A one-off snapshot (pull to refresh); also restarts a stopped or failed stream. */
    suspend fun refresh() {
        val api = connection.api() ?: return
        val snap = api.snapshot()
        lock.withLock {
            val read = take(snap)
            _state.update { it.copy(snapshot = applyPending(read, clock()), updatedAt = clock(), cached = false) }
            tellSeen(clock())
        }
        if (job?.isActive != true) start()
    }

    /**
     * Runs a session command, showing [change] (null removes the row) at once. On failure the change
     * is dropped and the error rethrown; on success it holds until the agent has reported.
     */
    private suspend fun <T> optimistic(sessionId: String?, change: ((FleetSession) -> FleetSession?)?, block: suspend (FleetApi) -> T): T {
        val api = connection.api() ?: throw ApiError.Unauthorized("not joined")
        val p = if (sessionId != null && change != null) Pending(sessionId, change).also { lock.withLock { pending += it } } else null
        if (p != null) republish()
        val before = lock.withLock { lists }
        try {
            val out = block(api)
            p?.let {
                lock.withLock { it.until = clock() + settleMs }
                // A list that came meanwhile may be the last for long: it shows once the change is over.
                // Without one the change stays, and where the stream is gone too: the list there is may be
                // from before the command took effect.
                scope.launch {
                    delay(settleMs + 1)
                    if (_state.value.link == Link.Live && lock.withLock { lists } > before) republish()
                }
            }
            return out
        } catch (e: Throwable) {
            p?.let { lock.withLock { pending.remove(it) } }
            republish()
            throw e
        }
    }

    suspend fun stopSession(id: String) = optimistic(id, { it.copy(state = SessionState.Stopped, status = null, finishedAt = clock()) }) { it.stop(id) }
    suspend fun removeSession(id: String) = optimistic(id, { null }) { it.remove(id) }
    suspend fun pin(id: String, pinned: Boolean) = optimistic(id, { it.copy(pinned = pinned) }) { it.pin(id, pinned) }
    suspend fun setAutomated(id: String, automated: Boolean) =
        optimistic(id, { it.copy(automated = if (automated) it.automated ?: Automated() else null) }) { it.setAutomated(id, automated) }
    suspend fun rename(id: String, name: String) = optimistic(id, { it.copy(name = name.trim()) }) { it.rename(id, name) }

    /** The flags dismissed on this device. */
    val dismissals = Dismissals(this, scope)

    /**
     * Dismiss [flag] of session [id]: off the list at once, and sent once [goes] says so; back
     * without a word when it says no. Another flag that shows up meanwhile stays.
     */
    internal suspend fun dismissFlag(id: String, flag: NeedsYou, goes: suspend () -> Boolean) {
        class TakenBack : Exception()
        try {
            optimistic(id, { s -> if (s.needsYou?.let { sameFlag(it, flag) } == true) s.copy(needsYou = null, dismissed = s.needsYou) else s }) {
                if (goes()) it.dismissFlag(id, flag.since) else throw TakenBack()
            }
        } catch (_: TakenBack) {
        }
    }

    /** The dialogs the server was told of, or is being told of ([answerBegun]). */
    private val begun = mutableSetOf<Pair<String, String>>()

    /** The owner began to answer [dialog] of session [id]: the server hears of it once, tried again for a while. */
    fun answerBegun(id: String, dialog: String) {
        scope.launch {
            if (!lock.withLock { begun.add(id to dialog) }) return@launch
            for (wait in BEGUN_AGAIN_MS) {
                try {
                    if (connection.api()?.answerBegun(id, dialog) != null) return@launch
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    // Tried again.
                }
                delay(wait)
            }
            // With the next pick.
            lock.withLock { begun.remove(id to dialog) }
        }
    }

    /**
     * The owner saw the news of session [id] up to the one told at [at]: every screen shows it so at
     * once, and the server hears of it, again while it still lists it as not seen.
     */
    fun seeNews(id: String, at: Long) {
        scope.launch {
            lock.withLock {
                if ((seenNews[id]?.at ?: -1) >= at) return@launch
                val listed = server?.let { it.sessions + it.offlineSessions }?.firstOrNull { it.sessionId == id }?.news
                // The server knows.
                if (listed != null && listed.seen && listed.at >= at) return@launch
                seenNews[id] = SeenNews(at)
            }
            republish()
            lock.withLock { tell(id, clock()) }
        }
    }

    /** Go by the server's list: what it has as seen is settled, the rest is sent (again). Under [lock]. */
    private fun tellSeen(now: Long) {
        if (seenNews.isEmpty()) return
        for (s in server?.let { it.sessions + it.offlineSessions }.orEmpty()) {
            val seen = seenNews[s.sessionId] ?: continue
            val news = s.news
            if (news == null || news.seen || (seen.taken && news.at > seen.at)) seenNews.remove(s.sessionId) else tell(s.sessionId, now)
        }
    }

    /** Under [lock]. */
    private fun tell(id: String, now: Long) {
        val seen = seenNews[id] ?: return
        if (seen.going || seen.tried?.let { now - it < SEEN_AGAIN_MS } == true) return
        seen.going = true
        seen.tried = now
        scope.launch {
            val took = try {
                connection.api()?.seeNews(id, seen.at) != null
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                // Kept: the next list from the server sends it again.
                false
            }
            lock.withLock {
                seen.going = false
                seen.taken = seen.taken || took
            }
        }
    }

    /**
     * A reply moves a waiting session back to work at once (what Claude Code does with it). Not over
     * another question than the one it was sent to: that one is new.
     */
    suspend fun reply(
        id: String,
        text: String,
        images: List<PastedImage> = emptyList(),
        sendId: String? = null,
        triedMsAgo: Long? = null,
        dialog: String? = null,
        answers: List<DialogAnswer>? = null,
        shown: List<ShownQuestion>? = null,
        after: After? = null,
    ): CommandOutcome {
        val to = lock.withLock { server?.let { it.sessions + it.offlineSessions }?.firstOrNull { it.sessionId == id } }
        return optimistic(id, {
            if (asksAnew(it, to)) it
            else it.copy(state = SessionState.Working, status = SessionStatus.Busy, needs = null, waitingFor = null, with = null, activity = Activity(ActivityKind.Active), unsettled = true)
        }) {
            it.reply(id, text, images, sendId, triedMsAgo, dialog, answers, shown, after)
        }
    }

    /**
     * Move the session to [to] (a machine, `@remote` or `@local`): shown as requested at once, until
     * the server's own `moving` (with the machine it picked) comes.
     */
    suspend fun move(id: String, to: String, force: Boolean = false): MoveStarted =
        optimistic(id, { s -> if (s.moving != null && movePhase(s.moving.step) != MovePhase.Over) s else s.copy(moving = Moving(to = to, from = s.machine, step = MoveStep.Requested)) }) {
            it.move(id, to, force)
        }

    /** Give up the move [moveId] of session [id]: shown as aborting at once. */
    suspend fun abortMove(id: String, moveId: String): MoveRecord =
        optimistic(id, { s -> s.moving?.takeIf { it.moveId == moveId && movePhase(it.step) == MovePhase.Abortable }?.let { s.copy(moving = it.copy(step = MoveStep.Aborting)) } ?: s }) {
            it.abortMove(moveId)
        }

    /**
     * Change session [id]'s model and/or effort (null keeps one, `default` goes back to the
     * profile's): shown at once as the agent will apply it (a pending change mid-turn, else the new
     * flags), until the agent reports.
     */
    suspend fun setModel(id: String, model: String?, effort: String?): CommandOutcome =
        optimistic(id, { it.withModelChange(model, effort, clock()) }) { it.setModel(id, model, effort) }

    suspend fun dispatch(
        repo: String,
        name: String,
        prompt: String,
        machine: String?,
        subdir: String?,
        images: List<PastedImage> = emptyList(),
        profile: String? = null,
        folder: Boolean = false,
        model: String? = null,
        effort: String? = null,
    ): CommandOutcome = optimistic(null, null) { it.dispatch(repo, name, prompt, machine, subdir, images, profile, folder, model, effort) }

    private companion object {
        const val CACHE = "snapshot.json"

        /** Seen news the server still lists as new is sent again after this long. */
        const val SEEN_AGAIN_MS = 5_000L

        /** After each try to say that an answer was begun, how long until the next. */
        val BEGUN_AGAIN_MS = listOf(1_000L, 5_000L, 30_000L, 60_000L)
    }
}
