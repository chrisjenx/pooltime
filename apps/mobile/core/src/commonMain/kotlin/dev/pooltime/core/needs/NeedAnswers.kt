package dev.pooltime.core.needs

import dev.pooltime.core.board.messageOf
import dev.pooltime.core.board.sayable
import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.lists.GivenStep
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.outbox.After
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.Failure
import dev.pooltime.core.outbox.PLAN_APPROVED
import dev.pooltime.core.outbox.ShownQuestion
import dev.pooltime.core.outbox.failureOf
import dev.pooltime.core.outbox.takesAfter
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionStatus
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
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.Json
import kotlin.uuid.ExperimentalUuidApi
import kotlin.uuid.Uuid

/** One wait of one session: an answer to it is never an answer to another. [last]: the message a question in its text is in. */
fun keyOf(s: FleetSession, need: Need, last: String?): String = "@${s.sessionId}:" + when (need) {
    Need.Text -> "text:${last.orEmpty()}"
    is Need.Flag -> "flag:${need.since}"
    is Need.Plan -> "plan:${need.id}"
    is Need.Dialog -> "dialog:${need.id}"
    Need.Prompt -> "prompt"
}

/** The answer given here to the wait [need] of [s] as it stands now. */
fun List<NeedAnswer>.to(s: FleetSession, need: Need): NeedAnswer? = firstOrNull { it.session == s.sessionId && it.need == need && it.since == s.alertsWith?.since }

/** An answer to what a session waits with, and all that it is held against. */
@Serializable
data class NeedAnswer(
    /** The assistant's list it was given on. */
    val list: String,
    val session: String,
    val key: String,
    val need: Need,
    /** The same for every try: its machine takes it once. */
    val sendId: String,
    /** What goes, as the session gets it. */
    val text: String,
    /** What the screen calls it, and what it answers. */
    val label: String,
    val title: String,
    /** What its session goes by, for the bar that says where it goes. */
    val name: String = "",
    /** Since when its session waited, as its row said: a question in text has nothing else that names the wait. */
    val since: Long? = null,
    /** What the screen it was given on calls the question. */
    val item: String = "",
    /** Their own words, where it isn't a choice. */
    val words: String? = null,
    /** Where the session's machine itself holds it against the message it answers. */
    val after: After? = null,
    /** Else, for a question in text: the message that has to be the last one still. */
    val last: String? = null,
    /** With [last]: when somebody had last said something to it, which has to be so still. */
    val heard: Long? = null,
    val answers: List<DialogAnswer> = emptyList(),
    val shown: List<ShownQuestion> = emptyList(),
    /** Under a flag, `Done`: it goes once the session has the message. */
    val done: Boolean = false,
    /** The session has the message, and the flag is still to go. */
    val told: Boolean = false,
    val step: GivenStep = GivenStep.Holding,
    /** While it is held: when it goes (Unix ms). */
    val goes: Long = 0,
    /** When it was first sent, where that may have arrived (Unix ms). */
    val tried: Long? = null,
    /** When the session had it. */
    val there: Long = 0,
    val why: String? = null,
)

/**
 * What the owner answers to sessions on an assistant's page. As [dev.pooltime.core.lists.ListAnswers]: an answer
 * waits [HOLD_MS] in which it can be taken back, what can't go waits for the connection, through an end of
 * the app too, and what is refused says why. It goes only while its session still waits with just what was
 * shown. On the main thread, as the drafts.
 */
@OptIn(ExperimentalUuidApi::class)
class NeedAnswers(
    private val fleet: StateFlow<SessionsState>,
    private val drafts: DraftStore,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
    /** The session has this one: what was typed for it is done with, page or no page. */
    private val arrived: (NeedAnswer) -> Unit = {},
    private val api: suspend () -> FleetApi?,
) {
    private val json = Json { ignoreUnknownKeys = true }
    private val _state = MutableStateFlow(load())
    val state: StateFlow<List<NeedAnswer>> = _state.asStateFlow()
    private var timer: Job? = null
    private var sending: Job? = null
    private var pause: Job? = null
    private var afresh = false

    init {
        // Also where no page is open: what it still waits with a while later counts and stands there again.
        _state.value.filter { it.step == GivenStep.There }.forEach(::expire)
        scope.launch { fleet.map { it.link == Link.Live && !it.cached }.distinctUntilChanged().collect { if (it) go() } }
    }

    private fun expire(a: NeedAnswer) {
        scope.launch {
            delay((a.there + ASKS_AGAIN_MS - clock()).coerceIn(0, ASKS_AGAIN_MS))
            change { all -> all.filterNot { it.sendId == a.sendId && it.step == GivenStep.There } }
        }
    }

    /** Forget [a], which was said elsewhere. */
    fun drop(a: NeedAnswer) = change { all -> all.filterNot { it.sendId == a.sendId } }

    /** One that was held when the app was ended was meant: it goes. */
    private fun load(): List<NeedAnswer> {
        val saved = drafts.load(DraftKeys.NEEDS).text.ifBlank { return emptyList() }
        val was = runCatching { json.decodeFromString(ListSerializer(NeedAnswer.serializer()), saved) }.getOrNull() ?: return emptyList()
        return was.map { if (it.step == GivenStep.Holding) it.copy(step = GivenStep.Going) else it }
    }

    private fun change(f: (List<NeedAnswer>) -> List<NeedAnswer>) {
        val next = f(_state.value)
        if (next == _state.value) return
        _state.value = next
        if (next.isEmpty()) drafts.clear(DraftKeys.NEEDS) else drafts.update(DraftKeys.NEEDS, Draft(json.encodeToString(ListSerializer(NeedAnswer.serializer()), next)))
        drafts.flush()
    }

    // A refused answer to the same wait makes room, whichever message it was for: it would be read as this one's.
    private fun put(a: NeedAnswer) = change { all ->
        all.filterNot { it.key == a.key || (it.step == GivenStep.Failed && it.session == a.session && it.need == a.need && it.since == a.since) } + a
    }

    private fun update(a: NeedAnswer, f: (NeedAnswer) -> NeedAnswer) = change { all -> all.map { if (it.sendId == a.sendId) f(it) else it } }

    /** Answer what was [read] of [s] with its choice [picked], or with their own [words]. False when it can't be taken. */
    fun give(s: FleetSession, list: String, read: NeedRead, picked: String? = null, words: String? = null, item: String = ""): Boolean {
        if (read.shut != null) return false
        val said = (words ?: picked)?.trim()?.ifEmpty { null } ?: return false
        if (words == null && picked !in read.options) return false
        val one = listOf(DialogAnswer(read.line.orEmpty(), listOfNotNull(picked.takeIf { words == null }), words?.trim()))
        val a = NeedAnswer(list, s.sessionId, keyOf(s, read.need, read.last), read.need, Uuid.random().toString(), text = said, label = said, title = read.title, name = s.name, since = s.alertsWith?.since, item = item, words = words?.trim())
        return hold(
            when (read.need) {
                Need.Text -> {
                    val last = read.last ?: return false
                    val line = read.line
                    val snap = fleet.value.snapshot ?: return false
                    if (line != null && s.status == SessionStatus.Idle && takesAfter(snap, s) && sayable(said)) {
                        val after = After(last, line)
                        a.copy(text = messageOf(after, said), after = after, answers = one)
                    } else {
                        a.copy(text = aboutIt(line ?: read.about, "To what you asked last:", said), last = last, heard = read.heard)
                    }
                }
                is Need.Flag -> a.copy(text = aboutIt(read.about?.let(::quotable), "To what you need me for:", said), done = words == null)
                // Words under the no never approve it, whatever they are.
                is Need.Plan -> a.copy(text = if (words == null) PLAN_APPROVED else "No, keep planning: $said")
                is Need.Dialog, Need.Prompt -> return false
            },
        )
    }

    /** The answers of a dialog's card to all its questions. It goes at once, as from the session's own screen. */
    fun giveDialog(s: FleetSession, list: String, read: NeedRead, text: String, answers: List<DialogAnswer>, item: String = ""): Boolean {
        val need = read.need as? Need.Dialog ?: return false
        if (read.shut != null || text.isBlank()) return false
        val held = hold(NeedAnswer(list, s.sessionId, keyOf(s, need, null), need, Uuid.random().toString(), text, text, read.title, s.name, s.alertsWith?.since, item, answers = answers, shown = read.shown))
        if (held) sendNow()
        return held
    }

    private fun hold(a: NeedAnswer): Boolean {
        // One that left, or is about to, can't be caught up with: two would be on their way.
        if (_state.value.any { it.key == a.key && (it.step == GivenStep.Going || it.step == GivenStep.There) }) return false
        if (_state.value.any { it.step == GivenStep.Holding && it.key != a.key }) sendNow()
        timer?.cancel()
        put(a.copy(step = GivenStep.Holding, goes = clock() + HOLD_MS))
        timer = scope.launch {
            delay(HOLD_MS)
            sendNow()
        }
        return true
    }

    /** Take back the answer that hasn't gone yet; which it was. */
    fun undo(): NeedAnswer? {
        val a = _state.value.firstOrNull { it.step == GivenStep.Holding } ?: return null
        timer?.cancel()
        change { it - a }
        return a
    }

    fun sendNow() {
        timer?.cancel()
        change { all -> all.map { if (it.step == GivenStep.Holding) it.copy(step = GivenStep.Going) else it } }
        go()
    }

    fun going(): Boolean = fleet.value.link == Link.Live && _state.value.any { it.step == GivenStep.Going }

    /** Forget what is over: refused ones of another wait, and those the session has had for a while or went on from. */
    fun settle(stands: (NeedAnswer) -> Boolean) = change { all ->
        all.filter {
            when (it.step) {
                GivenStep.Holding, GivenStep.Going -> true
                // One that it still waits with a while later stands there again.
                GivenStep.There -> stands(it) && clock() - it.there < ASKS_AGAIN_MS
                GivenStep.Failed -> stands(it)
            }
        }
    }

    private fun go() {
        pause?.cancel()
        afresh = true
        if (sending?.isActive == true) return
        sending = scope.launch {
            var tries = 0
            while (fleet.value.link == Link.Live && !fleet.value.cached) {
                val to = api() ?: return@launch
                if (afresh) tries = 0
                afresh = false
                val stuck = mutableSetOf<String>()
                while (true) {
                    val a = _state.value.firstOrNull { it.step == GivenStep.Going && it.sendId !in stuck } ?: break
                    if (!send(to, a)) stuck.add(a.sendId)
                }
                if (stuck.isEmpty()) return@launch
                if (afresh) continue
                val wait = launch { delay(AGAIN_MS[minOf(tries++, AGAIN_MS.lastIndex)]) }
                pause = wait
                wait.join()
            }
        }
    }

    private fun fail(a: NeedAnswer, why: String) = update(a) { it.copy(step = GivenStep.Failed, why = why) }

    private fun wentOn(a: NeedAnswer) = fail(a, if (a.tried == null) "its session went on meanwhile" else "its session went on, and may have had it: look there")

    /** False when it is to be tried again. */
    private suspend fun send(to: FleetApi, a: NeedAnswer): Boolean {
        val snap = fleet.value.snapshot ?: return false
        val s = snap.sessions.firstOrNull { it.sessionId == a.session }
        // Away or moving: it goes once it is back.
        if (s == null) return snap.offlineSessions.none { it.sessionId == a.session }.also { if (it) fail(a, "the session is gone") }
        if (s.moving != null) return false
        var now = a
        try {
            if (!now.told) {
                if (!stillNeeds(s, now.need)) {
                    wentOn(now)
                    return true
                }
                // Read again right before, where its machine can't tell by itself.
                if (now.last != null) {
                    // Nothing was sent: a read that fails is tried again, and says nothing of the session.
                    val peek = try {
                        to.peek(now.session)
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        if (failureOf(e) == Failure.Final) throw e
                        null
                    } ?: return false
                    // After a try that may have arrived, what it heard may be this very answer: its id sees to that.
                    if (peek.last?.id != now.last || (now.tried == null && peek.heardAt != now.heard)) {
                        wentOn(now)
                        return true
                    }
                }
                val ago = now.tried?.let { maxOf(0, clock() - it) }
                val dialog = when (val need = now.need) {
                    is Need.Dialog -> need.id
                    is Need.Plan -> need.id
                    // Into no dialog or plan; the machine holds an [NeedAnswer.after] against the message itself.
                    else -> "".takeIf { now.after == null }
                }
                to.reply(now.session, now.text, sendId = now.sendId, triedMsAgo = ago, dialog = dialog, answers = now.answers.ifEmpty { null }, shown = now.shown.ifEmpty { null }, after = now.after)
                if (now.done) {
                    now = now.copy(told = true)
                    update(now) { now }
                }
            }
            // Only now that the session has it. A flag that is gone or newer stays as it is.
            val flag = now.need as? Need.Flag
            if (now.done && flag != null) {
                try {
                    to.dismissFlag(now.session, flag.since)
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    // Refused: the flag stays, and `Done` is not said a second time.
                    if (failureOf(e).let { it == Failure.NotSent || it == Failure.Maybe }) throw e
                }
            }
            now = now.copy(step = GivenStep.There, there = clock(), why = null)
            // Before the step is kept, which writes both at once: the app may be gone the next moment.
            arrived(now)
            update(now) { now }
            expire(now)
            return true
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            when (failureOf(e)) {
                Failure.NotSent -> return false
                Failure.Maybe -> {
                    if (!now.told) update(now) { it.copy(tried = it.tried ?: clock()) }
                    return false
                }
                Failure.Over, Failure.Answered -> wentOn(now)
                Failure.NotAsShown -> fail(now, "it asks something else by now")
                Failure.Final -> fail(now, (e as? ApiError)?.message?.trimEnd('.') ?: "it was refused")
            }
            return true
        }
    }

    /** Leaving the fleet forgets it all. */
    fun clearAll() {
        timer?.cancel()
        sending?.cancel()
        _state.value = emptyList()
    }

    companion object {
        const val HOLD_MS = 5_000L
        const val ASKS_AGAIN_MS = 60_000L
        private val AGAIN_MS = listOf(1_000L, 3_000L, 10_000L, 30_000L)
    }
}

/** [said] with what it is about before it: that in its own words where they can be quoted (`need.rs`). */
private fun aboutIt(what: String?, otherwise: String, said: String): String {
    val line = what?.trim()?.takeIf { quotes(it) }
    return if (line != null) "You asked: “$line”\n\n$said" else "$otherwise\n\n$said"
}

/** Whether a line can stand in a quote (`after::said_once`), as far as this app can tell. */
private fun quotes(line: String): Boolean = line.isNotEmpty() && line.length <= 300 && "•••" !in line && sayable(line) && line.none { it == '\n' || it in "\"«»„“”‘‚" }

/** So much of what a flag says as an answer to it can quote. */
private fun quotable(what: String): String {
    val all = buildString {
        for (c in what) when {
            c == '"' || c == '@' || c == '<' || c == '>' || c == '`' -> {}
            c.isISOControl() || c.isWhitespace() -> append(' ')
            c.isLetterOrDigit() || (c.code in 33..126 && c != '\'') -> append(c)
        }
    }
    val words = all.split(' ').filter { it.isNotEmpty() }.joinToString(" ")
    return if (words.length > 200) words.take(200).trimEnd() + "…" else words
}
