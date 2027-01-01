package dev.pooltime.core.notify

import dev.pooltime.core.board.boardAsks
import dev.pooltime.core.board.boardLine
import dev.pooltime.core.board.questionsOf
import dev.pooltime.core.prompt.atPrompt
import dev.pooltime.core.prompt.straight
import dev.pooltime.core.prompt.toolOf
import dev.pooltime.core.prompt.wantsTo
import dev.pooltime.core.proto.FlagSource
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.NeedsYou
import dev.pooltime.core.proto.ServerCapability
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.asks
import dev.pooltime.core.sessions.cut
import dev.pooltime.core.transcript.standsIn
import dev.pooltime.core.util.nowMs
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
    /** What its flag asks for, or how many questions stand on its board, when the alert is about that. */
    val what: String? = null,
) {
    /** The words of the cue over the app's screen. */
    val cue: String get() = "$title needs you" + what?.let { ": $it" }.orEmpty()
}

/** News a session has just told, for the banner over another screen. [at] names it ([dev.pooltime.core.proto.SessionNews.at]). */
data class NewsAlert(val sessionId: String, val name: String, val text: String, val at: Long)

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

/** What a session waits on, to tell one question from the next (the server's `Question`). */
private class Question(val dialog: String?, val needs: String?) {
    /**
     * By the dialogs' ids where both are known; else by the words, as the id shows a little after the
     * dialog came up, and may be another one once its call is in the conversation.
     */
    fun same(other: Question): Boolean =
        if (dialog != null && other.dialog != null && standsIn(dialog) == standsIn(other.dialog)) dialog == other.dialog else needs == other.needs
}

/**
 * Null while it asks nothing, also by a guess ([FleetSession.guess]). No id while nobody knows which
 * dialog it shows: several are open, or two ids are given.
 */
private fun questionOf(s: FleetSession): Question? {
    if (!asks(s)) return s.guess?.let { Question(null, it) }
    val dialog = if (s.dialogs || (s.dialog != null && s.dialogHook != null && s.dialog != s.dialogHook)) null else s.dialog ?: s.dialogHook
    return Question(dialog, s.needs)
}

/** What was known of a session that is gone is kept this long: back unchanged, it is no news. */
private const val FORGET_AFTER_MS = 60 * 60_000L

/** A flag its agent raised this shortly before or after the first question came on its board is the same news. */
private const val SAME_NEWS_MS = 2 * 60_000L

/** A board that is stale or gone for less than this comes back with the questions it had, whatever became of it meanwhile. */
private const val BOARD_AWAY_MS = 5 * 60_000L

/**
 * Turns the stream of snapshots into "started waiting" alerts, as the server's pushes go
 * (`push/watch.rs`): a session that is blocked now and was not blocked (or not there) in the
 * previous snapshot, that shows a flag it did not, or whose own live board went from no question to
 * some. Several at once are one alert, the flag's before its question's before the board's. The
 * first snapshot after a (re)connect only sets the baseline, so reconnecting never re-alerts
 * sessions that were already waiting, and a session that waits for nothing any more clears its
 * notification. An automated session never alerts (its answer comes from elsewhere), and untagging
 * one that waits is no news. Nor does one whose question another session has on its board
 * ([FleetSession.with]); when that lets go of it, it alerts, unless its owner was told of that very
 * question before.
 */
class WaitingWatcher(private val clock: () -> Long = ::nowMs) {
    /** Whether the server pushes an assistant's alert to this device: then what that tells of alerts nobody here. */
    var pushed = true

    /** The questions on a session's board: one wait, however many join. Kept while the board is away (stale or gone), to know them again. */
    private class Asked(
        /** When the first one came, where that was seen, until a flag shared the alert for it. */
        val first: Long?,
        /** The board they were on when it was last live, or first seen. */
        val version: String,
        val live: Boolean,
        /** Since when the board is away, where that was seen. */
        val away: Long? = null,
    ) {
        fun justAway(at: Long) = away != null && at - away < BOARD_AWAY_MS

        /** Whether the board, live now with [version], is this one still. */
        fun isKnown(version: String?, at: Long) = live || justAway(at) || this.version == version
    }

    private class Wait(
        /** With a question of its own for its owner. */
        val blocked: Boolean,
        /**
         * The flag it shows, last, after a shell's that the agent's own covers (that one shows again
         * once the agent's is settled, which is no news).
         */
        val flags: List<NeedsYou>,
        /** When the last flag came up, where that was seen. */
        val flagUp: Long?,
        /** Whether any of it is the owner's to hear of. */
        val alerts: Boolean,
        val board: Asked?,
        /** Questions stand on its board, stale or not, or did until just now. */
        val open: Boolean,
        /** The question its owner was told of last, while the session still asks it. */
        val told: Question?,
        val at: Long,
        /** It asked only by a guess, beside its live board. */
        val guessed: Boolean = false,
    ) {
        val waits get() = alerts && (blocked || flags.isNotEmpty() || open)

        /** Its session is in no list now: remembered, but nothing waits. */
        fun away() = Wait(false, flags, flagUp, false, board, false, told, at)
    }

    private var known: Map<String, Wait>? = null

    /** Alerts for [snap], and the ids whose waiting ended. */
    fun next(snap: Snapshot): Pair<List<WaitingAlert>, List<String>> {
        val at = clock()
        val before = known
        val now = HashMap<String, Wait>()
        val started = mutableListOf<WaitingAlert>()
        for (s in snap.sessions) {
            val was = before?.get(s.sessionId)
            // What one waits for that an assistant looks after, the assistant's alert tells of (the server's push).
            val alerts = s.automated == null && (s.alertsWith == null || !pushed)
            val had = was?.board
            val open = questionsOf(s)
            val onBoard = boardAsks(s) > 0
            val knownBoard = had?.takeIf { it.isKnown(s.board?.version, at) }
            val boardFirst = onBoard && knownBoard == null
            val blocked = s.state == SessionState.Blocked && s.with == null
            val question = questionOf(s)
            // Beside a live board only a guess doesn't count: a limit or a sign-in stopped it since, which may leave the words.
            val stopped = was?.guessed == true && blocked && s.board?.live == true
            val told = was?.told?.takeIf { !stopped && (s.unsettled || question?.same(it) == true) }
            val flags = flagsOf(s, was)
            val flag = flags.lastOrNull()?.takeIf { f -> was?.flags.orEmpty().none { sameAsk(it, f) } }
            val flagUp = if (flag != null) at.takeIf { before != null } else was?.flagUp
            val agents = flags.lastOrNull()?.let { it.source != FlagSource.Shell } == true
            fun recent(t: Long?) = t != null && at - t <= SAME_NEWS_MS
            // Its agent's flag just told the owner to look; and the other way round.
            val flagTold = boardFirst && flag == null && agents && recent(flagUp)
            val boardTold = onBoard && knownBoard != null && agents && recent(knownBoard.first)
            val board = when {
                onBoard -> Asked(
                    first = (if (knownBoard == null) at.takeIf { before != null } else knownBoard.first).takeIf { flag == null && !flagTold },
                    version = s.board?.version.orEmpty(),
                    live = true,
                )
                open == 0 && s.board != null -> null
                // Seen stale at the start, it is known as any other wait.
                had == null -> s.board?.takeIf { before == null }?.let { Asked(first = null, it.version, live = false) }
                else -> Asked(had.first, had.version, live = false, away = if (had.live) at else had.away)
            }
            val w = Wait(
                blocked, flags, flagUp, alerts, board,
                open = open > 0 || board?.justAway(at) == true,
                // A guess speaks of what is on the live board, so the alert for that told of it.
                told = if (alerts && (blocked || (onBoard && s.guess != null))) question else told,
                at = at,
                guessed = s.guess != null,
            )
            now[s.sessionId] = w
            if (before == null || !alerts) continue
            val ownNew = blocked && was?.blocked != true && told == null
            val boardNew = boardFirst && !flagTold
            when {
                flag != null && (ownNew || !boardTold) -> started += alertOf(s, snap, flag)
                ownNew -> started += alertOf(s, snap)
                boardNew -> started += alertOf(s, snap, board = true)
            }
        }
        // A flag stands while its session's machine is away, and so do the questions on its board;
        // what it asked itself is not known then.
        for (s in snap.offlineSessions) {
            if (s.sessionId in now) continue
            val was = before?.get(s.sessionId)?.takeIf { at - it.at < FORGET_AFTER_MS }
            now[s.sessionId] = Wait(
                false, flagsOf(s, before?.get(s.sessionId)), was?.flagUp, s.automated == null && (s.alertsWith == null || !pushed), was?.board,
                open = questionsOf(s) > 0, told = was?.told, at = was?.at ?: at,
            )
        }
        val ended = before.orEmpty().filter { (id, w) -> w.waits && now[id]?.waits != true }.keys.toList()
        before.orEmpty().filter { (id, w) -> id !in now && at - w.at < FORGET_AFTER_MS }.forEach { (id, w) -> now[id] = w.away() }
        known = now
        return started to ended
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

/**
 * Turns the stream of snapshots into news that has just come: not seen anywhere, and newer than the
 * last of its session. The first snapshot only sets the baseline.
 */
class NewsWatcher {
    /** When the last news of each session was told, also of one that is away. */
    private var known: Map<String, Long>? = null

    fun next(snap: Snapshot): List<NewsAlert> {
        val before = known
        val now = HashMap(before.orEmpty())
        val told = mutableListOf<NewsAlert>()
        for (s in snap.sessions + snap.offlineSessions) {
            val news = s.news ?: continue
            if (news.at <= (before?.get(s.sessionId) ?: -1)) continue
            now[s.sessionId] = news.at
            if (before != null && !news.seen && s.automated == null && s.alertsWith.let { it == null || it.session == s.sessionId } && news.text.isNotBlank()) {
                told += NewsAlert(s.sessionId, nameOf(s), news.text, news.at)
            }
        }
        known = now
        return told
    }

    fun reset() {
        known = null
    }
}

fun nameOf(s: FleetSession) = s.name.ifBlank { s.project.ifBlank { s.sessionId.take(8) } }

/**
 * The alert for [s]: what its new [flag] asks for (as the server's push says it), else its question,
 * or how many stand on its [board].
 */
fun alertOf(s: FleetSession, snap: Snapshot? = null, flag: NeedsYou? = null, board: Boolean = false): WaitingAlert {
    val name = nameOf(s)
    // `needs` is the question itself; `waiting_for` only says what kind of answer. Of a permission
    // prompt only the tool is named: never what it is to do.
    val what = if (atPrompt(s)) "Asks for a permission" + s.needs?.let(::toolOf)?.let { ": $it" }.orEmpty() else s.needs?.takeIf { it.isNotBlank() } ?: when (s.waitingFor) {
        "input" -> "Waiting for your answer"
        "permission", "approval" -> "Waiting for your approval"
        else -> "Waiting for you"
    }
    val questions = if (board) boardLine(s) else null
    val line = what.lineSequence().firstOrNull() ?: what
    // Short: notifications can show on screens others see.
    val group = snap?.let { groupOf(s, it) } ?: DEFAULT_GROUP
    return WaitingAlert(
        s.sessionId,
        name,
        when {
            flag != null -> "Needs you: ${flag.what}"
            questions != null -> questions
            else -> cut(line, 100)
        },
        group = group,
        profile = s.profileLabel.takeIf { group != DEFAULT_GROUP },
        what = flag?.what ?: questions,
    )
}

/** What [s] waits for, in a line that says it without the session's name; of a permission prompt only what kind of thing it is to do. */
fun waitsFor(s: FleetSession): String {
    val tool = s.needs?.let(::toolOf)
    val needs = s.needs?.trim().orEmpty().takeIf { asks(s) }.orEmpty()
    val asked = needs.removePrefix("answer:").trim().ifEmpty { null }
    // As the server tells of it: what it stands at before its flag, and that before what it only wrote.
    val atDialog = asks(s) && (s.dialog != null || s.dialogHook != null || s.dialogs || needs.startsWith("answer:"))
    return when {
        atPrompt(s) -> (tool?.let { "Wants to ${straight(wantsTo(it))}" } ?: "Asks for your permission") + if (s.promptHooks.size > 1) " (and ${s.promptHooks.size - 1} more)" else ""
        asks(s) && tool.orEmpty().contains("plan", ignoreCase = true) -> "Has a plan for you to approve"
        atDialog && asked != null -> asked
        else -> s.needsYou?.what ?: boardLine(s) ?: asked ?: "Waits for your answer"
    }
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
    /** Whether the server has this device to push to. */
    private val registered: () -> Boolean = { true },
) {
    constructor(
        sessions: dev.pooltime.core.repo.SessionsRepository,
        settings: dev.pooltime.core.repo.SettingsRepository,
        notifier: Notifier,
        scope: CoroutineScope,
        registered: () -> Boolean,
    ) : this(sessions.state, { settings.settings.value.let { it.notifications && it.notify.needsInput } }, notifier, scope, registered = registered)

    private val watcher = WaitingWatcher()
    private val newsWatcher = NewsWatcher()
    private var job: Job? = null
    private val cues = MutableSharedFlow<WaitingAlert>(extraBufferCapacity = 8)

    /** A session started waiting while the app is on screen (not the one open): a cue, not a notification. */
    val inApp: SharedFlow<WaitingAlert> = cues.asSharedFlow()

    private val told = MutableSharedFlow<NewsAlert>(extraBufferCapacity = 8)

    /** News that came while the app is on screen, of a session that isn't open. Never a notification from here: the server's push is that. */
    val news: SharedFlow<NewsAlert> = told.asSharedFlow()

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
            foreground.map { Signal.Foreground },
            states.filter { !it.cached && it.snapshot != null }.map { Signal.Fresh(it.snapshot!!, it.updatedAt) },
        )
        job = scope.launch {
            var sweep = false
            var on = false
            var last: Long? = null
            signals.collect { sig ->
                // Read here, not taken from the signal: a list can overtake that, and the one after it would count as the return.
                val shown = foreground.value
                if (shown && !on) sweep = true
                on = shown
                when (sig) {
                    Signal.Foreground -> Unit
                    is Signal.Fresh -> {
                        val snap = sig.snapshot
                        val pushed = ServerCapability.APP_PRESENCE in snap.serverCapabilities && registered()
                        watcher.pushed = pushed
                        val (started, ended) = watcher.next(snap)
                        val news = newsWatcher.next(snap)
                        val spokenFor = spokenFor(snap)
                        ended.filter { it !in spokenFor }.forEach(notifier::clear)
                        // While it connects again the old list comes once more: that doesn't know what began to wait meanwhile.
                        val isNew = sig.at == null || sig.at != last
                        last = sig.at
                        val back = shown && sweep && isNew
                        if (back) {
                            sweep = false
                            notifier.clearAllBut(watcher.waiting + spokenFor)
                        }
                        // What came while the app was away is on the list it opens with: no banner for each.
                        if (!notificationsOn() || back) return@collect
                        val fresh = started.filter { it.sessionId != viewing }
                        when {
                            shown -> {
                                fresh.forEach { cues.tryEmit(it) }
                                // A question that comes with it has the banner; the row has both.
                                news.filter { n -> n.sessionId != viewing && fresh.none { it.sessionId == n.sessionId } }.forEach { told.tryEmit(it) }
                            }
                            !snap.ownerActive -> fresh.forEach(notifier::waiting)
                        }
                    }
                }
            }
        }
    }

    /** The sessions whose notification stays though they alert of nothing themselves: what they told of before an assistant took them on, and that assistant's. */
    private fun spokenFor(snap: Snapshot): Set<String> =
        (snap.sessions + snap.offlineSessions).filter { it.alertsWith?.waits == true }.flatMapTo(HashSet()) { listOf(it.sessionId, it.alertsWith!!.session) }

    private sealed interface Signal {
        data object Foreground : Signal
        class Fresh(val snapshot: Snapshot, val at: Long?) : Signal
    }

    /** After leaving the fleet. */
    fun reset() {
        watcher.reset()
        newsWatcher.reset()
    }
}
