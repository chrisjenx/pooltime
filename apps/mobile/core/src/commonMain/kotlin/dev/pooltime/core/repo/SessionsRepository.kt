package dev.pooltime.core.repo

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.proto.Snapshot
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
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds

/** How the live stream to the fleet server stands. */
sealed interface Link {
    data object Idle : Link
    data object Connecting : Link
    data object Live : Link

    /** The stream dropped; retrying after a backoff. */
    data class Reconnecting(val error: ApiError?) : Link

    /** Retrying would not help (revoked token, protocol mismatch, certificate changed). */
    data class Failed(val error: ApiError) : Link
}

data class SessionsState(
    val snapshot: Snapshot? = null,
    val link: Link = Link.Idle,
    /** Unix ms of the last snapshot. */
    val updatedAt: Long? = null,
)

/**
 * The fleet's sessions, kept live from `/fleet/v1/events` (reconnecting with backoff, as
 * `pooltime view` does), plus the session commands, each followed by a fresh snapshot.
 */
class SessionsRepository(
    private val connection: ConnectionRepository,
    private val scope: CoroutineScope,
    private val backoffMin: Duration = 1.seconds,
    private val backoffMax: Duration = 15.seconds,
) {
    private val _state = MutableStateFlow(SessionsState())
    val state: StateFlow<SessionsState> = _state.asStateFlow()
    private var job: Job? = null

    /** Start (or restart) following the stream; a no-op while it already runs. */
    fun start() {
        if (job?.isActive == true) return
        job = scope.launch { follow() }
    }

    fun stop() {
        job?.cancel()
        job = null
        _state.update { it.copy(link = Link.Idle) }
    }

    /** After leaving or re-joining: forget the old fleet. */
    fun reset() {
        stop()
        _state.value = SessionsState()
    }

    private suspend fun follow() {
        var wait = backoffMin
        while (true) {
            val api = connection.api() ?: run {
                _state.update { it.copy(link = Link.Idle) }
                return
            }
            _state.update { if (it.link is Link.Reconnecting) it else it.copy(link = Link.Connecting) }
            var error: ApiError? = null
            try {
                api.events().collect { snap ->
                    wait = backoffMin
                    _state.value = SessionsState(snap, Link.Live, nowMs())
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: ApiError) {
                error = e
            } catch (e: Exception) {
                error = FleetApi.mapNetworkError(e)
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

    private fun ApiError?.isFatal() =
        this is ApiError.Unauthorized || this is ApiError.VersionMismatch || this is ApiError.CertificateMismatch

    /** A one-off snapshot (pull to refresh); also restarts a failed stream. */
    suspend fun refresh() {
        val api = connection.api() ?: return
        val snap = api.snapshot()
        _state.update { it.copy(snapshot = snap, updatedAt = nowMs()) }
        if (job?.isActive != true) start()
    }

    private suspend fun <T> thenRefresh(block: suspend (FleetApi) -> T): T {
        val api = connection.api() ?: throw ApiError.Unauthorized("not joined")
        val out = block(api)
        runCatching { refresh() }
        return out
    }

    suspend fun stopSession(id: String) = thenRefresh { it.stop(id) }
    suspend fun removeSession(id: String) = thenRefresh { it.remove(id) }
    suspend fun pin(id: String, pinned: Boolean) = thenRefresh { it.pin(id, pinned) }
    suspend fun rename(id: String, name: String) = thenRefresh { it.rename(id, name) }
    suspend fun reply(id: String, text: String, images: List<PastedImage> = emptyList()) =
        thenRefresh { it.reply(id, text, images) }

    suspend fun dispatch(
        repo: String,
        name: String,
        prompt: String,
        machine: String?,
        subdir: String?,
        images: List<PastedImage> = emptyList(),
    ): CommandOutcome = thenRefresh { it.dispatch(repo, name, prompt, machine, subdir, images) }
}
