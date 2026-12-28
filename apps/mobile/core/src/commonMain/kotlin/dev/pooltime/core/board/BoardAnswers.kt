package dev.pooltime.core.board

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.outbox.BoardRef
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.needsInput
import dev.pooltime.core.sessions.runningTurn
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
import kotlin.uuid.ExperimentalUuidApi
import kotlin.uuid.Uuid

/** How far an answer given here has come. It is taken only once a newer board says so. */
@Serializable
enum class AnswerStep {
    /** Can still be taken back: nothing was sent. */
    Holding,
    Sending,

    /** Kept on this device, it goes by itself: [BoardAnswer.why] says when. */
    Waiting,

    /** The session has it, and may be busy and not have read it yet. */
    Sent,

    /** Its machine keeps it until the session runs: [BoardAnswer.why] in the machine's words. */
    AtMachine,

    /** The session took it, and its conversation doesn't show it. */
    NotSeen,

    /** The connection dropped while it was sent, so it may have arrived. */
    Unsure,

    /** It did not go. */
    Failed,
}

/** An answer to a question of a board: [to] is all it answers, which every step checks against the newest board. */
@Serializable
data class BoardAnswer(
    val to: BoardRef,
    val step: AnswerStep = AnswerStep.Holding,
    /** Unix ms [step] began; while it is held, when it goes. */
    val at: Long = 0,
    /** Why it did not go, or when it will (or is read). */
    val why: String? = null,
    /** A try before may have arrived. */
    val maybe: Boolean = false,
    /** Rows of the conversation that are an earlier try of it. */
    val rows: Set<String> = emptySet(),
    /** While it is held: what it takes the place of (itself, when it goes again), which undoing brings back. */
    val before: BoardAnswer? = null,
    /** Unix ms the session first had it. */
    val had: Long? = null,
    /** The session was seen in a turn since. */
    val ran: Boolean = false,
    /** Unix ms the first turn ended that it is known to have ended since: by then it has read this. */
    val read: Long? = null,
) {
    val question: String get() = to.question

    /** What the screen calls it. */
    val label: String get() = to.option ?: to.words.orEmpty()

    /** Given and not known to have failed: the question needs nothing from its owner now. */
    val underWay: Boolean get() = step != AnswerStep.Unsure && step != AnswerStep.Failed

    /** The owner may have it sent again: the session is not known to have it. */
    val mayGoAgain: Boolean get() = !underWay || step == AnswerStep.NotSeen

    /** The session has it, or may. */
    val mayBeThere: Boolean get() = maybe || step == AnswerStep.Sent || step == AnswerStep.AtMachine || step == AnswerStep.NotSeen || step == AnswerStep.Unsure

    /** Unix ms its owner is asked again, if the board still asks then: a while after the session read it. */
    val againAt: Long? get() = read?.takeIf { step == AnswerStep.Sent }?.let { it + BoardAnswers.ASKED_STILL_MS }
}

/** Words typed for a question: they stand in no other's field. */
@Serializable
data class Typed(val question: String, val asked: String, val at: Long? = null, val words: String) {
    fun isFor(q: BoardQuestion) = q.id == question && q.text == asked && q.at == at
}

/** Words typed for a question that is no longer asked: kept until their owner says what to do with them. */
@Serializable
data class Unsent(val question: String, val asked: String, val words: String)

/** Why an answer was not sent: its question went, or is another now, or takes other answers now; the app was closed first, or it couldn't be kept. */
@Serializable
enum class Dropped { Gone, Changed, Options, Closed, NotKept }

/** An answer that was given and not sent: its owner is told until they have seen it. */
@Serializable
data class BoardNotice(val question: String, val asked: String, val label: String, val words: Boolean, val why: Dropped)

/** What was typed and answered on one board from this device. */
@Serializable
data class SessionAnswers(
    val answers: List<BoardAnswer> = emptyList(),
    val typed: List<Typed> = emptyList(),
    val unsent: List<Unsent> = emptyList(),
    val notices: List<BoardNotice> = emptyList(),
) {
    fun of(question: String): BoardAnswer? = answers.firstOrNull { it.question == question }
    val holding: BoardAnswer? get() = answers.firstOrNull { it.step == AnswerStep.Holding }
}

/**
 * The answers given on boards: each waits [HOLD_MS], in which it can be taken back, and then goes to
 * the session through [sender], which says from then on how far it is. They outlive the screens and,
 * in the [DraftStore], the app.
 *
 * One rule keeps an answer from being lost, sent twice or read as another's: it carries all it
 * answers ([BoardRef]), and [settle] holds that against the newest board of its session ([reader])
 * whenever either changes, with or without a screen. What the board no longer asks doesn't go, and
 * its owner is told. While the newest board isn't known, nothing goes and nothing is decided.
 *
 * Boards are known by their session's job ([boardKey]). Everything here runs on one thread
 * ([scope]'s, the main one), as the drafts do.
 */
@OptIn(ExperimentalUuidApi::class)
class BoardAnswers(
    private val sender: AnswerSender,
    private val reader: BoardReader,
    private val drafts: DraftStore,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
) {
    private val json = Json { ignoreUnknownKeys = true }
    private val states = HashMap<String, MutableStateFlow<SessionAnswers>>()
    private val timers = HashMap<String, Job>()

    init {
        sender.connect(mayGo = ::mayGo, onShown = ::shown)
        reader.needed = { sender.waiting().mapTo(HashSet()) { it.board } + states.filterValues { it.value.holding != null }.keys }
        reader.onRead = { key ->
            settle(key)
            sender.recheck()
        }
        scope.launch {
            sender.changes.collect {
                (states.keys + sender.waiting().map { it.board }).forEach(::settle)
                reader.look()
            }
        }
    }

    /**
     * Whether [ref] may go now: the newest board asks exactly it, and it is the answer its owner gave
     * last, which can no longer be taken back.
     */
    private fun mayGo(ref: BoardRef): Boolean {
        val given = states[ref.board]?.value?.of(ref.question)
        if (given != null && (given.to.answer != ref.answer || given.step == AnswerStep.Holding)) return false
        return reader.current(ref.board)?.asks(ref) == true
    }

    fun of(board: String): StateFlow<SessionAnswers> = state(board).asStateFlow()

    private fun state(board: String): MutableStateFlow<SessionAnswers> = states.getOrPut(board) { MutableStateFlow(load(board)) }

    private fun load(board: String): SessionAnswers {
        val text = drafts.load(DraftKeys.board(board)).text.ifBlank { return SessionAnswers() }
        val saved = runCatching { json.decodeFromString(SessionAnswers.serializer(), text) }.getOrNull() ?: return SessionAnswers()
        // The app was stopped in between. One still held was never sent, unless it had just left.
        val notices = saved.notices.toMutableList()
        return saved.copy(
            answers = saved.answers.map { a ->
                val before = a.before
                when {
                    a.step != AnswerStep.Holding -> a
                    before?.to?.answer == a.to.answer -> before!!
                    sender.where(a.to.answer) != null -> a.copy(step = AnswerStep.Sending, before = null).also { before?.let { b -> sender.takeBack(b.to.answer) } }
                    else -> notSent(a, Dropped.Closed, notices)
                }
            }.map(::located),
            notices = notices.distinct(),
        )
    }

    /**
     * What stays of [a], which surely did not go now: the answer it took the place of where the session
     * may have that, and then its owner is told of [a] apart ([notices]).
     */
    private fun notSent(a: BoardAnswer, why: Dropped, notices: MutableList<BoardNotice>): BoardAnswer {
        val said = if (why == Dropped.Closed) CLOSED_FIRST else NOT_KEPT
        val before = a.before?.let(::located)
        val failed = a.copy(step = AnswerStep.Failed, at = clock(), why = said, maybe = false, before = null)
        if (before == null) return failed
        val same = before.to.answer == a.to.answer
        if (!before.mayBeThere) {
            // They had put another one in its place: it must not go later.
            if (!same) sender.takeBack(before.to.answer)
            return failed
        }
        if (same) return if (before.step == AnswerStep.Unsure) before.copy(why = said) else before
        notices += BoardNotice(a.question, a.to.asked, a.label, a.to.words != null, why)
        return before
    }

    /** Where [a] is by now. */
    private fun located(a: BoardAnswer): BoardAnswer {
        if (a.step == AnswerStep.Holding) return a
        val w = sender.where(a.to.answer) ?: when (a.step) {
            AnswerStep.Sending -> AnswerSender.Where(AnswerStep.Unsure)
            AnswerStep.Waiting -> AnswerSender.Where(AnswerStep.Failed, TAKEN_BACK)
            // The conversation shows it ([shown]), or its owner deleted its bubble there.
            else -> return a
        }
        // Its machine still says that it keeps it once the session stops again after reading it.
        if (w.step == AnswerStep.AtMachine && a.read != null) return a
        val has = w.step == AnswerStep.Sent || w.step == AnswerStep.AtMachine || w.step == AnswerStep.NotSeen
        val maybe = !has && (w.maybe || a.maybe)
        // Not sent now, but perhaps before.
        val step = if (w.step == AnswerStep.Failed && maybe) AnswerStep.Unsure else w.step
        val had = if (step == AnswerStep.Sent) a.had ?: clock() else a.had.takeIf { step == AnswerStep.NotSeen }
        val at = if (had != null && step == AnswerStep.Sent) had else if (step == a.step) a.at else clock()
        return if (step == a.step && w.why == a.why && maybe == a.maybe && had == a.had) a
        else a.copy(step = step, why = w.why, maybe = maybe, at = at, had = had, ran = a.ran && had != null, read = a.read.takeIf { had != null })
    }

    /**
     * [a], with the end of the first turn that its session is known to have ended since it has it: by
     * then it has read it, as it reads what it was sent at its next step. What can't be told stays
     * open: of a session that is away or asks something itself, or whose row only shows what was just
     * sent to it.
     */
    private fun followed(a: BoardAnswer, s: FleetSession?): BoardAnswer {
        val had = a.had ?: return a
        if (a.step != AnswerStep.Sent || a.read != null || s == null || s.unsettled || needsInput(s)) return a
        if (runningTurn(s)) return if (a.ran) a else a.copy(ran = true)
        // It was quiet later than it had this, so it ran while nobody looked.
        val quiet = s.activity?.since?.takeIf { it > had + CLOCKS_MS }?.coerceAtMost(clock())
        return if (a.ran || quiet != null) a.copy(read = quiet ?: clock()) else a
    }

    /** Whether the owner is asked again though they gave [a]: the session has long read it, and its newest board still asks. */
    fun asksAgain(board: String, a: BoardAnswer): Boolean =
        a.againAt?.let { clock() >= it } == true && reader.current(board)?.open(a.question)?.let(a.to::sameAs) == true

    /** The conversation shows answer [ref] as [row]: the session has it, whatever was known before. */
    private fun shown(ref: BoardRef, row: String) {
        val a = state(ref.board).value.of(ref.question) ?: return
        fun has(it: BoardAnswer) = (it.had ?: clock()).let { at -> it.copy(step = AnswerStep.Sent, why = null, maybe = false, rows = it.rows + row, at = at, had = at, before = null) }
        if (a.to.answer == ref.answer) {
            // Not again.
            if (a.step == AnswerStep.Holding) timers.remove(ref.board)?.cancel()
            put(ref.board, has(a))
        } else if (a.before?.to?.answer == ref.answer) {
            put(ref.board, a.copy(before = has(a.before)))
        }
    }

    /** False when it couldn't be written (a full disk); it is known here all the same. */
    private fun change(board: String, f: (SessionAnswers) -> SessionAnswers): Boolean {
        val s = state(board)
        val next = f(s.value)
        if (next == s.value) return true
        s.value = next
        store(board, next)
        return drafts.flush()
    }

    private fun store(board: String, s: SessionAnswers) =
        if (s == SessionAnswers()) drafts.clear(DraftKeys.board(board)) else drafts.update(DraftKeys.board(board), Draft(json.encodeToString(SessionAnswers.serializer(), s)))

    private fun put(board: String, a: BoardAnswer): Boolean = change(board) { s -> s.with(a) }

    private fun SessionAnswers.with(a: BoardAnswer) = copy(answers = answers.filter { it.question != a.question } + a)

    /** The words typed for [q], as they are now. */
    fun words(board: String, q: BoardQuestion): String = state(board).value.typed.firstOrNull { it.isFor(q) }?.words.orEmpty()

    /** Written a moment later, as every draft is. */
    fun type(board: String, q: BoardQuestion, words: String) {
        val s = state(board)
        s.value = s.value.copy(typed = s.value.typed.filterNot { it.isFor(q) } + listOfNotNull(Typed(q.id, q.text, q.at, words).takeIf { words.isNotEmpty() }))
        store(board, s.value)
    }

    /** Pick [option] of [q]; the one held before goes at once. */
    fun pick(board: String, q: BoardQuestion, option: BoardOption) =
        give(board, BoardRef(board, newId(), q.id, q.text, q.at, q.look, option = option.label, send = q.reply(option)))

    /** Answer [q] with [words], which also stay in its field until the session has them. */
    fun say(board: String, q: BoardQuestion, words: String) {
        if (words.isBlank()) return
        type(board, q, words)
        give(board, BoardRef(board, newId(), q.id, q.text, q.at, q.look, words = words.trim(), send = q.reply(words)))
    }

    private fun newId() = Uuid.random().toString()

    private fun give(board: String, ref: BoardRef) {
        val now = state(board).value.of(ref.question)?.let(::located)
        // A second tap, or an answer on its way: not another one.
        if (now != null && now.underWay && !asksAgain(board, now)) return
        hold(board, BoardAnswer(ref, before = now))
    }

    /** Send again the answer to [q], as its owner reads that now: one that failed, or that the session does not seem to have. */
    fun again(board: String, q: BoardQuestion) {
        val a = state(board).value.of(q.id)?.let(::located)?.takeIf { it.mayGoAgain } ?: return
        hold(board, a.copy(to = a.to.copy(look = q.look), why = null, maybe = a.maybe || a.step != AnswerStep.Failed, before = a))
    }

    private fun hold(board: String, a: BoardAnswer) {
        sendNow(board)
        val held = a.copy(step = AnswerStep.Holding, at = clock() + HOLD_MS)
        // Not kept it would be gone with the app: better said now than found out later.
        if (!put(board, held)) return notKept(board, held)
        timers[board] = scope.launch {
            delay(HOLD_MS)
            post(board, held)
        }
        reader.look()
    }

    private fun notKept(board: String, a: BoardAnswer) {
        val notices = state(board).value.notices.toMutableList()
        val left = notSent(a, Dropped.NotKept, notices)
        change(board) { s -> s.with(left).copy(notices = notices.distinct()) }
    }

    /** Take back the answer that is still held: nothing is sent, and what it took the place of is back. Its question's id. */
    fun undo(board: String): String? {
        val a = state(board).value.holding ?: return null
        timers.remove(board)?.cancel()
        change(board) { s -> a.before?.let { s.with(located(it)) } ?: s.copy(answers = s.answers - a) }
        // What is back may go again ([mayGo]).
        sender.recheck()
        return a.question
    }

    /** The app is left: whatever is held on any board goes now. */
    fun sendNow() = states.keys.toList().forEach(::sendNow)

    /** Send the answer that is still held now (its screen is left, or the next one was given). */
    fun sendNow(board: String) {
        val a = state(board).value.holding ?: return
        timers.remove(board)?.cancel()
        post(board, a)
    }

    /** [a] leaves for the outbox, which sends it once it may go; from here it can no longer be taken back. */
    private fun post(board: String, a: BoardAnswer) {
        val out = a.copy(step = AnswerStep.Sending, at = clock(), why = null, before = null)
        val session = reader.session(board) ?: return Unit.also { put(board, out.copy(step = AnswerStep.Failed, why = "the session is gone")) }
        try {
            if (a.before?.to?.answer != a.to.answer || !sender.again(a.to, a.rows)) sender.send(session, a.to, a.rows)
        } catch (e: Exception) {
            return notKept(board, a)
        }
        // Another answer takes the place of one that did not go.
        a.before?.to?.answer?.takeIf { it != a.to.answer }?.let(sender::takeBack)
        put(board, out)
        settle(board)
        reader.look()
        // Held until now ([mayGo]).
        sender.recheck()
    }

    fun discard(board: String, unsent: Unsent) = change(board) { it.copy(unsent = it.unsent - unsent) }

    /** The owner has seen [notice]. */
    fun seen(board: String, notice: BoardNotice) = change(board) { it.copy(notices = it.notices - notice) }

    /**
     * Hold everything given on [board] against its newest list. An answer the list still asks for
     * stays. One whose question went or changed was taken, unless it surely hasn't been sent: then it
     * isn't, and its owner is told. Words typed for a question that went are kept as [Unsent].
     */
    private fun settle(board: String) {
        val s = reader.live(board)
        // First what the session did with it, which its machine says nothing of.
        change(board) { it.copy(answers = it.answers.map { a -> followed(located(followed(a, s)), s) }) }
        val newest = reader.current(board) ?: return
        val gone = reader.withdrawn(board)
        val now = state(board).value
        val left = mutableListOf<BoardAnswer>()
        val taken = mutableListOf<BoardRef>()
        val notices = now.notices.toMutableList()
        for (a in now.answers) {
            val q = newest.open(a.question)
            if (newest.asks(a.to).let { it == true || (it == null) }) {
                left += a
                continue
            }
            // Going again, it is still what it was before.
            val was = a.before?.takeIf { a.step == AnswerStep.Holding && it.to.answer == a.to.answer } ?: a
            val unsent = !was.maybe && (was.step == AnswerStep.Holding || was.step == AnswerStep.Failed || sender.unsent(a.to.answer))
            val same = q != null && a.to.sameAs(q)
            if ((same || gone) && !unsent) {
                // Without a board nothing says that it was taken: the question may be back with it.
                left += was
            } else if (unsent && q != null && a.to.fits(q)) {
                // Only what there is to see has changed: they see that first, with what they chose.
                sender.takeBack(a.to.answer)
                a.before?.takeIf { it.to.answer != a.to.answer }?.let { sender.takeBack(it.to.answer) }
                left += if (was.step == AnswerStep.Failed) was else a.copy(step = AnswerStep.Failed, at = clock(), why = LOOKS_NEW, before = null)
            } else if (unsent && gone && sender.waiting(a.to.answer)) {
                // Its chat has it, and is all there is left to say it.
                sender.over(a.to.answer)
            } else if (unsent) {
                // Nobody waits for it any more: it must not go later.
                sender.takeBack(a.to.answer)
                notices += noticeOf(a.to, newest)
            } else {
                taken += a.to
            }
            if (a.step == AnswerStep.Holding) timers.remove(board)?.cancel()
        }
        val unsent = now.unsent.toMutableList()
        val typed = now.typed.filter { t ->
            val q = newest.open(t.question)
            // Without a board there is no list to keep them in: they stay as they are.
            if (gone || (q?.let(t::isFor) ?: newest.mayHide(t.question))) return@filter true
            // What the session has isn't unsent.
            val arrived = taken.any { it.question == t.question && it.asked == t.asked && it.at == t.at && it.words == t.words.trim() }
            if (!arrived && t.words.isNotBlank()) {
                unsent += Unsent(t.question, t.asked, t.words.trim())
                // Another question stands there now, with an empty field.
                if (q != null && notices.none { it.question == t.question && it.asked == t.asked }) notices += BoardNotice(t.question, t.asked, t.words.trim(), words = true, Dropped.Changed)
            }
            false
        }
        // One this screen has let go of (on its way when its question went, or sent again from the chat) stays there, and doesn't go.
        for (ref in sender.waiting()) if (ref.board == board) {
            val given = left.firstOrNull { it.question == ref.question }
            if (newest.asks(ref) == false) {
                if (!gone && sender.unsent(ref.answer)) notices += noticeOf(ref, newest)
                sender.over(ref.answer)
            } else if (given != null && given.to.answer != ref.answer && given.step != AnswerStep.Holding) {
                // They gave another answer since.
                sender.over(ref.answer)
            }
        }
        change(board) { SessionAnswers(left, typed, unsent.distinct(), notices.distinct()) }
    }

    private fun noticeOf(ref: BoardRef, newest: Board): BoardNotice {
        val q = newest.open(ref.question)
        return BoardNotice(ref.question, ref.asked, ref.option ?: ref.words.orEmpty(), ref.words != null, if (q == null) Dropped.Gone else if (ref.sameAs(q)) Dropped.Options else Dropped.Changed)
    }

    /** Forget everything given (what is kept of it goes with the drafts); nothing held is sent. */
    fun clearAll() {
        timers.values.forEach { it.cancel() }
        timers.clear()
        states.clear()
    }

    companion object {
        /** How long an answer can be taken back, as a dismissed flag and an answer in the terminal. */
        const val HOLD_MS = 5_000L

        /** So much later than an answer the session's clock must have it quiet to say that it ran since: two clocks differ. */
        private const val CLOCKS_MS = 5_000L

        /** This long after the session read an answer the board still asks for, its owner is asked again. */
        const val ASKED_STILL_MS = 5 * 60_000L

        /** After this long without a newer list that says it was read, the screen offers the chat. */
        const val SLOW_MS = 2 * 60_000L

        internal const val CLOSED_FIRST = "the app was closed first"
        internal const val TAKEN_BACK = "it was taken back in the chat"
        internal const val LOOKS_NEW = "what there is to see here has changed since you answered"
        internal const val NOT_KEPT = "it can't be kept, this phone's storage is full"
    }
}
