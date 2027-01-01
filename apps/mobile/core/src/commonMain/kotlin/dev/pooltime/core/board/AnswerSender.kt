package dev.pooltime.core.board

import dev.pooltime.core.outbox.BoardRef
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.Surroundings
import dev.pooltime.core.outbox.WaitsOn
import dev.pooltime.core.outbox.Why
import dev.pooltime.core.outbox.deliveryOf
import dev.pooltime.core.outbox.heldByQuestion
import dev.pooltime.core.outbox.takesAfter
import dev.pooltime.core.outbox.takesShown
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Snapshot
import dev.pooltime.core.repo.Link
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine

/**
 * How answers get to their sessions: the one place a board sends from. They go through the
 * [Outbox] as any message does, so none is lost on the way, and the session's chat shows them too.
 * Each message carries the answer it is ([BoardRef]), so it is found again by that whatever id it
 * goes under, and goes only while [mayGo] says that the newest board still asks for it.
 */
class AnswerSender(private val outbox: Outbox, private val fleet: StateFlow<SessionsState>, private val clock: () -> Long = ::nowMs) {
    /** Something about the messages may have changed. */
    val changes: Flow<Unit> = combine(outbox.messages, fleet) { _, _ -> }

    /** [mayGo]: whether an answer may go now. [onShown]: told of one the conversation shows, and as which row, before it leaves the outbox. */
    fun connect(mayGo: (BoardRef) -> Boolean, onShown: (BoardRef, String) -> Unit) {
        outbox.mayAnswer = { m -> m.refs.isNotEmpty() && m.refs.all(mayGo) }
        outbox.onShown = { m, row -> m.refs.forEach { onShown(it, row) } }
    }

    /** What [connect] says may have changed. */
    fun recheck() = outbox.recheck()

    /** Keep answer [ref] for [session] and send it; [known] rows of its conversation are not it. Throws when it can't be kept. */
    fun send(session: FleetSession, ref: BoardRef, known: Set<String>) {
        outbox.add(OutMessage(outbox.id(), session.sessionId, session.jobId, session.name, ref.send, createdAt = clock(), known = known, board = ref))
    }

    /**
     * The session [asker] as the fleet lists it, when an answer given on the board of [keeper] can go
     * straight into a dialog of it: another session of the same profile, on a machine and a server
     * that hold the answer against what was shown.
     */
    fun straight(keeper: FleetSession, asker: String): FleetSession? = beside(keeper, asker, ::takesShown)

    /** The same for an answer to what [asker] asked in its text. */
    fun inText(keeper: FleetSession, asker: String): FleetSession? = beside(keeper, asker, ::takesAfter)

    private fun beside(keeper: FleetSession, asker: String, takes: (Snapshot, FleetSession) -> Boolean): FleetSession? {
        val snap = fleet.value.snapshot ?: return null
        return find(asker, snap)?.takeIf { it.sessionId != keeper.sessionId && it.profile != null && it.profile == keeper.profile && takes(snap, it) }
    }

    /** Session [id], by any id it goes by, as the fleet lists it. */
    fun session(id: String): FleetSession? = fleet.value.snapshot?.let { find(id, it) }

    private fun find(id: String, snap: Snapshot): FleetSession? =
        (snap.sessions + snap.offlineSessions).let { all -> all.firstOrNull { it.sessionId == id } ?: all.firstOrNull { id in it.otherIds } }

    /** Whether [s] is there to be asked: its machine is not away, and what is known of it is current. */
    fun there(s: FleetSession): Boolean = fresh() && offlineMark(fleet.value.snapshot, s.sessionId) == null

    /** What is known of the fleet is the server's, and current. */
    fun fresh(): Boolean = fleet.value.let { it.link == Link.Live && !it.cached }

    /** Keep the answers [refs] to all the questions of one dialog of [asker], in its order, and send them there as one. [maybe]: an earlier try may have arrived, first sent at [tried]. Throws when they can't be kept. */
    fun sendStraight(asker: FleetSession, refs: List<BoardRef>, maybe: Boolean, tried: Long? = null) {
        val one = refs.first()
        val at = clock()
        fun said(r: BoardRef) = r.option ?: r.words.orEmpty()
        val after = one.after
        if (after != null) {
            // Its machine puts the same text together, so its conversation shows this message as any other.
            outbox.add(
                OutMessage(
                    // Given again it is the same message there: under another id it would be a second answer.
                    one.answer, asker.sessionId, asker.jobId, asker.name, messageOf(after, said(one)), createdAt = at, firstTry = (tried ?: at).takeIf { maybe }, maybe = maybe,
                    answers = listOf(DialogAnswer(after.line, listOfNotNull(one.option), one.words)), board = one, follows = after,
                ),
            )
            return
        }
        outbox.add(
            OutMessage(
                outbox.id(), asker.sessionId, asker.jobId, asker.name, refs.singleOrNull()?.let(::said) ?: refs.joinToString("\n") { "${it.asked} ${said(it)}" },
                createdAt = at, firstTry = at.takeIf { maybe }, maybe = maybe, card = one.dialog, dialog = one.dialog,
                answers = refs.map { DialogAnswer(it.asked, listOfNotNull(it.option), it.words) },
                board = one, also = refs.drop(1), shown = refs.mapNotNull { it.shown },
            ),
        )
    }

    /** The answers that go with [id], in one message; empty when it isn't kept. */
    fun together(id: String): List<BoardRef> = find(id)?.refs.orEmpty()

    /** The asking session surely has nothing of answer [id], and doesn't take it from here. */
    fun turnedAway(id: String): Boolean = find(id)?.let { it.state == OutState.Refused && it.why == Outbox.NOT_AS_SHOWN } == true

    /** The session went on before answer [id] came. */
    fun wentOn(id: String): Boolean = find(id)?.let { it.state == OutState.Refused && it.why == Outbox.OVER } == true

    /** Send answer [ref] again; false when no message of it is kept. Throws when it can't be kept. */
    fun again(ref: BoardRef, known: Set<String>): Boolean {
        // One for the session that asked stays one for it ([Outbox.again]).
        outbox.again((find(ref.answer)?.takeIf { !it.checked } ?: return false).id, known, board = ref)
        return true
    }

    /** Take answer [id] back; false when it is on its way, or not kept any more. */
    fun takeBack(id: String): Boolean = find(id)?.let { outbox.takeBack(it.id) } != null

    /** Whether answer [id] is kept and surely never left this device. */
    fun unsent(id: String): Boolean = find(id)?.let { !it.maybe && (it.state == OutState.Waiting || it.state == OutState.Refused) } == true

    /** When answer [id] was first sent, where that may have arrived (Unix ms). */
    fun firstTry(id: String): Long? = find(id)?.firstTry

    /** Whether answer [id] would go by itself. */
    fun waiting(id: String): Boolean = find(id)?.state == OutState.Waiting

    /** The answers that go by themselves once they may. */
    fun waiting(): List<BoardRef> = outbox.messages.value.flatMap { m -> if (m.state == OutState.Waiting) m.refs else emptyList() }

    /** Answer [id] must not go any more; what stays of it in the chat says so. */
    fun over(id: String) {
        find(id)?.let(outbox::over)
    }

    /** How far an answer is. [maybe]: a try before may have arrived, whatever became of the last one. */
    data class Where(val step: AnswerStep, val why: String? = null, val maybe: Boolean = false)

    /** Where answer [id] is, and why when it waits or failed; null when it is no longer kept. */
    fun where(id: String): Where? {
        val m = find(id) ?: return null
        val s = fleet.value
        // Nothing has left yet.
        if (m.state == OutState.Waiting && s.link == Link.Connecting) return Where(AnswerStep.Waiting, "once this phone is connected", m.maybe)
        val session = s.snapshot?.sessions?.firstOrNull { it.sessionId == m.session }
        val now = clock()
        val first = outbox.messages.value.firstOrNull {
            it.session == m.session && (it.state == OutState.Sending || (it.state == OutState.Waiting && !outbox.held(it) && (it.card != null || session?.let { s -> heldByQuestion(it, s, now) } != true)))
        }
        val at = Surroundings(session, offlineMark(s.snapshot, m.session), s.link, question = false, open = null, reaches = false, now = now, first = first?.id, held = outbox.held(m))
        return when (val d = deliveryOf(m, at)) {
            Delivery.Sending -> Where(AnswerStep.Sending)
            is Delivery.Waiting -> Where(AnswerStep.Waiting, maybe = d.maybe, why = when (val on = d.on) {
                WaitsOn.Connection -> "once this phone is connected again"
                is WaitsOn.Machine -> "once ${on.name} is back"
                is WaitsOn.Question -> "once its own question is answered"
                WaitsOn.Board -> "once its newest list is read"
                WaitsOn.Turn -> "after your message before it"
                is WaitsOn.Access -> "once this phone has access again"
                // Only what answers a question of its own waits for its conversation.
                WaitsOn.Conversation, is WaitsOn.Another -> "with the next try"
            })
            is Delivery.Refused -> if (m.why == Outbox.ANSWERED) Where(AnswerStep.AnsweredFirst, maybe = m.maybe) else when (val why = d.why) {
                Why.Gone -> "the session is gone"
                Why.QuestionOver, Why.NotAsked -> if (m.follows != null) goneOn(m.name.ifBlank { shortId(m.session) }) else "it moved on"
                is Why.Said -> why.text
            }.let { Where(AnswerStep.Failed, it, maybe = m.maybe) }
            is Delivery.Unsure -> Where(AnswerStep.Unsure, maybe = true)
            // Only its chat, read since, can say that it isn't there.
            is Delivery.Held, Delivery.NotSeen, Delivery.Ended -> when {
                m.why == Outbox.UNSEEN -> Where(AnswerStep.NotSeen)
                m.note != null -> Where(AnswerStep.AtMachine, m.note.trim().trimEnd('.'))
                else -> Where(AnswerStep.Sent)
            }
        }
    }

    /** What the session list shows for session [id] without a name. */
    fun shortId(id: String): String = id.take(8)

    /** Why an answer to what session [name] said last didn't go: that isn't the last any more. */
    fun goneOn(name: String): String = "${name.ifBlank { "the session" }} has gone on since"

    /** The newest message of answer [id]: sent again it is another one. */
    private fun find(id: String): OutMessage? = outbox.messages.value.lastOrNull { m -> m.refs.any { it.answer == id } }
}
