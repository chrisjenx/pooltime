package dev.pooltime.core.outbox

import app.cash.sqldelight.db.SqlDriver
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.net.ApiError
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.FOLLOW_GRACE_MS
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.sessions.processAlive
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.Json
import kotlin.time.TimeSource
import kotlin.uuid.ExperimentalUuidApi
import kotlin.uuid.Uuid

/**
 * The messages on their way to sessions, in SQLite: each is written before it is first sent and
 * goes only once its session's conversation shows it ([arrived]) or the owner deletes it, so it
 * outlives the screen, a lost connection and the app being killed.
 *
 * A session's messages go one at a time, in order; one that failed goes again by itself, with a
 * backoff that a restored connection cuts short. After a try that may have arrived, only a server
 * and machine that deliver a message once ([Capability.REPLY_ONCE]) are sent it again; otherwise
 * it is [OutState.Unsure] and the owner decides.
 *
 * Nothing goes on what was known of a session before: only while the fleet's stream is live, and an
 * answer only while its own question or plan is known to be open ([stillAsked]).
 *
 * One thread owns it: [scope]'s, which its callers are on too (the main thread, as
 * [dev.pooltime.core.drafts.DraftStore]'s).
 */
@OptIn(ExperimentalUuidApi::class)
class Outbox(
    driver: SqlDriver,
    /** The fleet as last seen, and how the connection to it stands. */
    private val fleet: StateFlow<SessionsState>,
    private val scope: CoroutineScope,
    private val clock: () -> Long = ::nowMs,
    private val newId: () -> String = { Uuid.random().toString() },
    /** Counts ms for waits, whatever the wall clock does. */
    private val ticks: () -> Long = clock,
    /** Sends a message with its images; how long ago (ms) it was first tried, when it was. */
    private val send: suspend (OutMessage, List<PastedImage>, Long?) -> CommandOutcome,
) {
    private val db = PooltimeDb(driver)
    private val q = db.outboxQueries
    private val json = Json { ignoreUnknownKeys = true }

    private val _messages = MutableStateFlow(load())

    /** Every message kept, oldest first. */
    val messages: StateFlow<List<OutMessage>> = _messages.asStateFlow()

    private val senders = HashMap<String, Job>()

    /** Those deleted here whose rows the disk didn't let go of yet. */
    private val unerased = HashSet<String>()
    private val wake = HashMap<String, Channel<Unit>>()

    /** When each may go again (ms); at once when it isn't here. */
    private val due = HashMap<String, Long>()

    /** What its owner pressed for a message, until it is tried: [answer] it, or just send, for the question seen [on]. */
    private class Press(val answer: Boolean, val on: List<String?>)
    private val pressed = HashMap<String, Press>()

    /** What each refused message was refused at: once that changes, it is tried at once. */
    private val refusedAt = HashMap<String, List<String?>>()

    /** The question or plan each session's conversation shows open now, where its screen follows it. */
    private val open = HashMap<String, String>()

    /** Since when a session has been missing from the live list. */
    private val missing = HashMap<String, Long>()
    private var link: Link = Link.Idle

    /** Told of a message the conversation shows, and as which row, before it goes ([arrived]). */
    var onShown: (message: OutMessage, row: String) -> Unit = { _, _ -> }

    /** Whether the newest board is known to ask what a message answers there ([OutMessage.board]). Until something can tell, none goes. */
    var mayAnswer: (OutMessage) -> Boolean = { false }

    /** Message [m] waits until its board is known to ask for it. */
    fun held(m: OutMessage): Boolean = m.board != null && !mayAnswer(m)

    /** What [mayAnswer] says may have changed. */
    fun recheck() = kickAll(false)

    init {
        scope.launch {
            fleet.collect { s ->
                val back = s.link == Link.Live && link != Link.Live
                link = s.link
                unerased.removeAll { erase(it) }
                if (back) due.clear()
                s.snapshot?.let(::follow)
                keptBack()
                if (link == Link.Live && !s.cached) s.snapshot?.let {
                    deliver(it)
                    forget(it)
                }
                kickAll(back)
            }
        }
    }

    private fun load(): List<OutMessage> = q.messages().executeAsList().mapNotNull { row ->
        // One this build can't read stays where it is, for one that can.
        val m = runCatching { json.decodeFromString(OutMessage.serializer(), row.message) }.getOrNull() ?: return@mapNotNull null
        // The app went away while it was being sent.
        if (m.state == OutState.Sending) m.copy(state = OutState.Waiting, maybe = true) else m
    }

    /**
     * Keep [message] with its [images] and send it. It is on the disk when this returns; when it
     * can't be written this throws, and nothing was taken from the caller.
     */
    fun add(message: OutMessage, images: List<PastedImage> = emptyList()): OutMessage {
        val m = message.copy(images = images.size)
        store(m, images)
        _messages.value += m
        keptBack()
        kick(m.session)
        return find(m.id) ?: m
    }

    /** A new message's id. */
    fun id(): String = newId()

    fun imagesOf(id: String): List<PastedImage> = q.images(id).executeAsList().map { PastedImage(it.id.toInt(), it.ext, it.data_) }

    /**
     * Send message [id] again because the owner says so. One that may have arrived keeps its id
     * where that makes sure it is delivered once; any other is a new message, for words that are not
     * yet in the conversation ([known], and [after] its last row). It stays the answer to question
     * [open] when that is still the one it was for. [board]: what it answers on a board, as its owner
     * reads that now.
     *
     * An answer to what its owner was shown ([OutMessage.checked]) stays that, whoever sends it again and
     * from where: as words, or alone, it would tell its session something else.
     */
    fun again(id: String, known: Set<String> = emptySet(), after: String? = null, open: String? = null, board: BoardRef? = null) {
        val m = find(id)?.let { if (board == null || it.checked) it else it.copy(board = board) } ?: return
        if (m.state == OutState.Sending) return
        due.remove(id)
        // Not known (its machine is away): it waits under its own id until it is.
        if (m.state == OutState.Waiting || (m.state == OutState.Unsure && once(m) != false)) {
            save(m.copy(state = OutState.Waiting, why = null))
            kick(m.session)
            return
        }
        val images = imagesOf(id)
        val now = OutMessage(newId(), m.session, m.job, m.name, m.text, createdAt = clock(), known = m.known + known, after = after ?: m.after, board = m.board)
        val fresh = if (m.checked) m.copy(
            id = now.id, createdAt = now.createdAt, known = now.known, after = now.after, state = OutState.Waiting, tries = 0, maybe = mayBeThere(m), firstTry = m.firstTry.takeIf { mayBeThere(m) },
            takenAt = null, why = null, note = null, ended = null, goneAt = null,
        )
        // Otherwise not an answer any more, but words for the session.
        else if (m.card != null && m.card == open) now.copy(card = m.card, plan = m.plan, dialog = m.dialog, answers = m.answers, also = m.also, shown = m.shown) else now
        add(fresh, images)
        delete(id)
    }

    /** Forget message [id]: the owner took it back, or its session's conversation shows it. */
    fun delete(id: String) {
        // Tried again later when the disk doesn't take it.
        if (!erase(id)) unerased += id
        due.remove(id)
        pressed.remove(id)
        refusedAt.remove(id)
        _messages.value = _messages.value.filterNot { it.id == id }
    }

    private fun erase(id: String): Boolean = runCatching {
        db.transaction {
            q.deleteImages(id)
            q.deleteMessage(id)
        }
    }.isSuccess

    /**
     * Take message [id] back from here, with its images: null once it is on its way or with the
     * session. [taken]: also one the session took.
     */
    fun takeBack(id: String, taken: Boolean = false): Kept? {
        val m = find(id)?.takeIf { it.state != OutState.Sending && (taken || it.state != OutState.Taken) } ?: return null
        val out = Kept(m, imagesOf(id))
        delete(id)
        return out
    }

    /** Put back what [takeBack] took, as it was. */
    fun putBack(kept: Kept) {
        if (find(kept.message.id) != null) return
        if (unerased.remove(kept.message.id)) erase(kept.message.id)
        store(kept.message, kept.images)
        _messages.value = (_messages.value + kept.message).sortedBy { it.createdAt }
        kick(kept.message.session)
    }

    /** A message taken out of the outbox, whole. */
    class Kept(val message: OutMessage, val images: List<PastedImage>)

    private fun store(m: OutMessage, images: List<PastedImage>) = db.transaction {
        q.saveMessage(m.id, m.session, m.createdAt, json.encodeToString(OutMessage.serializer(), m))
        for (i in images) q.saveImage(m.id, i.id.toLong(), i.ext, i.data)
    }

    /** The conversation of [session] shows these messages, each as the row it is mapped to. */
    fun arrived(session: String, rows: Map<String, String>) {
        if (rows.isEmpty()) return
        for ((id, row) in rows) {
            find(id)?.let { onShown(it, row) }
            delete(id)
        }
        // The rows are theirs: no other message of the same words is one of them.
        val taken = rows.values.toSet()
        for (m in _messages.value) if (m.session == session && !m.known.containsAll(taken)) save(m.copy(known = m.known + taken))
    }

    /** These rows said the same as message [id] before the session could have it: none is it. */
    fun notThese(id: String, rows: Set<String>) {
        val m = find(id)?.takeUnless(::mayBeThere) ?: return
        if (!m.known.containsAll(rows)) save(m.copy(known = m.known + rows))
    }

    /** [session]'s conversation, followed live, shows question or plan [card] open (none when null). */
    fun shows(session: String, card: String?) {
        if (open[session] == card) return
        if (card == null) open.remove(session) else open[session] = card
        kick(session)
    }

    /**
     * The question or plan [m] answers was answered by someone else, or the session went on without
     * it. A plan doesn't say whose answer it was, nor does a board: nothing can tell then of one that
     * may have arrived.
     */
    fun over(m: OutMessage) {
        val at = find(m.id)?.takeIf { it.state != OutState.Sending } ?: return
        val unsure = (at.plan || at.board != null) && mayBeThere(at)
        val next = if (unsure) at.copy(state = OutState.Unsure, why = "the session has gone on since") else at.copy(state = OutState.Refused, why = OVER)
        if (next != at) save(next)
    }

    /** Whether the conversation, read since, still lacks message [id] though it should have it: the session list says so too. */
    fun unseen(id: String, yes: Boolean) {
        val m = find(id)?.takeIf { it.state == OutState.Taken && (it.why == UNSEEN) != yes } ?: return
        save(m.copy(why = if (yes) UNSEEN else null))
    }

    /** Leaving the fleet forgets everything meant for it. */
    fun clearAll() {
        senders.values.forEach { it.cancel() }
        senders.clear()
        due.clear()
        pressed.clear()
        refusedAt.clear()
        open.clear()
        db.transaction {
            q.deleteAllImages()
            q.deleteAllMessages()
        }
        _messages.value = emptyList()
    }

    private fun find(id: String): OutMessage? = _messages.value.firstOrNull { it.id == id }

    private fun update(id: String, change: (OutMessage) -> OutMessage) {
        find(id)?.let { save(change(it)) }
    }

    /** False when it couldn't be written (a full disk); it is known here all the same. */
    private fun save(m: OutMessage): Boolean {
        _messages.value = _messages.value.map { if (it.id == m.id) m else it }
        return runCatching { q.updateMessage(m.session, json.encodeToString(OutMessage.serializer(), m), m.id) }.isSuccess
    }

    /** A session whose id changed keeps its messages. */
    private fun follow(snap: Snapshot) {
        for (m in _messages.value) {
            // It was only away.
            if (m.state == OutState.Refused && m.why == GONE && snap.sessions.any { it.sessionId == m.session }) save(m.copy(state = OutState.Waiting, why = null))
            if (m.job.isEmpty() || snap.sessions.any { it.sessionId == m.session } || offlineMark(snap, m.session) != null) continue
            val now = snap.sessions.filter { it.jobId == m.job }.singleOrNull() ?: continue
            save(m.copy(session = now.sessionId))
        }
    }

    /** A session that ran since its machine kept a message has it: that is the first it gets when it starts. */
    private fun deliver(snap: Snapshot) {
        for (m in _messages.value) {
            if (m.state != OutState.Taken || m.note == null) continue
            val s = snap.sessions.firstOrNull { it.sessionId == m.session } ?: continue
            // What the list shows of the reply itself says nothing.
            if (s.unsettled) continue
            if (processAlive(s) || (s.state == SessionState.Done && s.finishedAt != m.ended)) save(m.copy(note = null))
        }
    }

    /** One a session took goes some time after that session did: nobody can look it up there any more. */
    private fun forget(snap: Snapshot) {
        for (m in _messages.value) {
            if (m.state != OutState.Taken) continue
            val gone = snap.sessions.none { it.sessionId == m.session } && offlineMark(snap, m.session) == null
            when {
                !gone -> if (m.goneAt != null) save(m.copy(goneAt = null))
                m.goneAt == null -> save(m.copy(goneAt = clock()))
                clock() - m.goneAt >= FORGET_MS -> delete(m.id)
            }
        }
    }

    /**
     * Whether something here is being sent, or goes by itself in a moment: not what waits for a
     * machine that is away or for a question of its session.
     */
    fun going(): Boolean = _messages.value.any { m ->
        when (m.state) {
            OutState.Sending -> true
            OutState.Waiting -> offlineMark(fleet.value.snapshot, m.session) == null && fleet.value.link !is Link.Failed &&
                (m.card != null || (!m.refused && session(m.session)?.let { waitsForQuestion(m, it) } != true))
            else -> false
        }
    }

    /** What waits for a machine that is away, or for this phone's connection, was written without knowing what its session asks by now. */
    private fun keptBack() {
        val cut = link is Link.Reconnecting || link is Link.Failed
        for (m in _messages.value) {
            if (m.state == OutState.Waiting && m.card == null && !m.checked && !m.waited && (cut || offlineMark(fleet.value.snapshot, m.session) != null)) save(m.copy(waited = true))
        }
    }

    private fun kickAll(wakeUp: Boolean) {
        for (s in _messages.value.filter { it.state == OutState.Waiting }.mapTo(LinkedHashSet()) { it.session }) {
            if (wakeUp) wake[s]?.trySend(Unit)
            kick(s)
        }
    }

    private fun kick(session: String) {
        if (senders[session]?.isActive == true) {
            wake[session]?.trySend(Unit)
            return
        }
        val woken = wake.getOrPut(session) { Channel(Channel.CONFLATED) }
        senders[session] = scope.launch {
            while (true) {
                val waiting = _messages.value.filter { it.session == session && it.state == OutState.Waiting }
                if (waiting.isEmpty() || !mayGo(session)) break // Until the sessions' state changes.
                val s = session(session) ?: break
                // What the conversation shows is newer than the session's state.
                val late = waiting.firstOrNull { it.shown.isEmpty() && it.card != open[session] && !(it.maybe && machineChecks(it)) && answerTooLate(it, s) }
                if (late != null) {
                    over(late)
                    continue
                }
                // Not to a server or a machine that would send it as a message.
                val refused = waiting.firstOrNull { it.checked && !it.maybe && takes(it) == false }
                if (refused != null) {
                    save(refused.copy(state = OutState.Refused, why = NOT_AS_SHOWN))
                    continue
                }
                var marked = false
                for (w in waiting) {
                    if (w.card == null && !w.checked && !w.waited && heldByQuestion(w, s, clock())) {
                        save(w.copy(waited = true))
                        marked = true
                    }
                    if (pressed[w.id]?.let { it.on != asking(s) } == true) pressed.remove(w.id)
                    if (refusedAt[w.id]?.let { it != asking(s) } == true) {
                        refusedAt.remove(w.id)
                        due.remove(w.id)
                    }
                }
                if (marked) continue
                // An answer goes before what waits for its question.
                val ready = waiting.filter { goes(it, s) }
                var m = ready.firstOrNull { it.id in pressed } ?: ready.firstOrNull() ?: break
                if (m.refused && (due[m.id] ?: 0) > ticks()) m = ready.firstOrNull { it.card != null } ?: m
                val wait = (due[m.id] ?: 0) - ticks()
                if (wait > 0) {
                    withTimeoutOrNull(wait) { woken.receive() }
                    continue
                }
                attempt(m)
            }
        }
    }

    private fun goes(m: OutMessage, s: FleetSession): Boolean = when {
        m.checked -> (m.maybe || takes(m) == true) && !held(m)
        m.card != null -> stillAsked(m, s)
        // "Send now" only where it still can say that it answers nothing.
        else -> !held(m) && (pressed[m.id]?.let { it.answer || canGuard(m) } == true || (m.refused && canGuard(m)) || !waitsForQuestion(m, s))
    }

    /** Whether plain message [m] stays here for [s]'s question until its owner says otherwise. */
    fun waitsForQuestion(m: OutMessage, s: FleetSession): Boolean = waitsForQuestion(m, s, canGuard(m), open[m.session], clock())

    /**
     * Whether the next try of [m] can go as no answer. Nor can what stands behind one that can't: it would go ahead of it.
     */
    fun canGuard(m: OutMessage): Boolean = guards(m.session) && !m.repeatsBare && _messages.value.takeWhile { it.id != m.id }
        .none { it.session == m.session && it.state == OutState.Waiting && it.card == null && !it.checked && it.repeatsBare && !held(it) }

    /** Whether a message to [session] can say that it answers nothing: else it is dropped, and the message could answer. */
    fun guards(session: String): Boolean = once(session) == true

    /** What tells one open question of [s] from another. */
    private fun asking(s: FleetSession): List<String?> = listOf(s.dialogHook, s.dialog, s.needs, s.question?.toolUseId)

    /**
     * The owner's press under a waiting message: send message [id] now, and those kept back above it, in order.
     * [answer]: the first as the answer to the question there is; else none answers anything, and the machine refuses
     * them while it is open. Good for one try, and for the question that was on screen.
     */
    fun press(id: String, answer: Boolean) {
        val to = find(id)?.takeIf { it.state == OutState.Waiting && it.card == null } ?: return
        if (!fresh() || offlineMark(fleet.value.snapshot, to.session) != null) return
        // One on its way goes first, whatever became of it.
        if (_messages.value.any { it.session == to.session && it.state == OutState.Sending }) return
        val s = session(to.session) ?: return
        val all = _messages.value.filter { it.session == to.session && it.state == OutState.Waiting && it.card == null && !it.checked && !held(it) }
        val run = all.take(all.indexOfFirst { it.id == id } + 1).filter { it.waited || it.refused || heldByQuestion(it, s, clock()) }
        run.forEachIndexed { i, m ->
            due.remove(m.id)
            if (!answer || i == 0) pressed[m.id] = Press(answer, asking(s))
        }
        kick(to.session)
    }

    private fun session(id: String): FleetSession? = fleet.value.snapshot?.sessions?.firstOrNull { it.sessionId == id }

    /**
     * Whether the question or plan [m] answers is surely the one open now: its machine or its
     * conversation says so, or the machine refuses the answer to any other.
     */
    private fun stillAsked(m: OutMessage, s: FleetSession): Boolean =
        m.card == s.dialogHook || m.card == open[m.session] || machineChecks(m)

    /** The machine takes [m] only for its own question, and only once. */
    private fun machineChecks(m: OutMessage): Boolean = m.dialog != null && once(m.session) == true

    /** Whether the server and the session's machine deliver a message once, however often it is sent; null when that isn't known now. */
    private fun once(session: String): Boolean? {
        val snap = fleet.value.snapshot ?: return null
        val machine = (snap.sessions + snap.offlineSessions).firstOrNull { it.sessionId == session }?.machine ?: return null
        val on = snap.machines.firstOrNull { it.name == machine } ?: return null
        return Capability.REPLY_ONCE in snap.serverCapabilities && Capability.REPLY_ONCE in on.capabilities
    }

    /** Whether [m], which is [OutMessage.checked], goes to just what its owner saw or nowhere, and once; null when that isn't known now. */
    private fun takes(m: OutMessage): Boolean? = fleet.value.snapshot?.let { snap ->
        (snap.sessions + snap.offlineSessions).firstOrNull { it.sessionId == m.session }?.let { if (m.follows != null) takesAfter(snap, it) else takesShown(snap, it) }
    }

    private fun once(m: OutMessage): Boolean? = if (m.checked) takes(m) else once(m.session)

    private fun mayGo(session: String): Boolean {
        if (offlineMark(fleet.value.snapshot, session) != null || !fresh()) return false
        if (session(session) != null) {
            missing.remove(session)
            return true
        }
        // Gone, unless it shows up again in a moment (under a new id, or on another machine).
        val since = missing.getOrPut(session) { ticks() }
        val left = FOLLOW_GRACE_MS - (ticks() - since)
        if (left > 0) {
            scope.launch {
                delay(left)
                kick(session)
            }
        } else {
            missing.remove(session)
            for (w in _messages.value) if (w.session == session && w.state == OutState.Waiting) save(w.copy(state = OutState.Refused, why = GONE))
        }
        return false
    }

    /** What is known of the sessions is the server's, and current. */
    private fun fresh(): Boolean = fleet.value.let { it.link == Link.Live && !it.cached }

    private suspend fun attempt(m: OutMessage) {
        val answering = pressed.remove(m.id)?.answer == true
        if (m.maybe) when (once(m)) {
            true -> {}
            false -> {
                save(m.copy(state = OutState.Unsure))
                return
            }
            null -> return later(m) { it }
        }
        val now = clock()
        // Until it is answered it may have arrived, also when the app is killed meanwhile.
        val s = session(m.session)
        val guard = !answering && m.card == null && !m.checked && canGuard(m) && (m.waited || m.refused || (s != null && heldByQuestion(m, s, now)))
        if (!save(m.copy(state = OutState.Sending, tries = m.tries + 1, firstTry = m.firstTry?.takeIf { m.maybe } ?: now, maybe = true, bare = !guard && m.card == null && !m.checked, answering = answering))) {
            // Sent now, a restart could send it again.
            return later(m.copy(tries = BACKOFF.size)) { m.copy(why = "this phone's storage is full") }
        }
        val ago = m.firstTry?.takeIf { m.maybe }?.let { maxOf(0, now - it) }
        try {
            // An older machine knows only questions by their id, and would refuse a plan's as over.
            val out = send(if (guard) m.copy(dialog = "") else if (m.plan && once(m.session) != true) m.copy(dialog = null) else m, imagesOf(m.id), ago)
            update(m.id) { it.copy(state = OutState.Taken, takenAt = clock(), why = null, note = out.result.error, ended = session(m.session)?.finishedAt, maybe = false) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            val why = reasonOf(e)
            // The rest of a pressed run doesn't go ahead of this one.
            for (w in _messages.value) if (w.session == m.session) pressed.remove(w.id)
            when (failureOf(e)) {
                Failure.NotSent -> later(m) { it.copy(state = OutState.Waiting, why = why, maybe = m.maybe, bare = m.bare, refused = false, waited = m.waited || (m.card == null && !m.checked)) }
                Failure.Maybe -> if (once(m) != false) later(m) { it.copy(state = OutState.Waiting, why = why, refused = false) } else update(m.id) { it.copy(state = OutState.Unsure, why = why) }
                Failure.Final -> update(m.id) { it.copy(state = OutState.Refused, why = why, maybe = m.maybe) }
                Failure.NotAsShown -> update(m.id) { it.copy(state = OutState.Refused, why = NOT_AS_SHOWN, maybe = false) }
                // Its machine looked for a message of its own first, so it isn't there; unless it gave up looking.
                // Only its guard: a question is open there, so it waits and tries again.
                Failure.Over, Failure.Answered -> if (guard && !(m.maybe && (ago ?: 0) >= GIVE_UP_MS)) {
                    session(m.session)?.let { refusedAt[m.id] = asking(it) }
                    // What was written behind it was written at that question too.
                    for (w in _messages.value) if (w.session == m.session && w.id != m.id && w.state == OutState.Waiting && w.card == null && !w.checked && !w.waited) save(w.copy(waited = true))
                    later(m) { it.copy(state = OutState.Waiting, why = null, maybe = m.maybe, waited = true, refused = true) }
                } else if (guard) update(m.id) { it.copy(state = OutState.Unsure, why = why) } else update(m.id) { it.copy(state = OutState.Refused, why = if (failureOf(e) == Failure.Answered && m.follows != null) ANSWERED else OVER, maybe = m.maybe && (m.follows == null || (ago ?: 0) >= GIVE_UP_MS)) }
            }
        }
    }

    private fun later(m: OutMessage, change: (OutMessage) -> OutMessage) {
        due[m.id] = ticks() + BACKOFF[minOf(m.tries, BACKOFF.lastIndex)]
        update(m.id, change)
    }

    /** Try message [id] now, not when its wait is over. */
    fun now(id: String) {
        val m = find(id)?.takeIf { it.state == OutState.Waiting } ?: return
        due.remove(id)
        kick(m.session)
    }

    companion object {
        /** [OutMessage.why] of a message whose session is no longer in the fleet. */
        const val GONE = "gone"

        /** [OutMessage.why] of a message the server didn't take because it doesn't know this device any more. */
        const val LOCKED = "locked"

        /** So long after the first try a refusal may only mean that nobody can find out any more (`proto::GIVE_UP_MS`). */
        private const val GIVE_UP_MS = 10 * 60_000L

        private const val FORGET_MS = 7 * 24 * 3_600_000L

        /** [OutMessage.why] of a message its session took and the conversation doesn't show. */
        const val UNSEEN = "unseen"

        /** [OutMessage.why] of an answer to a question that is over. */
        const val OVER = "over"

        /** [OutMessage.why] of an answer to what a session said last ([OutMessage.follows]), which had another one: nothing answers that any more. */
        const val ANSWERED = "answered_first"

        /** [OutMessage.why] of an answer the asking session didn't take from here: it surely isn't there. */
        const val NOT_AS_SHOWN = "not_as_shown"

        private val BACKOFF = longArrayOf(1_000, 3_000, 10_000, 30_000, 60_000)
    }
}

/** Whether an answer can go straight into a dialog of [s], held there against what its owner saw. */
fun takesShown(snap: Snapshot, s: FleetSession): Boolean =
    Capability.REPLY_AS_SHOWN in snap.serverCapabilities && snap.machines.any { it.name == s.machine && Capability.SHOWN_ANSWERS in it.capabilities }

/** Whether an answer to what [s] asked in its text can go there, held against the last thing it said. */
fun takesAfter(snap: Snapshot, s: FleetSession): Boolean =
    Capability.REPLY_AFTER in snap.serverCapabilities && snap.machines.any { it.name == s.machine && Capability.REPLY_AFTER in it.capabilities }

/** What the server or the machine said about a failed try; null when none of them said anything. */
private fun reasonOf(e: Exception): String? = when (e) {
    is ApiError.Unauthorized -> Outbox.LOCKED
    // "mini-1: could not send the reply": where is plain from the session.
    is ApiError.Server -> e.message?.let { if (e.status == 200) it.substringAfter(": ") else it }?.trim()?.trimEnd('.')
    is ApiError.Forbidden -> e.message
    else -> null
}

/** The outbox of the sessions in [repo]. */
fun Outbox(driver: SqlDriver, repo: SessionsRepository, scope: CoroutineScope, clock: () -> Long = ::nowMs): Outbox =
    Outbox(driver, repo.state, scope, clock, ticks = TimeSource.Monotonic.markNow().let { t -> { t.elapsedNow().inWholeMilliseconds } }) { m, images, ago ->
        repo.reply(m.session, m.text, images, m.id, ago, m.dialog, m.answers.ifEmpty { null }, m.shown.ifEmpty { null }, m.follows)
    }
