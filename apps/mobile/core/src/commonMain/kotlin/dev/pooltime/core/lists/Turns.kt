package dev.pooltime.core.lists

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.workGroup
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** What an owner can turn an assistant that was approved to. */
enum class Turn(val label: String, internal val wire: String, internal val to: Running, internal val going: String, private val not: String) {
    Pause("Pause", "paused", Running.Paused, "Pausing it…", "not paused"),
    Resume("Resume", "on", Running.On, "Resuming it…", "not resumed"),
    Off("Turn off", "off", Running.Off, "Turning it off…", "not turned off");

    /** Why it isn't so. */
    internal fun refused(why: String): String = "It is $not: ${why.trimEnd('.')}."

    /** What stands there while it is on its way. */
    val doing: String get() = going
}

/** What the menu of an assistant offers, in the words of the box in `pooltime view` (`view/start/turn.rs`). */
data class TurnBox(
    val list: String,
    val title: String,
    val paused: Boolean,
    /** Those that become the owner's when it is turned off. */
    val sessions: Int,
    /** How many of them are at work. */
    val atWork: Int,
    /** What is on its way. */
    val going: Turn? = null,
) {
    val choices: List<Turn> get() = listOf(if (paused) Turn.Resume else Turn.Pause, Turn.Off)

    /** What the question says before it is turned off. */
    val offAsks: String get() {
        val its = when (sessions) {
            0 -> ""
            1 -> "its session becomes yours, "
            else -> "its $sessions sessions become yours, "
        }
        return "It ends: ${its}open pull requests stay open for you to merge, and nothing is deleted."
    }

    fun does(turn: Turn): String = when (turn) {
        Turn.Pause -> {
            val work = when (atWork) {
                0 -> ""
                1 -> " The session at work finishes what it is doing."
                else -> " The $atWork sessions at work finish what they are doing."
            }
            val asks = if (sessions == 0) "" else " What its sessions ask you stands under Needs input."
            "It starts, merges and removes nothing until you resume.$work$asks"
        }
        Turn.Resume -> "It goes on where it was, with what you said and answered meanwhile."
        Turn.Off -> {
            val its = when (sessions) {
                0 -> "Open pull requests"
                1 -> "Its session becomes yours, and open pull requests"
                else -> "Its $sessions sessions become yours, and open pull requests"
            }
            "It ends. $its stay open for you to merge. Nothing is deleted, and its list is kept."
        }
    }
}

/** The menu of [l]'s assistant; null where there is none: not approved, or an older server, which doesn't say which sessions are its. */
fun turnBox(l: OwnerList, snap: Snapshot?, going: Going? = null): TurnBox? {
    // As it was pressed: the server stops naming its sessions once it is off, before it answers.
    if (going != null && going.rev == null) return going.box.copy(going = going.turn)
    val its = l.sessions ?: return null
    val running = l.running
    if (l.setUp == null || running != Running.On && running != Running.Paused) return null
    val atWork = snap?.sessions.orEmpty().count { s ->
        s.offlineSince == null && workGroup(s) == Group.Working && its.any { it == s.sessionId || it == s.jobId || it in s.otherIds }
    }
    return TurnBox(l.id, l.title, running == Running.Paused, its.size, atWork)
}

/** A turn on its way, or answered and not on its list yet. */
data class Going(val turn: Turn, /** The menu as they pressed it. */ val box: TurnBox, /** The `rev` that its list has it at, once the server said so. */ val rev: Long? = null) {
    val was: Running get() = if (box.paused) Running.Paused else Running.On
}

/** What there is to tell the owner. */
data class Said(val text: String, /** It isn't as they pressed: it stays until they saw it. */ val trouble: Boolean)

data class TurnsState(
    /** By list. */
    val going: Map<String, Going> = emptyMap(),
    /** What they haven't seen yet, the oldest first. */
    val unseen: List<Said> = emptyList(),
) {
    val said: Said? get() = unseen.firstOrNull()

    internal fun say(what: Said) = copy(unseen = if (what in unseen) unseen else unseen + what)
}

/**
 * [lists] as their owner is to see them: the server's list has the new state before its machine did it,
 * so what showed stays until the server answered; from then on it is what they pressed.
 */
fun held(lists: List<OwnerList>, going: Map<String, Going>): List<OwnerList> = if (going.isEmpty()) lists else lists.map { l ->
    val g = going[l.id] ?: return@map l
    l.copy(running = if (g.rev == null) g.was else if (l.rev < g.rev) g.turn.to else l.running)
}

/**
 * Pausing, resuming and turning off. It outlives the screens: the server answers once the machine did
 * it or can't, which takes up to a minute. Nothing waits here to be sent later.
 *
 * On the main thread, as [Lists].
 */
class Turns(
    private val lists: Lists,
    private val scope: CoroutineScope,
    private val api: suspend () -> FleetApi?,
) {
    private val _state = MutableStateFlow(TurnsState())
    val state: StateFlow<TurnsState> = _state.asStateFlow()

    private val sending = mutableSetOf<Job>()

    init {
        scope.launch { lists.state.collect(::settle) }
    }

    fun turn(box: TurnBox, to: Turn): Boolean {
        // One at a time; one that was answered holds nothing up.
        if (_state.value.going[box.list].let { it != null && it.rev == null }) return false
        val going = Going(to, box.copy(going = null))
        _state.update { it.copy(going = it.going + (box.list to going)) }
        val job = scope.launch {
            try {
                val server = api() ?: throw IllegalStateException("not connected yet")
                val answer = root(server.setUp(box.list, "", buildJsonObject { put("running", to.wire) }))
                _state.update { it.copy(going = it.going + (box.list to going.copy(rev = answer.long("rev") ?: 0))).say(said(box, to, answer.text("waits"))) }
                settle(lists.state.value)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val text = refusal(e, start = false)?.let(to::refused) ?: "No answer from the fleet server. Its row says whether it is so."
                _state.update { it.copy(going = it.going - box.list).say(Said(text, trouble = true)) }
            }
            lists.reload()
        }
        sending += job
        job.invokeOnCompletion { sending -= job }
        return true
    }

    /** [waits]: why its machine hasn't done it yet. */
    private fun said(box: TurnBox, to: Turn, waits: String?): Said {
        val it = "The assistant for ${box.title}"
        val text = when (to) {
            Turn.Pause -> "$it is paused"
            Turn.Resume -> "$it goes on"
            Turn.Off -> "$it is off"
        }
        if (waits != null) {
            val why = plain(waits).trimEnd('.')
            return Said(if (to == Turn.Resume) "$text as soon as it can: $why." else "$text, but not stopped yet: $why.", trouble = true)
        }
        val yours = if (to != Turn.Off) "" else when (box.sessions) {
            0 -> ""
            1 -> " Its session is yours now."
            else -> " Its ${box.sessions} sessions are yours now."
        }
        return Said("$text.$yours", trouble = false)
    }

    /** The owner saw [said]. */
    fun heard(said: Said) = _state.update { it.copy(unseen = it.unseen - said) }

    private fun settle(s: ListsState) {
        if (!s.loaded || (s.error != null && s.old.isEmpty())) return
        val revs = s.lists.associate { it.id to it.rev }
        _state.update { now -> now.copy(going = now.going.filter { (list, g) -> g.rev == null || revs[list]?.let { it < g.rev } == true }) }
    }

    /** Leaving the fleet forgets it all. */
    fun clearAll() {
        sending.toList().forEach { it.cancel() }
        _state.value = TurnsState()
    }
}
