package dev.pooltime.core.lists

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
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
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlin.uuid.ExperimentalUuidApi
import kotlin.uuid.Uuid

@Serializable
enum class GivenStep {
    /** Can still be taken back: nothing was sent. */
    Holding,

    /** It goes by itself: now, or once the server can be reached. */
    Going,

    /** The list has it. It is kept until the list is read with it. */
    There,

    /** It was refused: the question waits again. */
    Failed,
}

/** An answer to a question on a list. */
@Serializable
data class Given(
    val list: String,
    /** `Q7`. */
    val question: String,
    /** The question's text, for when it is no longer there. */
    val asked: String,
    /** What the owner had before them. The server takes the answer only to just that. */
    val shown: JsonObject,
    /** Which option, from 1, or their own [words]. */
    val picked: Int? = null,
    val words: String? = null,
    /** What the screen calls it. */
    val label: String,
    val step: GivenStep = GivenStep.Holding,
    /** While it is held: when it goes (Unix ms). */
    val goes: Long = 0,
    /** Where the list is with it. */
    val rev: Long = 0,
    /** Why it was refused. */
    val why: String? = null,
) {
    fun isFor(list: String, question: String): Boolean = this.list == list && this.question == question
}

/** Something said to an assistant that hasn't arrived. */
@Serializable
data class Told(val list: String, val text: String, val id: String, /** Why it was refused. */ val why: String? = null, /** The request it is about (`R12`). */ val about: String? = null)

@Serializable
data class OnLists(
    val given: List<Given> = emptyList(),
    val told: List<Told> = emptyList(),
    /** What is typed and not sent: for a question (`list/Q7`), or to the assistant (`list/`). */
    val typed: Map<String, String> = emptyMap(),
) {
    fun of(list: String, question: String): Given? = given.firstOrNull { it.isFor(list, question) }

    val holding: Given? get() = given.firstOrNull { it.step == GivenStep.Holding }
}

/**
 * What the owner answers and says on the assistants' lists. An answer waits [HOLD_MS] in which it can be
 * taken back, and then goes to the server, which takes the same one twice as one. What can't go waits for
 * the connection, here and through an end of the app; what is refused says why, and its question waits
 * again. On the main thread, as the drafts.
 */
@OptIn(ExperimentalUuidApi::class)
class ListAnswers(
    private val fleet: StateFlow<SessionsState>,
    private val lists: Lists,
    private val drafts: DraftStore,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
    private val api: suspend () -> FleetApi?,
) {
    private val json = Json { ignoreUnknownKeys = true }
    private val _state = MutableStateFlow(load())
    val state: StateFlow<OnLists> = _state.asStateFlow()
    private var timer: Job? = null
    private var sending: Job? = null

    /** Until what failed is tried again. */
    private var pause: Job? = null

    /** Something new is to be sent, or the connection is back: what failed in this round goes again without a [pause]. */
    private var afresh = false

    init {
        scope.launch { fleet.map { it.link == Link.Live }.distinctUntilChanged().collect { if (it) go() } }
        scope.launch { lists.state.collect(::settle) }
    }

    /** One that was held when the app was ended was meant: it goes. */
    private fun load(): OnLists {
        val saved = drafts.load(DraftKeys.LISTS).text.ifBlank { return OnLists() }
        val was = runCatching { json.decodeFromString(OnLists.serializer(), saved) }.getOrNull() ?: return OnLists()
        return was.copy(given = was.given.map { if (it.step == GivenStep.Holding) it.copy(step = GivenStep.Going) else it })
    }

    private fun change(now: Boolean = true, f: (OnLists) -> OnLists) {
        val next = f(_state.value)
        if (next == _state.value) return
        _state.value = next
        if (next == OnLists()) drafts.clear(DraftKeys.LISTS) else drafts.update(DraftKeys.LISTS, Draft(json.encodeToString(OnLists.serializer(), next)))
        if (now) drafts.flush()
    }

    private fun put(g: Given) = change { s -> s.copy(given = s.given.filterNot { it.isFor(g.list, g.question) } + g) }

    /** Answer [q] of [list] with its option [picked] (from 1). False when that is none of its options. */
    fun pick(list: String, q: ListQuestion, picked: Int): Boolean {
        val option = q.question.options.firstOrNull { it.number == picked } ?: return false
        return hold(q, Given(list, q.question.id, q.question.text, q.shown, picked = picked, label = option.label))
    }

    fun say(list: String, q: ListQuestion, words: String): Boolean {
        val said = words.trim().ifEmpty { return false }
        return hold(q, Given(list, q.question.id, q.question.text, q.shown, words = said, label = said))
    }

    private fun hold(q: ListQuestion, g: Given): Boolean {
        // One that left, or is about to, can't be caught up with: two would be on their way.
        if (_state.value.of(g.list, g.question)?.let { it.step == GivenStep.Going || it.step == GivenStep.There } == true) return false
        // Another question's that is still held goes at once.
        if (_state.value.holding?.isFor(g.list, g.question) == false) sendNow()
        timer?.cancel()
        val wait = if (q.forGood) HOLD_FOR_GOOD_MS else HOLD_MS
        put(g.copy(step = GivenStep.Holding, goes = clock() + wait))
        timer = scope.launch {
            delay(wait)
            sendNow()
        }
        return true
    }

    /** Take back the answer that hasn't gone yet; which it was. Words typed for it are there again. */
    fun undo(): Given? {
        val g = _state.value.holding ?: return null
        timer?.cancel()
        change { s -> s.copy(given = s.given - g) }
        return g
    }

    /** The questions are left, or another one was answered: what is held goes. */
    fun sendNow() {
        timer?.cancel()
        val g = _state.value.holding ?: return
        put(g.copy(step = GivenStep.Going))
        go()
    }

    /** Whether something is on its way, for which the app should stay a moment. */
    fun going(): Boolean = fleet.value.link == Link.Live && _state.value.run { given.any { it.step == GivenStep.Going } || told.any { it.why == null } }

    /** What is typed in the field of [question], or to the assistant of [list]. */
    fun typed(list: String, question: String = ""): String = _state.value.typed["$list/$question"].orEmpty()

    fun type(list: String, question: String, words: String) = change(now = false) { s ->
        s.copy(typed = if (words.isEmpty()) s.typed - "$list/$question" else s.typed + ("$list/$question" to words))
    }

    /** Say [text] to the assistant of [list], perhaps [about] one of its requests. */
    fun tell(list: String, text: String, about: String? = null): Boolean {
        val said = text.trim().ifEmpty { return false }
        change { s -> s.copy(told = s.told + Told(list, said, Uuid.random().toString(), about = about), typed = s.typed - "$list/") }
        go()
        return true
    }

    /** Try once more to say what was refused. */
    fun tellAgain(told: Told) {
        change { s -> s.copy(told = s.told.map { if (it.id == told.id) it.copy(why = null) else it }) }
        go()
    }

    /** What was refused isn't to be said any more: its words are in the field again, after what is there. */
    fun untell(told: Told) = change { s ->
        // One that may be on its way could arrive all the same.
        if (s.told.none { it.id == told.id && it.why != null }) return@change s
        val at = "${told.list}/"
        s.copy(told = s.told.filterNot { it.id == told.id }, typed = s.typed + (at to listOfNotNull(s.typed[at]?.ifBlank { null }, told.text).joinToString("\n")))
    }

    /** Send all that waits, one after the other; what failed before is tried again at once. */
    private fun go() {
        pause?.cancel()
        afresh = true
        if (sending?.isActive == true) return
        sending = scope.launch {
            var tries = 0
            while (fleet.value.link == Link.Live) {
                val to = api() ?: return@launch
                if (afresh) tries = 0
                afresh = false
                // A list that can't be reached holds up no other; on one, messages keep their order.
                val stuck = mutableSetOf<String>()
                while (true) {
                    val s = _state.value
                    val g = s.given.firstOrNull { it.step == GivenStep.Going && it.list !in stuck }
                    val t = s.told.firstOrNull { it.why == null && it.list !in stuck }
                    if (g != null) send(to, g) || stuck.add(g.list) else if (t != null) send(to, t) || stuck.add(t.list) else break
                }
                if (stuck.isEmpty()) return@launch
                if (afresh) continue
                val wait = launch { delay(AGAIN_MS[minOf(tries++, AGAIN_MS.lastIndex)]) }
                pause = wait
                wait.join()
            }
        }
    }

    /** False when it is to be tried again. */
    private suspend fun send(to: FleetApi, g: Given): Boolean = attempt({
        val rev = to.answerQuestion(g.list, g.question, g.shown, g.picked, g.words)
        change { s -> s.copy(given = s.given.map { if (it == g) g.copy(step = GivenStep.There, rev = rev) else it }, typed = s.typed - "${g.list}/${g.question}") }
    }) { why -> change { s -> s.copy(given = s.given.map { if (it == g) g.copy(step = GivenStep.Failed, why = why) else it }) } }

    private suspend fun send(to: FleetApi, t: Told): Boolean = attempt({
        to.tellAssistant(t.list, t.text, t.id, t.about)
        change { it.copy(told = it.told - t) }
    }) { why -> change { s -> s.copy(told = s.told.map { if (it.id == t.id) it.copy(why = why) else it }) } }

    private suspend fun attempt(sends: suspend () -> Unit, onRefused: (String) -> Unit): Boolean {
        try {
            sends()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            onRefused(refused(e) ?: return false)
        }
        lists.reload()
        return true
    }

    /** Why the same would be refused again; null when it may go later. */
    private fun refused(e: Exception): String? = when (e) {
        is ApiError.Server -> if (e.status in 400..499 && e.status != 408 && e.status != 429) (if (e.status == 409) CHANGED else e.message ?: "it was refused") else null
        is ApiError.Unauthorized, is ApiError.Forbidden, is ApiError.VersionMismatch, is ApiError.CertificateMismatch -> e.message
        else -> null
    }

    /** A newer list: what it has is over, and so is what was refused and is no longer asked. */
    private fun settle(s: ListsState) {
        // An error that names no list: none was read.
        if (!s.loaded || (s.error != null && s.old.isEmpty())) return
        val lists = s.lists.associateBy { it.id }
        change { all ->
            // Their own words to a question that is gone: they stand in the assistant's field, like those typed for one that goes while it is open.
            val left = all.given.filter { it.step == GivenStep.Failed && it.words != null && it.list !in s.old && lists[it.list]?.question(it.question) == null && it.list in lists }
            val typed = left.fold(all.typed) { t, g ->
                val at = "${g.list}/"
                t - "${g.list}/${g.question}" + (at to listOfNotNull(t[at]?.ifBlank { null }, g.words).joinToString("\n"))
            }
            all.copy(typed = typed, given = all.given.filter { g ->
                if (g.list in s.old) return@filter true
                val list = lists[g.list]
                when (g.step) {
                    GivenStep.Holding, GivenStep.Going -> true
                    GivenStep.There -> list != null && list.rev < g.rev
                    GivenStep.Failed -> list?.question(g.question) != null
                }
            })
        }
    }

    /** Leaving the fleet forgets it all; the drafts go with theirs. */
    fun clearAll() {
        timer?.cancel()
        sending?.cancel()
        _state.value = OnLists()
    }

    companion object {
        const val HOLD_MS = 5_000L

        /** For what can't be undone. */
        const val HOLD_FOR_GOOD_MS = 10_000L
        const val CHANGED = "the question has changed meanwhile"
        private val AGAIN_MS = listOf(1_000L, 3_000L, 10_000L, 30_000L)
    }
}
