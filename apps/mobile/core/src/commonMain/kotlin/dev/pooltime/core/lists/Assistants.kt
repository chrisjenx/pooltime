package dev.pooltime.core.lists

import dev.pooltime.core.needs.Need
import dev.pooltime.core.needs.NeedAnswer
import dev.pooltime.core.needs.to
import dev.pooltime.core.needs.needOf
import dev.pooltime.core.needs.opens
import dev.pooltime.core.prompt.atPrompt
import dev.pooltime.core.prompt.toolOf
import dev.pooltime.core.proto.FlagSource
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.asks
import dev.pooltime.core.sessions.groupOf
import dev.pooltime.core.sessions.needsOwner
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn

/** An assistant at work: its list, and its session where the fleet lists one. */
data class Assistant(
    val list: OwnerList,
    val session: FleetSession?,
    /** What it asks its owner and has no answer to, the oldest first. */
    val asks: List<ListQuestion>,
    /** The sessions it looks after that wait for something only their owner can settle, the longest first. */
    val others: List<FleetSession> = emptyList(),
    /** How many of [others] are answered on its page, permission prompts aside: those are read only there. */
    val opening: Int = 0,
) {
    /** Its session, by the id the fleet has for it now. */
    val id: String get() = session?.sessionId ?: list.assistant.orEmpty()

    /** Its session waits for its owner by itself: a question dialog, an approval, a flag. */
    val stuck: Boolean get() = session?.let(::needsOwner) == true

    val waits: Boolean get() = asks.isNotEmpty() || others.isNotEmpty() || stuck

    /** Whether it counts as one that waits, its own session aside: not for sessions of its that count themselves. */
    val counts: Boolean get() = asks.isNotEmpty() || others.any { groupOf(it) == Group.Automated }

    /**
     * How many things its row counts, as many as the alert on the phone says ([FleetSession.alertsWith]); 0 where nothing but
     * its own session waits: the row says what for. What that only wrote, and the flag its agent raised, are about the questions beside them.
     */
    val open: Int get() {
        if (asks.isEmpty() && others.isEmpty()) return 0
        val own = session?.takeIf { it.alertsWith != null && it.offlineSince == null && stuck }
        return asks.size + others.sumOf { maxOf(1, standsAt(it)) } + (own?.let { maxOf(if (asks.isEmpty() || it.needsYou?.source == FlagSource.Shell) 1 else 0, standsAt(it)) } ?: 0)
    }

    fun goesBy(session: String): Boolean = id == session || list.assistant == session || this.session?.let { it.jobId == session || session in it.otherIds } == true
}

/** How many permission prompts, plans and question dialogs [s] stands at. */
private fun standsAt(s: FleetSession): Int {
    if (!asks(s)) return 0
    val dialog = setOfNotNull(s.dialog, s.dialogHook).size == 1 && !s.dialogs
    val some = atPrompt(s) || s.waitingFor != null || s.needs?.let(::toolOf) != null || s.dialogs || s.dialog != null || s.dialogHook != null || s.needs.orEmpty().trimStart().startsWith("answer:")
    return maxOf(if (some) 1 else 0, s.promptHooks.size + if (dialog) 1 else 0)
}

/** Those that are set up and not turned off, in the order of their lists. */
fun assistants(lists: List<OwnerList>, given: OnLists, snap: Snapshot?, answered: List<NeedAnswer> = emptyList()): List<Assistant> = lists.mapNotNull { l ->
    val id = l.assistant?.takeIf { it.isNotEmpty() && (l.running == Running.On || l.running == Running.Paused) } ?: return@mapNotNull null
    val all = snap?.let { it.sessions + it.offlineSessions }.orEmpty()
    val others = snap?.sessions.orEmpty()
        .filter { s -> s.alertsWith?.let { it.waits && it.list == l.id && it.session != s.sessionId } == true }
        // One that was answered here waits no longer for its owner, unless that was refused.
        .filterNot { s -> needOf(s)?.let { answered.to(s, it) }?.let { it.step != GivenStep.Failed } == true }
        .sortedBy { it.alertsWith?.since ?: Long.MAX_VALUE }
    Assistant(
        l,
        all.firstOrNull { it.sessionId == id } ?: all.firstOrNull { it.jobId == id || id in it.otherIds },
        l.questions.filter { q -> given.of(l.id, q.question.id).let { it == null || it.step == GivenStep.Failed } },
        others,
        others.count { s -> needOf(s)?.let { it != Need.Prompt && opens(snap!!, s, it) } == true },
    )
}

/** An assistant that isn't approved yet: its list, and its session where the fleet lists one. */
data class SettingUp(val list: OwnerList, val session: FleetSession?, val setUp: SetUp) {
    /** Its session, by the id the fleet has for it now; empty while that is being started. */
    val id: String get() = session?.sessionId ?: list.assistant.orEmpty()

    /** Its page waits for its owner. */
    val ready: Boolean get() = setUp.state == SetUpState.Ready

    fun goesBy(session: String): Boolean = session.isNotEmpty() && (id == session || list.assistant == session || this.session?.let { it.jobId == session || session in it.otherIds } == true)

    /** What its row says, as in `pooltime view`. */
    val line: String get() = when (setUp.state) {
        SetUpState.Reading if setUp.why != null -> "Waits: ${setUp.why}"
        SetUpState.Reading if id.isEmpty() -> "Starting"
        SetUpState.Reading -> "Reading, then one page to approve"
        SetUpState.Failed -> "No page: ${setUp.why ?: "it ended too early"}"
        else -> "Ready: one page for you to approve"
    }

    /** Its owner has to look. */
    val heeds: Boolean get() = setUp.state != SetUpState.Reading || setUp.why != null
}

/** Those that are being set up, in the order of their lists. */
fun settingUp(lists: List<OwnerList>, snap: Snapshot?): List<SettingUp> = lists.mapNotNull { l ->
    val s = l.setUp?.takeIf { l.running == Running.SettingUp && it.state != SetUpState.Approved } ?: return@mapNotNull null
    val id = l.assistant.orEmpty()
    val all = snap?.let { it.sessions + it.offlineSessions }.orEmpty()
    SettingUp(l, all.firstOrNull { it.sessionId == id } ?: all.firstOrNull { id.isNotEmpty() && (it.jobId == id || id in it.otherIds) }, s)
}

/** What an assistant's row says under its name where nothing of it waits: `5 under way, 1 stands still`. */
fun underWay(l: OwnerList): String {
    val still = l.inWork.count { it.place == Place.Still }
    val work = when {
        l.inWork.isEmpty() -> "nothing under way"
        still == 0 -> "${l.inWork.size} under way"
        else -> "${l.inWork.size} under way, $still ${if (still == 1) "stands" else "stand"} still"
    }
    return if (l.running == Running.Paused) "paused · $work" else work
}

fun questions(n: Int): String = if (n == 1) "1 question" else "$n questions"

/** The assistants as they are now, for all screens. */
class Assistants(lists: Lists, answers: ListAnswers, fleet: StateFlow<SessionsState>, turns: Turns, scope: CoroutineScope, needs: StateFlow<List<NeedAnswer>> = MutableStateFlow(emptyList())) {
    val state: StateFlow<List<Assistant>> = combine(lists.state, answers.state, fleet, turns.state, needs) { l, a, f, t, n -> assistants(held(l.lists, t.going), a, f.snapshot, n) }
        .stateIn(scope, SharingStarted.Eagerly, emptyList())

    /** Those that are being set up. */
    val settingUp: StateFlow<List<SettingUp>> = combine(lists.state, fleet) { l, f -> settingUp(l.lists, f.snapshot) }
        .stateIn(scope, SharingStarted.Eagerly, emptyList())
}
