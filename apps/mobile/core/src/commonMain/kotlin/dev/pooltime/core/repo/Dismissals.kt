package dev.pooltime.core.repo

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.sessions.sameFlag
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * The flags the owner dismisses ([FleetSession.needsYou]): off the screen at once and held for
 * [HOLD_MS], in which one can be taken back, then sent. It outlives the screens, so leaving one
 * loses nothing. One at a time: the next sends the one before.
 */
class Dismissals internal constructor(private val repo: SessionsRepository, private val scope: CoroutineScope) {
    /** A flag dismissed on screen [by] that can still be taken back. */
    class Held internal constructor(val sessionId: String, val flag: NeedsYou, internal val by: Any) {
        /** Whether it goes to the server; null while open. Set once. */
        internal val goes = MutableStateFlow<Boolean?>(null)
    }

    private val _held = MutableStateFlow<Held?>(null)
    val held: StateFlow<Held?> = _held.asStateFlow()

    /** [held] when it was dismissed on screen [by], which offers the Undo. */
    fun heldBy(by: Any): Flow<Held?> = held.map { h -> h?.takeIf { it.by === by } }

    private val _refused = Channel<String>(Channel.BUFFERED)

    /** Why the server refused a dismissal, each said once: kept until a screen is there to say it. */
    val refused: Flow<String> = _refused.receiveAsFlow()

    /** Dismiss the flag of [s] on screen [by] (any object that stands for it). */
    fun dismiss(s: FleetSession, by: Any) {
        val flag = s.needsYou ?: return
        held.value?.let {
            // A second tap before the first one shows.
            if (it.sessionId == s.sessionId && sameFlag(it.flag, flag)) return
            settle(it, goes = true)
        }
        val h = Held(s.sessionId, flag, by)
        _held.value = h
        scope.launch {
            try {
                repo.dismissFlag(h.sessionId, flag) { goes(h) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _refused.trySend(e.message ?: "failed")
            } finally {
                _held.compareAndSet(h, null)
            }
        }
    }

    /** Take back what screen [by] dismissed: nothing is sent. */
    fun undo(by: Any) {
        held.value?.takeIf { it.by === by }?.let { settle(it, goes = false) }
    }

    /** Send what screen [by] dismissed now (it is being left). */
    fun sendNow(by: Any) {
        held.value?.takeIf { it.by === by }?.let { settle(it, goes = true) }
    }

    private fun settle(h: Held, goes: Boolean) {
        h.goes.compareAndSet(null, goes)
        _held.compareAndSet(h, null)
    }

    /** Waits for the owner or the time to settle [h]. A flag that went or changed meanwhile isn't sent: the server would dismiss the next one. */
    private suspend fun goes(h: Held): Boolean {
        val said = withTimeoutOrNull(HOLD_MS) {
            combine(h.goes, repo.state) { goes, now -> if (now.lists(h)) goes else false }.first { it != null }
        }
        settle(h, said ?: true)
        return h.goes.value == true && repo.state.value.lists(h)
    }

    private fun SessionsState.lists(h: Held): Boolean {
        val s = snapshot?.let { it.sessions + it.offlineSessions }?.firstOrNull { it.sessionId == h.sessionId }
        return (s?.needsYou ?: s?.dismissed)?.let { sameFlag(it, h.flag) } == true
    }

    companion object {
        /** How long a dismissal can be taken back, as in the terminal (`HOLD`). */
        const val HOLD_MS = 5_000L
    }
}
