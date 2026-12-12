package dev.pooltime.core.notify

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

/** A session that has just started waiting for an answer. */
data class WaitingAlert(val sessionId: String, val title: String, val body: String)

/** Shows a local notification; the platform decides how (and asks for permission once). */
interface Notifier {
    fun waiting(alert: WaitingAlert)
    fun clear(sessionId: String)
}

/**
 * Turns the stream of snapshots into "started waiting" alerts: a session that is blocked now and
 * was not blocked (or not there) in the previous snapshot. The first snapshot after a (re)connect
 * only sets the baseline, so reconnecting never re-alerts sessions that were already waiting, and
 * a session that stops waiting clears its notification.
 */
class WaitingWatcher {
    private var known: Map<String, SessionState>? = null

    /** Alerts for [snap], and the ids whose waiting ended. */
    fun next(snap: Snapshot): Pair<List<WaitingAlert>, List<String>> {
        val now = snap.sessions.associate { it.sessionId to it.state }
        val before = known
        known = now
        if (before == null) return emptyList<WaitingAlert>() to emptyList()
        val started = snap.sessions.filter { it.state == SessionState.Blocked && before[it.sessionId] != SessionState.Blocked }
        val ended = before.filter { (id, st) -> st == SessionState.Blocked && now[id] != SessionState.Blocked }.keys.toList()
        return started.map(::alertOf) to ended
    }

    /** Forget the baseline (the stream reconnected; its first snapshot is the new baseline). */
    fun reset() {
        known = null
    }
}

fun alertOf(s: FleetSession): WaitingAlert {
    val name = s.name.ifBlank { s.project.ifBlank { s.sessionId.take(8) } }
    // `needs` is the question itself; `waiting_for` only says what kind of answer.
    val what = s.needs?.takeIf { it.isNotBlank() } ?: when (s.waitingFor) {
        "input" -> "Waiting for your answer"
        "permission", "approval" -> "Waiting for your approval"
        else -> "Waiting for you"
    }
    val line = what.lineSequence().firstOrNull() ?: what
    // Short: notifications can show on screens others see.
    return WaitingAlert(s.sessionId, name, if (line.length > 100) line.take(99).trimEnd() + "…" else line)
}

/**
 * Follows the live sessions and notifies when one starts waiting, unless notifications are off in
 * the settings or the session is on screen ([viewing]). It sees what the stream sees, so it works
 * while the app runs (the stream pauses in the background; remote push is not built).
 */
class WaitingNotifications(
    private val sessions: dev.pooltime.core.repo.SessionsRepository,
    private val settings: dev.pooltime.core.repo.SettingsRepository,
    private val notifier: Notifier,
    private val scope: kotlinx.coroutines.CoroutineScope,
) {
    private val watcher = WaitingWatcher()
    private var job: kotlinx.coroutines.Job? = null

    /** The session on screen, if any: no notification for it. */
    var viewing: String? = null
        set(value) {
            field = value
            value?.let(notifier::clear)
        }

    fun start() {
        if (job?.isActive == true) return
        job = scope.launch {
            sessions.state
                .filter { !it.cached && it.snapshot != null }
                .map { it.snapshot!! }
                .distinctUntilChanged()
                .collect { snap ->
                    val (started, ended) = watcher.next(snap)
                    ended.forEach(notifier::clear)
                    if (!settings.settings.value.notifications) return@collect
                    started.filter { it.sessionId != viewing }.forEach(notifier::waiting)
                }
        }
    }

    /** After leaving the fleet. */
    fun reset() {
        watcher.reset()
    }
}
