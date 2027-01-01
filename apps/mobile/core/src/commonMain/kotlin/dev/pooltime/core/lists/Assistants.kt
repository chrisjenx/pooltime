package dev.pooltime.core.lists

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.needsOwner
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn

/** An assistant at work: its list, and its session where the fleet lists one. */
data class Assistant(
    val list: OwnerList,
    val session: FleetSession?,
    /** What it asks its owner and has no answer to, the oldest first. */
    val asks: List<ListQuestion>,
) {
    /** Its session, by the id the fleet has for it now. */
    val id: String get() = session?.sessionId ?: list.assistant.orEmpty()

    /** Its session waits for its owner by itself: a question dialog, an approval, a flag. */
    val stuck: Boolean get() = session?.let(::needsOwner) == true

    val waits: Boolean get() = asks.isNotEmpty() || stuck

    fun goesBy(session: String): Boolean = id == session || list.assistant == session || this.session?.let { it.jobId == session || session in it.otherIds } == true
}

/** Those that are set up and not turned off, in the order of their lists. */
fun assistants(lists: List<OwnerList>, given: OnLists, snap: Snapshot?): List<Assistant> = lists.mapNotNull { l ->
    val id = l.assistant?.takeIf { it.isNotEmpty() && (l.running == Running.On || l.running == Running.Paused) } ?: return@mapNotNull null
    val all = snap?.let { it.sessions + it.offlineSessions }.orEmpty()
    Assistant(
        l,
        all.firstOrNull { it.sessionId == id } ?: all.firstOrNull { it.jobId == id || id in it.otherIds },
        l.questions.filter { q -> given.of(l.id, q.question.id).let { it == null || it.step == GivenStep.Failed } },
    )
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
class Assistants(lists: Lists, answers: ListAnswers, fleet: StateFlow<SessionsState>, scope: CoroutineScope) {
    val state: StateFlow<List<Assistant>> = combine(lists.state, answers.state, fleet) { l, a, f -> assistants(l.lists, a, f.snapshot) }
        .stateIn(scope, SharingStarted.Eagerly, emptyList())
}
