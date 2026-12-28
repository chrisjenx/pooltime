package dev.pooltime.core.board

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** How far an answer given here has come. It is taken only once a newer board says so. */
@Serializable
enum class AnswerStep {
    /** Can still be taken back: nothing was sent. */
    Holding,
    Sending,

    /** It left for the session, which may be busy and not know it yet. */
    Sent,

    /** The connection dropped while it was sent, so it may have arrived. */
    Unsure,

    /** It did not go. */
    Failed,
}

/** An answer to question [question] of a board. */
@Serializable
data class BoardAnswer(
    val question: String,
    /** The question's own text and when it was asked: one asked again under the same id is another. */
    val asked: String,
    val askedAt: Long? = null,
    /** The reply as it goes to the session. */
    val send: String,
    /** The option that was tapped, or null when [words] were typed. */
    val option: String? = null,
    val words: String? = null,
    val step: AnswerStep = AnswerStep.Holding,
    /** Unix ms [step] began; while it is held, when it goes. */
    val at: Long = 0,
    /** Why it did not go. */
    val why: String? = null,
) {
    /** What the screen calls it. */
    val label: String get() = option ?: words.orEmpty()

    /** Given and not known to have failed: the question needs nothing from its owner now. */
    val underWay: Boolean get() = step == AnswerStep.Holding || step == AnswerStep.Sending || step == AnswerStep.Sent
}

/** Words typed for a question that is no longer asked: kept until their owner says what to do with them. */
@Serializable
data class Unsent(val question: String, val asked: String, val words: String)

/** What was answered on one session's board from this device. */
@Serializable
data class SessionAnswers(val answers: List<BoardAnswer> = emptyList(), val unsent: List<Unsent> = emptyList()) {
    fun of(question: String): BoardAnswer? = answers.firstOrNull { it.question == question }
    val holding: BoardAnswer? get() = answers.firstOrNull { it.step == AnswerStep.Holding }
}

/**
 * The answers given on boards: each waits [HOLD_MS], in which it can be taken back, and then goes to
 * the session through [sender]. They outlive the screens and, in the [DraftStore], the app. Typed words
 * stay in their draft until a newer board shows that the session has them; nothing else clears them.
 *
 * Everything here runs on one thread ([scope]'s, the main one), as the drafts do.
 */
class BoardAnswers(
    private val sender: AnswerSender,
    private val drafts: DraftStore,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
) {
    private val json = Json { ignoreUnknownKeys = true }
    private val states = HashMap<String, MutableStateFlow<SessionAnswers>>()
    private val timers = HashMap<String, Job>()

    /** Sessions at a dialog of their own: the next reply would answer that, not the board's question. */
    private val atDialog = HashSet<String>()

    fun of(sessionId: String): StateFlow<SessionAnswers> = state(sessionId).asStateFlow()

    private fun state(sessionId: String) = states.getOrPut(sessionId) { MutableStateFlow(load(sessionId)) }

    private fun load(sessionId: String): SessionAnswers {
        val text = drafts.load(DraftKeys.boardAnswers(sessionId)).text.ifBlank { return SessionAnswers() }
        val saved = runCatching { json.decodeFromString(SessionAnswers.serializer(), text) }.getOrNull() ?: return SessionAnswers()
        // The app was stopped in between: one still held was never sent, one being sent may have gone.
        return saved.copy(answers = saved.answers.map {
            when (it.step) {
                AnswerStep.Holding -> it.copy(step = AnswerStep.Failed, why = CLOSED_FIRST)
                AnswerStep.Sending -> it.copy(step = AnswerStep.Unsure)
                else -> it
            }
        })
    }

    private fun change(sessionId: String, f: (SessionAnswers) -> SessionAnswers) {
        val s = state(sessionId)
        val next = f(s.value)
        if (next == s.value) return
        s.value = next
        val key = DraftKeys.boardAnswers(sessionId)
        if (next == SessionAnswers()) {
            drafts.clear(key)
        } else {
            drafts.update(key, Draft(json.encodeToString(SessionAnswers.serializer(), next)))
            drafts.flush()
        }
    }

    private fun put(sessionId: String, a: BoardAnswer) =
        change(sessionId) { s -> s.copy(answers = s.answers.filter { it.question != a.question } + a) }

    /** The words typed for question [question], as they are now. */
    fun words(sessionId: String, question: String): String = drafts.load(DraftKeys.board(sessionId, question)).text

    fun type(sessionId: String, question: String, words: String) =
        drafts.update(DraftKeys.board(sessionId, question), Draft(words))

    /** Pick [option] of [q]; the one held before goes at once. */
    fun pick(sessionId: String, q: BoardQuestion, option: BoardOption, to: String = sessionId) =
        hold(sessionId, to, BoardAnswer(q.id, q.text, q.at, q.reply(option), option = option.label))

    /** Answer [q] with [words], which also stay in the question's draft until the session has them. */
    fun say(sessionId: String, q: BoardQuestion, words: String, to: String = sessionId) {
        if (words.isBlank()) return
        type(sessionId, q.id, words)
        hold(sessionId, to, BoardAnswer(q.id, q.text, q.at, q.reply(words), words = words.trim()))
    }

    private fun hold(sessionId: String, to: String, a: BoardAnswer) {
        val now = state(sessionId).value
        // A second tap, or an answer on its way: not another one.
        if (now.of(a.question)?.underWay == true) return
        sendNow(sessionId, to)
        put(sessionId, a.copy(step = AnswerStep.Holding, at = clock() + HOLD_MS))
        timers[sessionId] = scope.launch {
            delay(HOLD_MS)
            send(sessionId, to, a.question)
        }
    }

    /** Take back the answer that is still held: nothing is sent. Its question's id. */
    fun undo(sessionId: String): String? {
        val a = state(sessionId).value.holding ?: return null
        timers.remove(sessionId)?.cancel()
        change(sessionId) { s -> s.copy(answers = s.answers - a) }
        return a.question
    }

    /** Send the answer that is still held now (its screen is left, or the next one was given). */
    fun sendNow(sessionId: String, to: String = sessionId) {
        val a = state(sessionId).value.holding ?: return
        timers.remove(sessionId)?.cancel()
        // From here it can no longer be taken back.
        put(sessionId, a.copy(step = AnswerStep.Sending, at = clock()))
        scope.launch { send(sessionId, to, a.question) }
    }

    /** Send again an answer that failed, or that the session does not seem to have. */
    fun again(sessionId: String, question: String, to: String = sessionId) {
        val a = state(sessionId).value.of(question) ?: return
        if (a.step == AnswerStep.Holding || a.step == AnswerStep.Sending) return
        put(sessionId, a.copy(step = AnswerStep.Sending, at = clock(), why = null))
        scope.launch { send(sessionId, to, question) }
    }

    /** Forget a failed answer, to give another; its words stay in the draft. */
    fun drop(sessionId: String, question: String) =
        change(sessionId) { s -> s.copy(answers = s.answers.filterNot { it.question == question && !it.underWay }) }

    fun discard(sessionId: String, unsent: Unsent) = change(sessionId) { it.copy(unsent = it.unsent - unsent) }

    fun dialogOpen(sessionId: String, open: Boolean) {
        if (open) atDialog += sessionId else atDialog -= sessionId
    }

    private suspend fun send(sessionId: String, to: String, question: String) {
        val a = state(sessionId).value.of(question)?.takeIf { it.step == AnswerStep.Holding || it.step == AnswerStep.Sending } ?: return
        put(sessionId, a.copy(step = AnswerStep.Sending, at = clock()))
        val (step, why) = if (sessionId in atDialog) {
            AnswerStep.Failed to "it has a question of its own open, and would take this as the answer"
        } else when (val r = sender.send(to, a.send)) {
            SendResult.Gone -> AnswerStep.Sent to null
            SendResult.Unsure -> AnswerStep.Unsure to null
            is SendResult.Refused -> AnswerStep.Failed to r.why
        }
        // A board that came meanwhile may have settled it.
        if (state(sessionId).value.of(question)?.step == AnswerStep.Sending) put(sessionId, a.copy(step = step, at = clock(), why = why))
    }

    /**
     * A newer [board] came from the session's machine (not the device's copy); [before] is the one
     * shown until now. An answer whose question is no longer open was taken, unless it had not been
     * sent: then nothing is, and it is returned as dropped. Words typed for a question that went
     * without them are kept as [Unsent].
     */
    fun onBoard(sessionId: String, board: Board, before: Board?): List<BoardAnswer> {
        val open = board.questions.filter { it.open }.associateBy { it.id }
        val now = state(sessionId).value
        val dropped = mutableListOf<BoardAnswer>()
        val left = mutableListOf<BoardAnswer>()
        val unsent = now.unsent.toMutableList()
        for (a in now.answers) {
            val q = open[a.question]
            if (q != null && q.at == a.askedAt) {
                left += a
                continue
            }
            if (a.step == AnswerStep.Holding) timers.remove(sessionId)?.cancel()
            when (a.step) {
                AnswerStep.Holding, AnswerStep.Failed -> dropped += a
                // Asked again under the same id: whether the words arrived isn't known, so they stay.
                else -> if (q == null && a.words != null && words(sessionId, a.question).trim() == a.words) {
                    drafts.clear(DraftKeys.board(sessionId, a.question))
                }
            }
        }
        val asked = LinkedHashMap<String, String>()
        before?.questions?.forEach { asked[it.id] = it.text }
        now.answers.forEach { asked[it.question] = it.asked }
        for ((id, text) in asked) {
            if (id in open) continue
            val words = words(sessionId, id).trim()
            if (words.isEmpty()) continue
            unsent += Unsent(id, text, words)
        }
        change(sessionId) { SessionAnswers(left, unsent.distinct()) }
        // Only now that they are kept elsewhere.
        for (id in asked.keys) if (id !in open) drafts.clear(DraftKeys.board(sessionId, id))
        return dropped
    }

    /** Forget everything given (what is kept of it goes with the drafts); nothing held is sent. */
    fun clearAll() {
        timers.values.forEach { it.cancel() }
        timers.clear()
        states.clear()
        atDialog.clear()
    }

    companion object {
        /** How long an answer can be taken back, as a dismissed flag and an answer in the terminal. */
        const val HOLD_MS = 5_000L

        /** After this long without the session taking a sent answer, the screen offers its chat and another try. */
        const val SLOW_MS = 2 * 60_000L

        internal const val CLOSED_FIRST = "the app was closed first"
    }
}
