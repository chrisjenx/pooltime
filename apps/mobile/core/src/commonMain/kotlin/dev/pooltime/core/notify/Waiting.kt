package dev.pooltime.core.notify

import dev.pooltime.core.proto.FlagSource
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.SessionsState
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.merge
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

/**
 * A session that has just started waiting for an answer, or raised a flag ([what]). [group] stacks
 * it with the server's pushes for the same profile ([groupOf]); [profile] is the label shown beside
 * it, if any.
 */
data class WaitingAlert(
    val sessionId: String,
    val title: String,
    val body: String,
    val group: String = DEFAULT_GROUP,
    val profile: String? = null,
    /** What its flag asks for, when the alert is about one. */
    val what: String? = null,
) {
    /** The words of the cue over the app's screen. */
    val cue: String get() = "$title needs you" + what?.let { ": $it" }.orEmpty()
}

/** The group (Android) / thread (iOS) of notifications not tied to a profile, as the server names it. */
const val DEFAULT_GROUP = "pooltime"

/**
 * The notification group of [s], as the fleet server keys its pushes: the session's profile label
 * when the fleet spans two or more profiles, else [DEFAULT_GROUP].
 */
fun groupOf(s: FleetSession, snap: Snapshot): String {
    val label = s.profileLabel?.takeIf { it.isNotBlank() } ?: return DEFAULT_GROUP
    val labels = snap.sessions.mapNotNullTo(HashSet()) { it.profileLabel?.takeIf(String::isNotBlank) }
    return if (labels.size >= 2) label else DEFAULT_GROUP
}

/**
 * Applies a `clear` data push (docs/push.md) to [notifier]: `session` removes that session's
 * notifications, `scope: finished` every Finished one. False when [data] is no clear.
 */
fun applyClear(notifier: Notifier, data: Map<String, String?>): Boolean {
    if (data["event"] != "clear") return false
    data["session"]?.takeIf { it.isNotBlank() }?.let(notifier::clear)
    if (data["scope"] == "finished") notifier.clearFinished()
    return true
}

/** Shows a local notification; the platform decides how (and asks for permission once). */
interface Notifier {
    fun waiting(alert: WaitingAlert)

    /** Clears the session's notifications: the app's own and a remote push's. */
    fun clear(sessionId: String)

    /** Clears every notification of the app except those of the sessions in [waiting]. */
    fun clearAllBut(waiting: Set<String>)

    /** Clears every Finished notification (the owner is at a view, which shows them). */
    fun clearFinished()
}

/**
 * Turns the stream of snapshots into "started waiting" alerts: a session that is blocked now and
 * was not blocked (or not there) in the previous snapshot, or that shows a flag it did not. Both at
 * once are one alert, the flag's. The first snapshot after a (re)connect only sets the baseline, so
 * reconnecting never re-alerts sessions that were already waiting, and a session that waits for
 * neither any more clears its notification. An automated session never alerts (its answer comes
 * from elsewhere), and untagging one that waits is no news. Nor does one whose question another
 * session has on its board ([FleetSession.with]); when that lets go of it, it alerts, unless its
 * owner was told of that very question before.
 */
class WaitingWatcher {
    /**
     * Each session's wait: whether it is blocked, the flag it shows, last, after a shell's that the
     * agent's own covers (that one shows again once the agent's is settled, which is no news), and
     * whether any of it is the owner's to hear of; and the question they were told of last, while
     * the session still asks it.
     */
    private class Wait(val blocked: Boolean, val flags: List<NeedsYou>, val alerts: Boolean, val told: String? = null) {
        val waits get() = alerts && (blocked || flags.isNotEmpty())
    }

    private var known: Map<String, Wait>? = null

    /** Alerts for [snap], and the ids whose waiting ended. */
    fun next(snap: Snapshot): Pair<List<WaitingAlert>, List<String>> {
        val before = known
        val now = HashMap<String, Wait>()
        val started = mutableListOf<WaitingAlert>()
        for (s in snap.sessions) {
            val was = before?.get(s.sessionId)
            val blocked = s.state == SessionState.Blocked && s.with == null
            val question = listOf(s.dialogHook, s.needs).joinToString(" ")
            val told = if (blocked && s.automated == null) question else was?.told?.takeIf { s.state == SessionState.Blocked && it == question }
            val w = Wait(blocked, flagsOf(s, was), s.automated == null, told)
            now[s.sessionId] = w
            if (before == null || !w.alerts) continue
            val flag = w.flags.lastOrNull()?.takeIf { f -> was?.flags.orEmpty().none { sameAsk(it, f) } }
            if (flag != null || (w.blocked && was?.blocked != true && was?.told != question)) started += alertOf(s, snap, flag)
        }
        // A flag stands while its session's machine is away; what it asked is not known then.
        for (s in snap.offlineSessions) {
            if (s.sessionId !in now) now[s.sessionId] = Wait(false, flagsOf(s, before?.get(s.sessionId)), s.automated == null)
        }
        known = now
        return started to before.orEmpty().filter { (id, w) -> w.waits && now[id]?.waits != true }.keys.toList()
    }

    /** The sessions of the last snapshot whose notification stays. */
    val waiting: Set<String> get() = known.orEmpty().filterValues { it.waits }.keys

    private fun flagsOf(s: FleetSession, was: Wait?): List<NeedsYou> {
        // One dismissed here stands until the server has dropped it, so an undo is no news.
        val flag = s.needsYou ?: s.dismissed ?: return emptyList()
        val flags = was?.flags.orEmpty()
        val i = flags.indexOfFirst { sameAsk(it, flag) }
        if (i >= 0) return flags.take(i + 1)
        return flags.filter { it.source == FlagSource.Shell && flag.source != FlagSource.Shell } + flag
    }

    /**
     * Whether [a] and [b] are one flag as far as the owner cares (the server's `same_flag` for
     * pushes): the agent's own keeps its start until it is settled, a script may be started over.
     */
    private fun sameAsk(a: NeedsYou, b: NeedsYou): Boolean =
        a.what == b.what && (a.source == FlagSource.Shell || b.source == FlagSource.Shell || a.since == b.since)

    /** Forget the baseline (the stream reconnected; its first snapshot is the new baseline). */
    fun reset() {
        known = null
    }
}

/** The alert for [s]: what its new [flag] asks for (as the server's push says it), else its question. */
fun alertOf(s: FleetSession, snap: Snapshot? = null, flag: NeedsYou? = null): WaitingAlert {
    val name = s.name.ifBlank { s.project.ifBlank { s.sessionId.take(8) } }
    // `needs` is the question itself; `waiting_for` only says what kind of answer.
    val what = s.needs?.takeIf { it.isNotBlank() } ?: when (s.waitingFor) {
        "input" -> "Waiting for your answer"
        "permission", "approval" -> "Waiting for your approval"
        else -> "Waiting for you"
    }
    val line = what.lineSequence().firstOrNull() ?: what
    // Short: notifications can show on screens others see.
    val group = snap?.let { groupOf(s, it) } ?: DEFAULT_GROUP
    return WaitingAlert(
        s.sessionId,
        name,
        when {
            flag != null -> "Needs you: ${flag.what}"
            line.length > 100 -> line.take(99).trimEnd() + "…"
            else -> line
        },
        group = group,
        profile = s.profileLabel.takeIf { group != DEFAULT_GROUP },
        what = flag?.what,
    )
}

/**
 * Whether the app is in the foreground: one of its windows is on screen (split screen and a
 * window beside another app count). The platform keeps it: on Android the process lifecycle, on
 * iOS the application's state. While it is, the app posts no system notifications (D41).
 */
object AppForeground {
    private val state = MutableStateFlow(false)
    val visible: StateFlow<Boolean> = state.asStateFlow()

    fun set(visible: Boolean) {
        state.value = visible
    }
}

/**
 * Follows the live sessions and tells the user when one starts waiting, unless notifications (or
 * their Needs you category) are off in the settings or the session is on screen ([viewing]).
 *
 * - In the background (or with the screen off): a system notification, as before.
 * - In the foreground (any screen, any tab, split screen too): never a system notification; the
 *   list already shows it, and [inApp] carries a quiet in-app cue instead. Coming back to the
 *   foreground clears the notifications of sessions that no longer wait (local ones and remote
 *   pushes alike), once the stream's first fresh snapshot says which still do.
 *
 * - While the owner is at a pooltime view ([Snapshot.ownerActive]): no system notification either;
 *   the fleet server holds its pushes then too, so the phone stays quiet whichever path would ping.
 *
 * It sees what the stream sees, which runs while the app is open; remote push covers the rest.
 */
class WaitingNotifications(
    private val states: Flow<SessionsState>,
    private val notificationsOn: () -> Boolean,
    private val notifier: Notifier,
    private val scope: CoroutineScope,
    private val foreground: StateFlow<Boolean> = AppForeground.visible,
) {
    constructor(
        sessions: dev.pooltime.core.repo.SessionsRepository,
        settings: dev.pooltime.core.repo.SettingsRepository,
        notifier: Notifier,
        scope: CoroutineScope,
    ) : this(sessions.state, { settings.settings.value.let { it.notifications && it.notify.needsInput } }, notifier, scope)

    private val watcher = WaitingWatcher()
    private var job: Job? = null
    private val cues = MutableSharedFlow<WaitingAlert>(extraBufferCapacity = 8)

    /** A session started waiting while the app is on screen (not the one open): a cue, not a notification. */
    val inApp: SharedFlow<WaitingAlert> = cues.asSharedFlow()

    /** The session on screen, if any: no notification for it. */
    @kotlin.concurrent.Volatile
    var viewing: String? = null
        set(value) {
            field = value
            value?.let(notifier::clear)
        }

    fun start() {
        if (job?.isActive == true) return
        // One collector for both, so the sweep flag is only ever touched by it. Every fresh state
        // counts (not only a changed snapshot): the first after a return to the foreground sweeps
        // even when nothing changed while away.
        val signals = merge(
            foreground.map { Signal.Foreground(it) },
            states.filter { !it.cached && it.snapshot != null }.map { Signal.Fresh(it.snapshot!!) },
        )
        job = scope.launch {
            var sweep = false
            signals.collect { sig ->
                when (sig) {
                    is Signal.Foreground -> if (sig.on) sweep = true
                    is Signal.Fresh -> {
                        val snap = sig.snapshot
                        val (started, ended) = watcher.next(snap)
                        ended.forEach(notifier::clear)
                        val shown = foreground.value
                        if (shown && sweep) {
                            sweep = false
                            notifier.clearAllBut(watcher.waiting)
                        }
                        if (!notificationsOn()) return@collect
                        val fresh = started.filter { it.sessionId != viewing }
                        when {
                            shown -> fresh.forEach { cues.tryEmit(it) }
                            !snap.ownerActive -> fresh.forEach(notifier::waiting)
                        }
                    }
                }
            }
        }
    }

    private sealed interface Signal {
        data class Foreground(val on: Boolean) : Signal
        class Fresh(val snapshot: Snapshot) : Signal
    }

    /** After leaving the fleet. */
    fun reset() {
        watcher.reset()
    }
}
