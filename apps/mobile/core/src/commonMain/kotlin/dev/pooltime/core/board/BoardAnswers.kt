package dev.pooltime.core.board

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftKeys
import dev.pooltime.core.drafts.DraftStore
import dev.pooltime.core.outbox.After
import dev.pooltime.core.outbox.BoardRef
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.FOLLOW_GRACE_MS
import dev.pooltime.core.sessions.isQuiet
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
import kotlin.time.TimeSource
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

    /** It did not go: what the session said had another answer already, so there is nothing left to answer. */
    AnsweredFirst,
}

/** An answer to a question of a board: [to] is all it answers, which every step checks against the newest board. */
@Serializable
data class BoardAnswer(
    val to: BoardRef,
    val step: AnswerStep = AnswerStep.Holding,
    /** Unix ms [step] began; while it is held, when it goes. */
    val at: Long = 0,
    /** Why it did not go, or when it will. */
    val why: String? = null,
    /** A try before may have arrived. */
    val maybe: Boolean = false,
    /** Rows of the conversation that are an earlier try of it. */
    val rows: Set<String> = emptySet(),
    /**
     * While it is held: what it takes the place of (itself, when it goes again), which undoing brings
     * back. While it waits here ([rest]), and for one to a session's text until it is known to be there:
     * another answer that may have arrived already. What becomes of this one says nothing of that.
     */
    val before: BoardAnswer? = null,
    /** Unix ms since when the session is known to have it. */
    val had: Long? = null,
    /** The session was seen quiet since it had it, so it has read it. */
    val read: Boolean = false,
    /** [AnswerStep.Waiting] here for the other questions of its dialog: nothing of it is in the outbox yet. */
    val rest: Boolean = false,
    /** Unix ms it was first sent, when that may have arrived and it goes again. */
    val tried: Long? = null,
) {
    /** It goes to the session that asked, not to the board's. */
    val straight: Boolean get() = to.straight

    val question: String get() = to.question

    /** What the screen calls it. */
    val label: String get() = to.option ?: to.words.orEmpty()

    /** This and those before it that may have arrived too, the last one first. */
    val chain: Sequence<BoardAnswer> get() = generateSequence(this) { it.before }

    /** One before it, which may have arrived, said the same: then nobody can say that this wasn't sent. */
    val saidBefore: Boolean get() = chain.drop(1).any { it.to.answer != to.answer && it.mayBeThere && it.says(to) }

    fun says(o: BoardRef): Boolean = to.option == o.option && to.words == o.words

    /** Given and not known to have failed: the question needs nothing from its owner now. */
    val underWay: Boolean get() = step != AnswerStep.Unsure && step != AnswerStep.Failed

    /** The owner may have it sent again: the session is not known to have it. What an asker took is over: its dialog, or its message, takes one answer. */
    val mayGoAgain: Boolean get() = !underWay || (step == AnswerStep.NotSeen && !straight)

    /** The session has it, or may. */
    val mayBeThere: Boolean get() = maybe || step == AnswerStep.Sent || step == AnswerStep.AtMachine || step == AnswerStep.NotSeen || step == AnswerStep.Unsure
}

/** Words typed for a question, and what that is known by under any number ([Board.waitOf], [dialog]), where the board said: they stand in no other's field. */
@Serializable
data class Typed(val question: String, val asked: String, val at: Long? = null, val words: String, val dialog: String? = null) {
    /** [on]: what [q] is known by now. */
    fun isFor(q: BoardQuestion, on: String?) = q.text == asked && ((dialog != null && dialog == on) || (q.id == question && q.at == at))
}

/** Words typed for a question that is no longer asked: kept until their owner says what to do with them. */
@Serializable
data class Unsent(val question: String, val asked: String, val words: String)

/** Why an answer was not sent: its question went, or is another now, or takes other answers now; the app was closed first, or it couldn't be kept; the one before it may be there, and it could only go another way; or the session it was for went on before it left. */
@Serializable
enum class Dropped { Gone, Changed, Options, Closed, NotKept, Before, WentOn }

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
    /** Answers that the session that asked took, to questions no longer on this board: on none they are asked again. */
    val took: List<BoardAnswer> = emptyList(),
) {
    /** The answer to [q] of [board]. */
    fun of(board: Board, q: BoardQuestion): BoardAnswer? = answers.firstOrNull { board.same(it.to, q) }

    /** The answer to the question that [ref] answers. */
    fun of(ref: BoardRef): BoardAnswer? = answers.firstOrNull { it.to.sameQuestion(ref) }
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
 * An answer to a question of another session's open dialog goes straight to that session ([aim]),
 * whatever the board's own session does: the machine there holds it against what was shown. A dialog
 * takes one answer to all its questions, so each waits here until they all have one ([gather]).
 *
 * What another session asked in its text is answered with its owner's next message there, and only
 * with one that they saw finished, under all that the session said last ([finish]). It is for that
 * message of the session alone: once that isn't its last any more, nothing goes.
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
    private val last: LastSaid,
    private val clock: () -> Long = ::nowMs,
    /** Counts ms, whatever the wall clock does. */
    private val ticks: () -> Long = TimeSource.Monotonic.markNow().let { { it.elapsedNow().inWholeMilliseconds } },
) {
    private val json = Json { ignoreUnknownKeys = true }
    private val states = HashMap<String, MutableStateFlow<SessionAnswers>>()
    private val timers = HashMap<String, Job>()

    /** Since when ([ticks]) a board's session is seen quiet in one go. */
    private val quiet = HashMap<String, Long>()

    /** For each board, when to look again whether its session was quiet for long enough ([BoardAnswer.read]). */
    private val looks = HashMap<String, Job>()

    /** For each board and dialog that answers wait for here, since when ([ticks]) its session can't be reached though the fleet is known. */
    private val strays = HashMap<String, Long>()

    /** For each question of a session that took an answer to its text: which reading of what it said last tells whether it is that one ([LastSaid.ask]). */
    private val asked = HashMap<String, Int>()

    init {
        sender.connect(mayGo = ::mayGo, onShown = ::shown)
        reader.needed = { sender.waiting().mapTo(HashSet()) { it.board } + states.filterValues { s -> s.value.holding != null || s.value.answers.any { it.rest } }.keys }
        reader.onRead = { key ->
            settle(key)
            sender.recheck()
        }
        last.onRead = { states.keys.toList().forEach(::settle) }
        scope.launch {
            // What waits here, and what no board asks again, counts before its screen opens.
            for (key in drafts.keys()) {
                val board = key.substringAfter(DraftKeys.board(""), "").ifEmpty { continue }
                if (saved(board)?.let { s -> s.took.isNotEmpty() || s.answers.any { it.straight } } == true) state(board)
                // Also of a board that never comes back.
                if (board in states) change(board) { s -> s.copy(took = s.took.filter(::recent)) }
            }
            sender.changes.collect {
                // What one says when it is done is another thing, whatever its row looks like then.
                for (id in last.sessions) if (sender.session(id)?.let(::busy) == true) last.stale(id)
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
        val given = states[ref.board]?.value?.of(ref)
        if (given != null && (given.to.answer != ref.answer || given.step == AnswerStep.Holding)) return false
        // It may be there: it is sent until that is known, whatever became of its question.
        if (ref.after != null && !sender.unsent(ref.answer)) return true
        // Its own dialog or message is what counts, not whether someone keeps the board: only a list that no longer asks it stops it.
        if (ref.straight) return reader.known(ref.board)?.asks(ref) != false
        return reader.current(ref.board)?.asks(ref) == true
    }

    /** What a session said last was read ([said]). */
    val heard: StateFlow<Int> get() = last.changes

    fun of(board: String): StateFlow<SessionAnswers> {
        if (board !in states) settle(board)
        return state(board).asStateFlow()
    }

    private fun state(board: String): MutableStateFlow<SessionAnswers> = states.getOrPut(board) { MutableStateFlow(load(board)) }

    private fun saved(board: String): SessionAnswers? =
        drafts.load(DraftKeys.board(board)).text.ifBlank { null }?.let { text -> runCatching { json.decodeFromString(SessionAnswers.serializer(), text) }.getOrNull() }

    private fun load(board: String): SessionAnswers {
        val saved = saved(board) ?: return SessionAnswers()
        // The app was stopped in between. One still held was never sent, unless it had just left.
        val notices = saved.notices.toMutableList()
        return saved.copy(
            answers = saved.answers.map { a ->
                val before = a.before
                when {
                    a.step != AnswerStep.Holding -> a
                    before?.to?.answer == a.to.answer -> before!!
                    sender.where(a.to.answer) != null -> a.copy(step = AnswerStep.Sending, before = null)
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
        val said = when (why) {
            Dropped.Closed -> CLOSED_FIRST
            Dropped.WentOn -> sender.goneOn(nameOf(a.to).orEmpty())
            else -> NOT_KEPT
        }
        val before = a.before?.let(::located)
        val failed = a.copy(step = AnswerStep.Failed, at = clock(), why = said, maybe = false, before = null, rest = false)
        val same = before != null && before.chain.any { it.to.answer == a.to.answer }
        if (a.maybe && !same) return failed.copy(step = AnswerStep.Unsure, maybe = true, before = before)
        if (before == null) return failed
        if (!before.mayBeThere) {
            // They had put another one in its place: it must not go later.
            if (!same) sender.takeBack(before.to.answer)
            return failed
        }
        if (same) return if (before.step == AnswerStep.Unsure) before.copy(why = said) else before
        if (!a.saidBefore) notices += BoardNotice(a.question, a.to.asked, a.label, a.to.words != null, why)
        return before
    }

    /** Where [a] is by now. */
    private fun located(a: BoardAnswer): BoardAnswer {
        // One that waits here has no message, unless the app was stopped just as it went.
        if (a.step == AnswerStep.Holding || (a.rest && sender.where(a.to.answer) == null)) return a
        val kept = sender.where(a.to.answer)
        val w = kept ?: when (a.step) {
            AnswerStep.Sending -> AnswerSender.Where(AnswerStep.Unsure)
            AnswerStep.Waiting -> AnswerSender.Where(AnswerStep.Failed, TAKEN_BACK)
            // The conversation shows it ([shown]), or its owner deleted its bubble there.
            else -> return a
        }
        val has = w.step == AnswerStep.Sent || w.step == AnswerStep.AtMachine || w.step == AnswerStep.NotSeen
        // Once it is there, those before it surely aren't.
        val before = a.before?.takeIf { a.to.after != null && !has }
        // What answers a text may turn out not to have arrived after all.
        val maybe = !has && (w.maybe || (a.maybe && !(a.to.after != null && kept != null)) || (w.step == AnswerStep.AnsweredFirst && a.saidBefore))
        // Not sent now, but perhaps before.
        val step = if (w.step == AnswerStep.Failed && maybe) AnswerStep.Unsure else w.step
        val had = if (step == AnswerStep.Sent) a.had ?: clock() else a.had.takeIf { step == AnswerStep.NotSeen }
        val at = if (had != null && step == AnswerStep.Sent) had else if (step == a.step) a.at else clock()
        return if (step == a.step && w.why == a.why && maybe == a.maybe && had == a.had && before == a.before && !a.rest) a
        else a.copy(rest = false, before = before, step = step, why = w.why, maybe = maybe, at = at, had = had, read = a.read && had != null)
    }

    /** Since when ([ticks]) the session of [board] is seen quiet; null while it isn't, or can't be seen. */
    private fun quietSince(board: String): Long? {
        if (reader.live(board)?.let(::isQuiet) != true) quiet.remove(board) else quiet.getOrPut(board, ticks)
        return quiet[board]
    }

    /** In how many ms the session, quiet since [quiet], has read [a] (0: now); null while nothing says that it will have. */
    private fun readIn(a: BoardAnswer, quiet: Long?): Long? =
        if (quiet == null || a.straight || a.had == null || a.step != AnswerStep.Sent || a.read) null
        else maxOf(quiet + QUIET_MS - ticks(), a.had + QUIET_MS - clock(), 0)

    /**
     * In how many ms the owner is asked again though they gave [a] (0: now), if all stays as it is;
     * null when it takes more than time. What the session has read and its newest board still asks a
     * while later is open, whatever the session does by then.
     */
    fun asksAgainIn(board: String, a: BoardAnswer): Long? {
        // The session that asked took it: whatever the board says, it is answered.
        val had = a.had?.takeIf { !a.straight && a.read && a.step == AnswerStep.Sent } ?: return null
        if (reader.current(board)?.open(a.question)?.let(a.to::sameAs) != true) return null
        return maxOf(had + ASKED_STILL_MS - clock(), 0)
    }

    fun asksAgain(board: String, a: BoardAnswer): Boolean = asksAgainIn(board, a) == 0L

    /** The conversation shows answer [ref] as [row]: the session has it, whatever was known before. */
    private fun shown(ref: BoardRef, row: String) {
        val a = state(ref.board).value.of(ref) ?: return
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

    private fun SessionAnswers.with(a: BoardAnswer) = copy(answers = answers.filter { !it.to.sameQuestion(a.to) && it.to.answer != a.to.answer && it.to.answer != a.before?.to?.answer } + a)

    /** The answer given to [q], as the newest board known has it. */
    private fun given(board: String, q: BoardQuestion): BoardAnswer? = reader.known(board)?.let { given(board, it, q) }

    /**
     * The answer given to [q] of [on]. Also one that may have reached the session that asks, for as long
     * as nobody knows: whatever the board made of its question since, it isn't to be answered another way.
     */
    fun given(board: String, on: Board, q: BoardQuestion): BoardAnswer? =
        state(board).value.let { s -> s.of(on, q) ?: s.answers.firstOrNull { afloat(it) && mayBeOf(board, on, q, it.to) } }

    /** It was sent to what a session asked in its text, and nobody knows whether it arrived. */
    private fun afloat(a: BoardAnswer): Boolean = a.to.after != null && a.step != AnswerStep.Sent && a.step != AnswerStep.AtMachine && a.step != AnswerStep.NotSeen && a.step != AnswerStep.AnsweredFirst && (a.maybe || !unsent(a))

    /** [a] surely hasn't left this device. */
    private fun unsent(a: BoardAnswer): Boolean = !a.maybe && (a.step == AnswerStep.Holding || a.rest || a.step == AnswerStep.Failed || sender.unsent(a.to.answer))

    /**
     * Whether [q] is what [ref] answers under other words: it has its place on the board, or its session
     * said nothing after the message that [ref] is for. In doubt it isn't, and can be answered.
     */
    private fun mayBeOf(board: String, on: Board, q: BoardQuestion, ref: BoardRef): Boolean {
        // A dialog is another wait, where an answer can go into that.
        if (on.dialogOf(q) != null) return inPlaceOf(ref, q) && dialogOf(board, q) == null
        if (inPlaceOf(ref, q)) return true
        val s = q.from?.session?.ifBlank { null }?.let(sender::session)?.takeIf(sender::there) ?: return false
        if (ref.asker?.let(sender::session)?.sessionId != s.sessionId || on.texts.none { it == s.sessionId || it in s.otherIds }) return false
        // Read once since [q] is here, and whenever its row says that it did something.
        saidSince(board, q, s)
        last.look(s)
        return last.reading(s.sessionId) || last.of(s.sessionId)?.last?.id == ref.after?.id
    }

    /** [q] has the number of what [ref] answers and was asked at the same time: it is that question, however it reads now. */
    private fun inPlaceOf(ref: BoardRef, q: BoardQuestion): Boolean = q.id == ref.question && q.at != null && q.at == ref.at

    /** What [s], which asks [q], said last, as it was read since that question is here: what was read before may be older. Null until then. */
    private fun saidSince(board: String, q: BoardQuestion, s: FleetSession): LastSaid.Read? =
        if (!sender.there(s)) null else last.since(s.sessionId, asked.getOrPut("$board ${q.id}@${q.at}:${q.text}") { last.ask(s) })

    /** Those of [on] whose question isn't there any more, though they may have arrived: their owner sees them until that is known. */
    fun adrift(board: String, on: Board): List<BoardAnswer> {
        val with = on.questions.filter { it.open }.mapNotNullTo(HashSet()) { given(board, on, it)?.to?.answer }
        return state(board).value.answers.filter { afloat(it) && it.to.answer !in with }
    }

    /** Its owner has seen that nobody can say whether answer [id] arrived. The words of it that are still typed go with it: nobody can call them unsent. */
    fun forget(board: String, id: String) {
        sender.takeBack(id)
        change(board) { s ->
            val a = s.answers.firstOrNull { it.to.answer == id } ?: return@change s
            s.copy(answers = s.answers - a, typed = s.typed.filterNot { t -> a.chain.any { t.asked == it.to.asked && t.words.trim() == it.to.words } })
        }
        // What waited for it may go.
        sender.recheck()
    }

    /** What the fleet calls the session that [ref] goes straight to, whatever the board says; null for one it doesn't go to. */
    private fun nameOf(ref: BoardRef): String? = ref.asker?.takeIf { ref.straight }?.let { id -> sender.session(id)?.let(::listedAs) ?: ref.askerName?.ifBlank { null } ?: sender.shortId(id) }

    private fun listedAs(s: FleetSession): String = s.name.ifBlank { sender.shortId(s.sessionId) }

    /** What the screen calls the session that asks [q], or that [a] goes to: the fleet's name for it. Null where only the board has one. */
    fun nameOf(q: BoardQuestion?, a: BoardAnswer?): String? =
        if (a?.straight == true) nameOf(a.to) ?: "the session" else q?.from?.session?.ifBlank { null }?.let(sender::session)?.let(::listedAs)

    /** The words typed for [q], as they are now. */
    fun words(board: String, q: BoardQuestion): String = state(board).value.typed.firstOrNull { it.isFor(q, reader.known(board)?.waitOf(q)) }?.words.orEmpty()

    /** Written a moment later, as every draft is. */
    fun type(board: String, q: BoardQuestion, words: String) {
        val s = state(board)
        val dialog = reader.known(board)?.waitOf(q)
        s.value = s.value.copy(typed = s.value.typed.filterNot { it.isFor(q, dialog) } + listOfNotNull(Typed(q.id, q.text, q.at, words, dialog).takeIf { words.isNotEmpty() }))
        store(board, s.value)
    }

    /** Pick [option] of [q]; the one held before goes at once. False when it wasn't taken, as with [say] and [again]. */
    fun pick(board: String, q: BoardQuestion, option: BoardOption): Boolean =
        give(board, q, aim(BoardRef(board, newId(), q.id, q.text, q.at, q.look, option = option.label, send = q.reply(option)), q))

    /** Answer [q] with [words], which also stay in its field until the session has them. */
    fun say(board: String, q: BoardQuestion, words: String): Boolean {
        if (words.isBlank()) return false
        type(board, q, words)
        return give(board, q, aim(BoardRef(board, newId(), q.id, q.text, q.at, q.look, words = words.trim(), send = q.reply(words)), q))
    }

    /**
     * The session that waits with [q] in its text, where an answer can go to it from here: one of the
     * board's own profile, of which this is the only open question, and that asks in no other way.
     */
    private fun asker(board: String, q: BoardQuestion): FleetSession? = inText(board, q)?.takeUnless(::busy)

    /** That session, whatever it does now. */
    private fun inText(board: String, q: BoardQuestion): FleetSession? {
        val newest = reader.known(board) ?: return null
        val id = q.from?.session?.ifBlank { null } ?: return null
        val s = reader.session(board)?.let { sender.inText(it, id) } ?: return null
        fun its(x: String?) = x == s.sessionId || x in s.otherIds
        val named = newest.texts.any(::its) && newest.covers.none { its(it.session) }
        return s.takeIf { q.open && named && newest.questions.count { it.open && its(it.from?.session) } == 1 && sender.there(s) }
    }

    /** [s] does not wait with what it said last: it works, or stands at a dialog or a permission. */
    private fun busy(s: FleetSession): Boolean = runningTurn(s) || s.dialogHook != null || s.dialog != null || s.dialogs || s.promptHooks.isNotEmpty()

    /** What the session said last that asks [q] in its text, where an answer can go to just that. */
    fun said(board: String, q: BoardQuestion): SaidLast? {
        val s = asker(board, q) ?: return null
        val read = last.of(s.sessionId) ?: return null
        return read.last?.let { m -> read.line?.let { SaidLast(q.from!!.session, m.id, m.text, it) } }
    }

    /** That isn't known yet, and is in a moment. */
    fun reading(board: String, q: BoardQuestion): Boolean = asker(board, q)?.let { last.reading(it.sessionId) } == true

    /** [q] is shown: read what its session said last, where it asks in its text. [now]: also when nothing says that it changed. False when it doesn't. */
    fun look(board: String, q: BoardQuestion, now: Boolean = false): Boolean {
        val s = inText(board, q) ?: return false
        if (busy(s)) return false
        last.look(s, now && !last.reading(s.sessionId))
        return true
    }

    /** The finished message that answers [q] with [option] or [words], for its owner to see before they [send] it; null when that answer goes no such way. */
    fun finish(board: String, q: BoardQuestion, option: BoardOption?, words: String?): Finished? {
        val said = said(board, q) ?: return null
        if (if (option != null) !picksFrom(said, q, option) else !sayable(words.orEmpty())) return null
        val ref = BoardRef(board, newId(), q.id, q.text, q.at, q.look, option = option?.label, words = words?.trim().takeIf { option == null }, send = "", asker = said.asker, after = After(said.id, said.line), seen = true, askerName = sender.session(said.asker)?.name)
        return Finished(ref.under(q), said.text)
    }

    /** Give the answer that its owner saw [finished], as it was then. */
    fun send(board: String, finished: Finished): Boolean {
        val ref = finished.answer
        // The number it has on the board by now; what goes is the same.
        val q = reader.known(board)?.find(ref) ?: return false
        return give(board, q, ref.under(q))
    }

    /** The session that [ref] is for has gone on since it said what that answers. */
    fun gone(ref: BoardRef): Boolean {
        val after = ref.after ?: return false
        val s = ref.asker?.let(sender::session)?.takeIf(sender::there) ?: return false
        return busy(s) || last.of(s.sessionId)?.let { it.last?.id != after.id } == true
    }

    /** What is held for a session that has gone on doesn't go. */
    private fun stopGone(board: String) {
        val a = state(board).value.holding?.takeIf { it.to.after != null } ?: return
        a.to.asker?.let(sender::session)?.takeIf { sender.there(it) && !busy(it) }?.let { last.look(it) }
        if (!gone(a.to)) return
        timers.remove(board)?.cancel()
        val notices = state(board).value.notices.toMutableList()
        val left = notSent(a, Dropped.WentOn, notices)
        change(board) { s -> s.without(a).with(left).copy(notices = notices.distinct()) }
    }

    /** Whether an answer to [q] goes straight to the session that asks, also while the board's own is away. */
    fun straight(board: String, q: BoardQuestion): Boolean = dialogOf(board, q) != null

    /** The dialog that an answer to [q] can go into from here. */
    private fun dialogOf(board: String, q: BoardQuestion): String? {
        val newest = reader.known(board) ?: return null
        val dialog = newest.dialogOf(q) ?: return null
        val asker = q.from?.session ?: return null
        val all = newest.questionsOf(dialog)
        // One answered elsewhere is with the board's session, and so are the others then. What says more than it shows goes there too.
        if (all.any { !it.plain || (it.id != q.id && elsewhere(board, it)) || it.kept }) return null
        return dialog.takeIf { reader.session(board)?.let { sender.straight(it, asker) } != null }
    }

    /** The answer to [q] is with the board's session, or on its way there: its dialog can't get all its answers from here. */
    private fun elsewhere(board: String, q: BoardQuestion): Boolean =
        q.kept || reader.known(board)?.let { state(board).value.of(it, q) }?.let { !it.straight && it.underWay && it.step != AnswerStep.Holding } == true

    /** [ref] with where the answer goes: straight into the dialog that asks [q], where it can, as [q] stands now. */
    private fun aim(ref: BoardRef, q: BoardQuestion): BoardRef {
        val dialog = dialogOf(ref.board, q)
        // It may be there already: no other way, or it would arrive twice.
        val before = given(ref.board, q)?.let(::located)?.takeIf { it.to.dialog != null && it.mayBeThere }?.to
        return when {
            dialog != null -> ref.copy(dialog = dialog, asker = q.from?.session, shown = q.shown, through = false, after = null, seen = false, askerName = q.from?.session?.let(sender::session)?.name)
            before != null -> ref.copy(dialog = before.dialog, asker = before.asker, shown = q.shown, after = null, askerName = before.askerName)
            // Into its text it goes only as its owner saw it finished ([send]).
            else -> ref.copy(dialog = null, asker = null, shown = null, after = null)
        }
    }

    private fun newId() = Uuid.random().toString()

    private fun give(board: String, q: BoardQuestion, ref: BoardRef): Boolean {
        val now = given(board, q)?.let(::located)
        // A second tap, or an answer on its way: not another one.
        if (now != null && now.underWay && !asksAgain(board, now)) return false
        // The same for the same message is that very answer: its machine knows it by its id. Where the message
        // isn't known that is so only while the question reads as it did.
        now?.chain?.firstOrNull { it.to.after != null && it.mayBeThere && it.says(ref) && (if (ref.straight) it.to.after.id == ref.after?.id else it.to.asked == ref.asked) }?.let {
            return hold(board, it.copy(to = it.to.under(q), why = null, maybe = true, rest = false, before = now))
        }
        if (now?.to?.after != null && now.mayBeThere && !ref.straight) {
            // What may be there already doesn't go another way.
            change(board) { it.copy(notices = (it.notices + BoardNotice(ref.question, ref.asked, ref.option ?: ref.words.orEmpty(), ref.words != null, Dropped.Before)).distinct()) }
            return false
        }
        return hold(board, BoardAnswer(ref, before = now))
    }

    /** Send again the answer to [q], as its owner reads that now: one that failed, or that the session does not seem to have. */
    fun again(board: String, q: BoardQuestion): Boolean {
        val a = given(board, q)?.let(::located)?.takeIf { it.mayGoAgain } ?: return false
        // The very message that may have arrived: its owner saw it finished, and its machine knows it. To what
        // the board asks by now in the same place it is no answer.
        val to = if (a.to.after == null || !a.mayBeThere) aim(a.to.under(q), q) else if (a.to.asked == q.text) a.to.under(q) else a.to
        // Another way it is another answer: what is known of one, or kept of it to send, says nothing of the other.
        if (a.to.wait != to.wait) return hold(board, BoardAnswer(to.copy(answer = newId()), rows = a.rows, before = a))
        return hold(board, a.copy(to = to, why = null, maybe = a.maybe || a.step != AnswerStep.Failed, before = a))
    }

    /** False when it can't be kept. */
    private fun hold(board: String, a: BoardAnswer): Boolean {
        sendNow(board)
        val held = a.copy(step = AnswerStep.Holding, at = clock() + HOLD_MS)
        // Not kept it would be gone with the app: better said now than found out later.
        if (!put(board, held)) {
            notKept(board, held)
            return false
        }
        timers[board] = scope.launch {
            delay(HOLD_MS)
            state(board).value.holding?.let { post(board, it) }
        }
        gather(board)
        reader.look()
        return true
    }

    private fun notKept(board: String, a: BoardAnswer) {
        val notices = state(board).value.notices.toMutableList()
        val left = notSent(a, Dropped.NotKept, notices)
        change(board) { s -> s.without(a).with(left).copy(notices = notices.distinct()) }
    }

    private fun SessionAnswers.without(a: BoardAnswer) = copy(answers = answers.filter { it.to.answer != a.to.answer })

    /** Take back the answer that is still held: nothing is sent, and what it took the place of is back. Its question's id. */
    fun undo(board: String): String? {
        val a = state(board).value.holding ?: return null
        timers.remove(board)?.cancel()
        change(board) { s -> s.without(a).let { rest -> a.before?.let { rest.with(located(it)) } ?: rest } }
        gather(board)
        // What is back may go again ([mayGo]).
        sender.recheck()
        return reader.known(board)?.find(a.to)?.id ?: a.question
    }

    /** Take back the answer to question [id] that waits here for the others of its dialog; false when it doesn't (any more). */
    fun takeBack(board: String, id: String): Boolean {
        val a = reader.known(board)?.open(id)?.let { given(board, it) }?.takeIf { it.rest } ?: return false
        change(board) { s -> s.without(a).let { rest -> unsure(a)?.let { rest.with(it) } ?: rest } }
        gather(board)
        return true
    }

    /** What may have arrived of [a], which waits here: itself (and those before it), or the answer it was to take the place of; null when nothing did. */
    private fun unsure(a: BoardAnswer): BoardAnswer? = if (a.maybe) a.copy(step = AnswerStep.Unsure, at = clock(), why = null, rest = false) else a.before

    /** What goes for [a] may be there already. For one to a session's text that is only this very message: its machine tells it from the one before. */
    private fun tried(a: BoardAnswer): Boolean = if (a.to.after != null) a.maybe else unsure(a) != null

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
        if (a.straight) {
            // An earlier try of it, or what it takes the place of.
            // Its machine looks for the same message, as old as it is: that goes out of the outbox here.
            val before = a.before?.let(::located)?.let { b -> b.copy(tried = sender.firstTry(b.to.answer)?.takeIf { b.mayBeThere } ?: b.tried) }
            val tried = before?.chain?.firstOrNull { it.to.answer == a.to.answer && it.mayBeThere }?.tried
            before?.let { release(board, it.to.answer) }
            // Going again itself, it still stands in the place of the one before.
            val earlier = before.without(a.to.answer)
            put(board, a.copy(tried = tried, step = AnswerStep.Waiting, rest = true, at = clock(), why = null, before = earlier?.takeIf { it.straight && it.mayBeThere }))
            settle(board)
            reader.look()
            return
        }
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

    /** The answers before one, less [id]. */
    private fun BoardAnswer?.without(id: String): BoardAnswer? = this?.let { if (it.to.answer == id) it.before.without(id) else it.copy(before = it.before.without(id)) }

    /** Take answer [id] out of the outbox: what went with it waits here again. */
    private fun release(board: String, id: String) {
        val others = sender.together(id).mapTo(HashSet()) { it.answer } - id
        if (sender.takeBack(id) && others.isNotEmpty()) change(board) { s -> s.copy(answers = s.answers.map { if (it.to.answer in others) it.copy(step = AnswerStep.Waiting, rest = true, why = null, maybe = it.mayBeThere) else it }) }
    }

    /**
     * Send what waits here for the other questions of its dialog once they are all answered, as one;
     * else say what it waits for. When one of them was answered elsewhere, or their session doesn't
     * take it from here (any more), each goes through the board's session.
     */
    private fun gather(board: String) {
        for (a in state(board).value.answers) if (sender.turnedAway(a.to.answer)) through(board, sender.together(a.to.answer), refused = true)
        val waits = state(board).value.answers.filter { it.rest }
        strays.keys.removeAll { key -> key.startsWith("$board ") && waits.none { key == "$board ${it.to.wait}" } }
        if (waits.isEmpty()) return
        val newest = reader.known(board) ?: return
        for ((dialog, its) in waits.groupBy { it.to.wait.orEmpty() }) {
            // A message has one question, and one answer.
            val inText = its.first().to.after != null
            val all = if (inText) listOfNotNull(newest.find(its.first().to)) else newest.questionsOf(dialog)
            // [settle] says what becomes of it; what may be there goes to its session all the same.
            if (its.any { a -> newest.find(a.to) == null && !afloat(a) }) continue
            val asker = its.first().to.asker?.let { reader.session(board)?.let { s -> if (inText) sender.inText(s, it) else sender.straight(s, it) } }
            val now = state(board).value
            val missing = all.filter { q -> its.none { newest.same(it.to, q) } }
            // The board names no dialog for it any more, or several.
            val lost = !inText && its.any { a -> all.none { newest.same(a.to, it) } }
            when {
                lost || missing.any { elsewhere(board, it) } || strayed(board, dialog, asker == null) -> {
                    // What may be there already doesn't go another way.
                    val (maybe, not) = its.partition { unsure(it) != null }
                    val untold = maybe.filter { !it.maybe && !it.saidBefore }.map { BoardNotice(it.question, it.to.asked, it.label, it.to.words != null, Dropped.Before) }
                    change(board) { s -> s.copy(answers = s.answers.map { if (it in maybe) unsure(it)!! else it }, notices = (s.notices + untold).distinct()) }
                    through(board, not.map { it.to }, refused = false)
                }
                missing.isNotEmpty() || asker == null -> {
                    val left = missing.count { q -> now.of(newest, q)?.step != AnswerStep.Holding }
                    val why = if (missing.isEmpty()) (if (sender.fresh()) "once its session is back" else "once this phone is connected again") else if (left > 1) "once you've answered its other $left questions" else if (left == 1) "once you've answered its other question" else "with your other answer"
                    change(board) { s -> s.copy(answers = s.answers.map { if (it in its) it.copy(why = why) else it }) }
                }
                else -> {
                    val order = if (inText) its else all.mapNotNull { q -> its.firstOrNull { newest.same(it.to, q) } }
                    try {
                        sender.sendStraight(asker, order.map { it.to }, order.any(::tried), order.firstNotNullOfOrNull { it.tried })
                    } catch (e: Exception) {
                        order.forEach { notKept(board, it.copy(rest = false)) }
                        continue
                    }
                    change(board) { s -> s.copy(answers = s.answers.map { if (it in order) it.copy(step = AnswerStep.Sending, rest = false, why = null, at = clock(), maybe = tried(it), before = it.before.takeIf { inText }) else it }) }
                }
            }
        }
    }

    /**
     * Whether the session of [dialog] can't be reached for so long now that it won't come back: one
     * that moves or gets another id is missing from the fleet's list for a moment.
     */
    private fun strayed(board: String, dialog: String, away: Boolean): Boolean {
        val key = "$board $dialog"
        if (!away || !sender.fresh()) return false.also { strays.remove(key) }
        val since = strays[key]
        if (since != null) return ticks() - since >= FOLLOW_GRACE_MS
        val now = ticks()
        strays[key] = now
        scope.launch {
            do delay(maxOf(FOLLOW_GRACE_MS - (ticks() - now), 1)) while (ticks() - now < FOLLOW_GRACE_MS)
            settle(board)
        }
        return false
    }

    /** Send [refs] through the board's session after all: each is a message of its own there. */
    private fun through(board: String, refs: List<BoardRef>, refused: Boolean) {
        refs.firstOrNull()?.let { sender.takeBack(it.answer) }
        val session = reader.session(board)
        val newest = reader.known(board)
        for (ref in refs) {
            val a = state(board).value.of(ref)?.takeIf { it.to.answer == ref.answer } ?: continue
            // The board's session knows the question by the number it has there now.
            val now = newest?.find(ref)?.let { ref.under(it) } ?: ref
            // Another id: nobody takes what is known of the first for this one.
            val to = now.copy(answer = newId(), dialog = null, asker = null, shown = null, after = null, through = refused)
            val out = a.copy(to = to, step = AnswerStep.Sending, at = clock(), why = null, maybe = false, rest = false, before = null)
            if (session == null) {
                change(board) { it.without(a).with(out.copy(step = AnswerStep.Failed, why = "the session is gone")) }
                continue
            }
            // Known as this before it is sent, so that nothing takes it for an answer that was replaced.
            change(board) { it.without(a).with(out) }
            try {
                sender.send(session, to, a.rows)
            } catch (e: Exception) {
                notKept(board, out)
            }
        }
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
        stopGone(board)
        compare(board)
        gather(board)
    }

    private fun compare(board: String) {
        val quiet = quietSince(board)
        change(board) { it.copy(answers = it.answers.map(::located).map { a -> if (readIn(a, quiet) == 0L) a.copy(read = true) else a }) }
        lookLater(board, quiet)
        // One that surely didn't go leaves the one before it as it was: that may still be there.
        for (a in state(board).value.answers) if (a.to.after != null && a.step == AnswerStep.Failed && !a.maybe && a.before != null) {
            val notices = state(board).value.notices.toMutableList()
            val why = if (sender.wentOn(a.to.answer)) Dropped.WentOn else Dropped.Before
            val left = notSent(a, why, notices)
            if (left.to.answer != a.to.answer) sender.takeBack(a.to.answer)
            change(board) { s -> s.without(a).with(left).copy(notices = notices.distinct()) }
        }
        reader.known(board)?.let { adopt(board, it) }
        val newest = reader.current(board) ?: return
        val gone = reader.withdrawn(board)
        for (a in state(board).value.answers) {
            // One of several changed: the others wait here again, and it is judged by itself.
            if (newest.asks(a.to) == false && sender.unsent(a.to.answer) && sender.together(a.to.answer).size > 1) {
                release(board, a.to.answer)
                change(board) { s -> s.copy(answers = s.answers.map { if (it.to.answer == a.to.answer) it.copy(step = AnswerStep.Waiting, rest = true) else it }) }
            }
        }
        val now = state(board).value
        val left = mutableListOf<BoardAnswer>()
        val taken = mutableListOf<BoardRef>()
        val took = now.took.toMutableList()
        val notices = now.notices.toMutableList()
        /** What [a] was to take the place of may have arrived, whatever becomes of [a]. */
        fun back(a: BoardAnswer) {
            a.before?.takeIf { it.to.answer != a.to.answer && it.to.after != null && it.mayBeThere }?.let { left += it }
        }
        for (a in now.answers) {
            // Whatever the board does to its question: until it is known what became of it, or for as long as anyone may still ask.
            if (afloat(a) && (a.step != AnswerStep.Unsure || recent(a))) {
                left += a
                continue
            }
            if (a.step == AnswerStep.AnsweredFirst && newest.asks(a.to) == false) {
                // Answered, but not with this: words typed for it are still unsent, unless they may be that answer.
                took += a
                taken += a.chain.filter { it.maybe }.map { it.to }
                sender.takeBack(a.to.answer)
                continue
            }
            val q = newest.find(a.to)
            if (newest.asks(a.to).let { it == true || (it == null) }) {
                left += a
                continue
            }
            // Going again, it is still what it was before.
            val was = a.before?.takeIf { a.step == AnswerStep.Holding && it.to.answer == a.to.answer } ?: a
            val unsent = unsent(was)
            val same = q != null && newest.same(a.to, q)
            if ((same || gone) && !unsent) {
                // Without a board nothing says that it was taken: the question may be back with it.
                left += was
            } else if (unsent && q != null && a.to.fits(q)) {
                // Only what there is to see has changed: they see that first, with what they chose.
                sender.takeBack(a.to.answer)
                a.before?.takeIf { it.to.answer != a.to.answer }?.let { sender.takeBack(it.to.answer) }
                val there = a.before?.takeIf { it.straight && it.mayBeThere }
                if (there != null) notices += BoardNotice(a.question, a.to.asked, a.label, a.to.words != null, Dropped.Options)
                left += if (there != null) there else if (was.step == AnswerStep.Failed) was else a.copy(step = AnswerStep.Failed, at = clock(), why = LOOKS_NEW, before = null, rest = false)
            } else if (unsent && gone && sender.waiting(a.to.answer)) {
                // Its chat has it, and is all there is left to say it.
                sender.over(a.to.answer)
                back(a)
            } else if (unsent) {
                // Nobody waits for it any more: it must not go later.
                sender.takeBack(a.to.answer)
                notices += noticeOf(a.to, newest)
                back(a)
            } else {
                taken += a.to
                if (a.asTaken) took += a.copy(before = null)
            }
            if (a.step == AnswerStep.Holding) timers.remove(board)?.cancel()
        }
        val unsent = now.unsent.toMutableList()
        val typed = now.typed.filter { t ->
            val q = newest.open(t.question)
            val asked = newest.questions.any { it.open && t.isFor(it, newest.waitOf(it)) }
            // Without a board there is no list to keep them in: they stay as they are.
            if (gone || asked || (q == null && newest.mayHide(t.question))) return@filter true
            // Nor is what may have arrived.
            if (left.any { a -> a.chain.any { afloat(it) && it.to.asked == t.asked && it.to.words == t.words.trim() } }) return@filter true
            // What the session has isn't unsent.
            val arrived = taken.any { it.asked == t.asked && it.words == t.words.trim() && (t.dialog != null || (it.question == t.question && it.at == t.at)) }
            if (!arrived && t.words.isNotBlank()) {
                unsent += Unsent(t.question, t.asked, t.words.trim())
                // Another question stands there now, with an empty field.
                if (q != null && notices.none { it.question == t.question && it.asked == t.asked }) notices += BoardNotice(t.question, t.asked, t.words.trim(), words = true, Dropped.Changed)
            }
            false
        }
        // One this screen has let go of (on its way when its question went, or sent again from the chat) stays there, and doesn't go.
        for (ref in sender.waiting()) if (ref.board == board) {
            val given = left.firstOrNull { it.to.sameQuestion(ref) }
            if (newest.asks(ref) == false && !(ref.after != null && !sender.unsent(ref.answer))) {
                if (!gone && sender.unsent(ref.answer)) notices += noticeOf(ref, newest)
                sender.over(ref.answer)
            } else if (given != null && given.to.answer != ref.answer && given.step != AnswerStep.Holding) {
                // They gave another answer since.
                sender.over(ref.answer)
            }
        }
        change(board) { SessionAnswers(left, typed, unsent.distinct(), notices.distinct(), took.distinctBy { it.to.answer }.filter(::recent)) }
    }

    private fun recent(a: BoardAnswer) = clock() - a.at < TOOK_MS

    /** The session that asked has it: its question is answered for good, whichever board shows it, and as what. */
    private val BoardAnswer.asTaken: Boolean get() = straight && (had != null || step == AnswerStep.AtMachine || step == AnswerStep.AnsweredFirst)

    /** This answer to [q] as the board has that now: its number, what there is to see, and the reply that says it there. */
    private fun BoardRef.under(q: BoardQuestion) =
        copy(question = q.id, asked = q.text, at = q.at, look = q.look, send = if (seen) "${q.id}: ${option ?: words.orEmpty()}" else if (option == null) q.reply(words.orEmpty()) else q.options.firstOrNull { it.label == option }?.let(q::reply) ?: send)

    /** What [newest] asks though the session that asks has its answer from here, given on this board or another. */
    private fun adopt(board: String, newest: Board) {
        val taken = states.values.flatMap { s -> s.value.answers.map(::located) + s.value.took }.filter { it.asTaken }
        for (q in newest.questions) {
            val dialog = newest.dialogOf(q)
            if (!q.open || given(board, q)?.underWay == true) continue
            val a = (if (dialog != null) taken.firstOrNull { it.to.dialog == dialog && it.to.shown == q.shown } else {
                // Known by the session and its message, whatever words the board has for it now.
                val s = inText(board, q) ?: continue
                val its = taken.filter { it.to.after != null && it.to.asker?.let(sender::session)?.sessionId == s.sessionId }
                if (its.isEmpty()) continue
                // While that is the last it said, or as the very question that was asked then. In doubt it is asked: twice is better than never.
                (its.firstOrNull { inPlaceOf(it.to, q) && it.to.asked == q.text } ?: saidSince(board, q, s)?.last?.let { m -> its.firstOrNull { it.to.after?.id == m.id } })?.let { it.copy(to = it.to.copy(asker = q.from?.session)) }
            }) ?: continue
            put(board, a.copy(to = a.to.under(q).copy(board = board), before = null))
        }
    }

    private fun lookLater(board: String, quiet: Long?) {
        looks.remove(board)?.cancel()
        val wait = state(board).value.answers.mapNotNull { readIn(it, quiet) }.minOrNull() ?: return
        looks[board] = scope.launch {
            delay(wait)
            settle(board)
        }
    }

    private fun noticeOf(ref: BoardRef, newest: Board): BoardNotice {
        val q = newest.find(ref) ?: newest.open(ref.question)
        return BoardNotice(ref.question, ref.asked, ref.option ?: ref.words.orEmpty(), ref.words != null, if (q == null) Dropped.Gone else if (newest.same(ref, q)) Dropped.Options else Dropped.Changed)
    }

    /** Forget everything given (what is kept of it goes with the drafts); nothing held is sent. */
    fun clearAll() {
        (timers.values + looks.values).forEach { it.cancel() }
        timers.clear()
        looks.clear()
        last.clear()
        asked.clear()
        strays.clear()
        states.clear()
    }

    companion object {
        /** So long after a session took an answer a board may still come up with its question. */
        const val TOOK_MS = 7 * 24 * 3_600_000L

        /** How long an answer can be taken back, as a dismissed flag and an answer in the terminal. */
        const val HOLD_MS = 5_000L

        /** The session has an answer at least this long before its owner is asked again. */
        const val ASKED_STILL_MS = 5 * 60_000L

        /**
         * And was seen quiet for this long: longer than the gap between two turns, and than its newest
         * list takes to come in, but short, as its owner may look at the app for seconds only.
         */
        const val QUIET_MS = 15_000L

        /** After this long without a newer list that says it was read, the screen offers the chat. */
        const val SLOW_MS = 2 * 60_000L

        internal const val CLOSED_FIRST = "the app was closed first"
        internal const val TAKEN_BACK = "it was taken back in the chat"
        internal const val LOOKS_NEW = "what there is to see here has changed since you answered"
        internal const val NOT_KEPT = "it can't be kept, this phone's storage is full"
    }
}
