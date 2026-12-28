package dev.pooltime.core.outbox

import app.cash.sqldelight.db.SqlDriver
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.proto.Capability
import dev.pooltime.core.proto.CommandOutcome
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.FOLLOW_GRACE_MS
import dev.pooltime.core.sessions.offlineMark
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
    private val wake = HashMap<String, Channel<Unit>>()

    /** When each may go again (ms); at once when it isn't here. */
    private val due = HashMap<String, Long>()

    /** Since when a session has been missing from the live list. */
    private val missing = HashMap<String, Long>()
    private var link: Link = Link.Idle

    init {
        scope.launch {
            fleet.collect { s ->
                val back = s.link == Link.Live && link != Link.Live
                link = s.link
                if (back) due.clear()
                s.snapshot?.let(::follow)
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
        kick(m.session)
        return m
    }

    /** A new message's id. */
    fun id(): String = newId()

    fun imagesOf(id: String): List<PastedImage> = q.images(id).executeAsList().map { PastedImage(it.id.toInt(), it.ext, it.data_) }

    /**
     * Send message [id] again because the owner says so. One that may have arrived keeps its id
     * where that makes sure it is delivered once; any other is a new message, for words that are not
     * yet in the conversation ([known], and [after] its last row).
     */
    fun again(id: String, known: Set<String> = emptySet(), after: String? = null) {
        val m = find(id) ?: return
        if (m.state == OutState.Sending) return
        due.remove(id)
        if (m.state == OutState.Waiting || (m.state == OutState.Unsure && once(m.session))) {
            save(m.copy(state = OutState.Waiting, why = null))
            kick(m.session)
            return
        }
        val images = imagesOf(id)
        val fresh = OutMessage(
            newId(), m.session, m.job, m.name, m.text, createdAt = clock(),
            // Not an answer any more: its question may be over. Now it is words for the session.
            known = m.known + known, after = after ?: m.after,
        )
        add(fresh, images)
        delete(id)
    }

    /** Forget message [id]: the owner took it back, or its session's conversation shows it. */
    fun delete(id: String) {
        db.transaction {
            q.deleteImages(id)
            q.deleteMessage(id)
        }
        due.remove(id)
        _messages.value = _messages.value.filterNot { it.id == id }
    }

    /** Take message [id] back from here, with its images: null once it is on its way or with the session. */
    fun takeBack(id: String): Kept? {
        val m = find(id)?.takeIf { it.state != OutState.Sending } ?: return null
        val out = Kept(m, imagesOf(id))
        delete(id)
        return out
    }

    /** Put back what [takeBack] took, as it was. */
    fun putBack(kept: Kept) {
        if (find(kept.message.id) != null) return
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
        for (id in rows.keys) delete(id)
        // The rows are theirs: no other message of the same words is one of them.
        val taken = rows.values.toSet()
        for (m in _messages.value) if (m.session == session && !m.known.containsAll(taken)) save(m.copy(known = m.known + taken))
    }

    /** The question [m] answers was answered by someone else, or the session went on without it. */
    fun over(m: OutMessage) {
        if (find(m.id)?.state != OutState.Sending) update(m.id) { it.copy(state = OutState.Refused, why = OVER) }
    }

    /** Leaving the fleet forgets everything meant for it. */
    fun clearAll() {
        senders.values.forEach { it.cancel() }
        senders.clear()
        due.clear()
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

    private fun save(m: OutMessage) {
        q.updateMessage(m.session, json.encodeToString(OutMessage.serializer(), m), m.id)
        _messages.value = _messages.value.map { if (it.id == m.id) m else it }
    }

    /** A session whose id changed keeps its messages. */
    private fun follow(snap: Snapshot) {
        for (m in _messages.value) {
            if (m.job.isEmpty() || snap.sessions.any { it.sessionId == m.session } || offlineMark(snap, m.session) != null) continue
            val now = snap.sessions.filter { it.jobId == m.job }.singleOrNull() ?: continue
            save(m.copy(session = now.sessionId))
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
                // An answer goes before what waits for its question.
                val m = waiting.firstOrNull { !heldByQuestion(it, session(session)) } ?: break
                if (!mayGo(m)) break // Until the sessions' state changes.
                val wait = (due[m.id] ?: 0) - clock()
                if (wait > 0) {
                    withTimeoutOrNull(wait) { woken.receive() }
                    continue
                }
                attempt(m)
            }
        }
    }

    private fun session(id: String): FleetSession? = fleet.value.snapshot?.sessions?.firstOrNull { it.sessionId == id }

    /** Whether the server and the session's machine deliver a message once, however often it is sent. */
    private fun once(session: String): Boolean {
        val snap = fleet.value.snapshot ?: return false
        val machine = session(session)?.machine ?: return false
        return Capability.REPLY_ONCE in snap.serverCapabilities &&
            snap.machines.any { it.name == machine && Capability.REPLY_ONCE in it.capabilities }
    }

    private fun mayGo(m: OutMessage): Boolean {
        val s = fleet.value
        if (offlineMark(s.snapshot, m.session) != null) return false
        // The first try goes whatever is known of the connection; later ones while the app looks.
        if (s.link == Link.Idle) return m.tries == 0
        if (s.link != Link.Live || s.cached || session(m.session) != null) {
            missing.remove(m.session)
            return true
        }
        // Gone, unless it shows up again in a moment (under a new id, or on another machine).
        val since = missing.getOrPut(m.session) { clock() }
        val left = FOLLOW_GRACE_MS - (clock() - since)
        if (left > 0) {
            scope.launch {
                delay(left)
                kick(m.session)
            }
        } else {
            missing.remove(m.session)
            save(m.copy(state = OutState.Refused, why = GONE))
            kickAll(false)
        }
        return false
    }

    private suspend fun attempt(m: OutMessage) {
        if (m.maybe && !once(m.session)) {
            save(m.copy(state = OutState.Unsure))
            return
        }
        val now = clock()
        // Until it is answered it may have arrived, also when the app is killed meanwhile.
        save(m.copy(state = OutState.Sending, tries = m.tries + 1, firstTry = m.firstTry ?: now, maybe = true))
        try {
            val ago = m.firstTry?.takeIf { m.tries > 0 }?.let { maxOf(0, now - it) }
            val out = send(m, imagesOf(m.id), ago)
            update(m.id) { it.copy(state = OutState.Taken, takenAt = clock(), why = out.result.error, maybe = false) }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            val why = e.message
            when (failureOf(e)) {
                Failure.NotSent -> later(m) { it.copy(state = OutState.Waiting, why = why, maybe = m.maybe) }
                Failure.Maybe -> if (once(m.session)) later(m) { it.copy(state = OutState.Waiting, why = why) } else update(m.id) { it.copy(state = OutState.Unsure, why = why) }
                Failure.Final -> update(m.id) { it.copy(state = OutState.Refused, why = why) }
                Failure.Over -> update(m.id) { it.copy(state = OutState.Refused, why = OVER) }
            }
        }
    }

    private fun later(m: OutMessage, change: (OutMessage) -> OutMessage) {
        due[m.id] = clock() + BACKOFF[minOf(m.tries, BACKOFF.lastIndex)]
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

        /** [OutMessage.why] of an answer to a question that is over. */
        const val OVER = "over"

        private val BACKOFF = longArrayOf(1_000, 3_000, 10_000, 30_000, 60_000)
    }
}

/** The outbox of the sessions in [repo]. */
fun Outbox(driver: SqlDriver, repo: SessionsRepository, scope: CoroutineScope, clock: () -> Long = ::nowMs): Outbox =
    Outbox(driver, repo.state, scope, clock) { m, images, ago ->
        repo.reply(m.session, m.text, images, m.id, ago, m.dialog, m.answers.ifEmpty { null })
    }
