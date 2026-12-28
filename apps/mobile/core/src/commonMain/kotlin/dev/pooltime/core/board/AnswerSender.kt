package dev.pooltime.core.board

import dev.pooltime.core.outbox.BoardRef
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.Surroundings
import dev.pooltime.core.outbox.WaitsOn
import dev.pooltime.core.outbox.Why
import dev.pooltime.core.outbox.deliveryOf
import dev.pooltime.core.outbox.heldByQuestion
import dev.pooltime.core.proto.FleetSession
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
        outbox.mayAnswer = { m -> m.board?.let(mayGo) == true }
        outbox.onShown = { m, row -> m.board?.let { onShown(it, row) } }
    }

    /** What [connect] says may have changed. */
    fun recheck() = outbox.recheck()

    /** Keep answer [ref] for [session] and send it; [known] rows of its conversation are not it. Throws when it can't be kept. */
    fun send(session: FleetSession, ref: BoardRef, known: Set<String>) {
        outbox.add(OutMessage(outbox.id(), session.sessionId, session.jobId, session.name, ref.send, createdAt = clock(), known = known, board = ref))
    }

    /** Send answer [id] again; false when no message of it is kept. Throws when it can't be kept. */
    fun again(id: String, known: Set<String>): Boolean {
        outbox.again((find(id) ?: return false).id, known)
        return true
    }

    /** Take answer [id] back; false when it is on its way, or not kept any more. */
    fun takeBack(id: String): Boolean = find(id)?.let { outbox.takeBack(it.id) } != null

    /** Whether answer [id] is kept and surely never left this device. */
    fun unsent(id: String): Boolean = find(id)?.let { !it.maybe && (it.state == OutState.Waiting || it.state == OutState.Refused) } == true

    /** The answers that go by themselves once they may. */
    fun waiting(): List<BoardRef> = outbox.messages.value.mapNotNull { m -> m.board.takeIf { m.state == OutState.Waiting } }

    /** Answer [id] must not go any more; what stays of it in the chat says so. */
    fun over(id: String) {
        find(id)?.let(outbox::over)
    }

    /** Where answer [id] is, and why when it waits or failed; null when it is no longer kept. */
    fun where(id: String): Pair<AnswerStep, String?>? {
        val m = find(id) ?: return null
        val s = fleet.value
        // Nothing has left yet.
        if (m.state == OutState.Waiting && s.link == Link.Connecting) return AnswerStep.Waiting to "once this phone is connected"
        val session = s.snapshot?.sessions?.firstOrNull { it.sessionId == m.session }
        val now = clock()
        val first = outbox.messages.value.firstOrNull {
            it.session == m.session && (it.state == OutState.Sending || (it.state == OutState.Waiting && !outbox.held(it) && (it.card != null || session?.let { s -> heldByQuestion(it, s, now) } != true)))
        }
        val at = Surroundings(session, offlineMark(s.snapshot, m.session), s.link, question = false, open = null, reaches = false, now = now, first = first?.id, held = outbox.held(m))
        return when (val d = deliveryOf(m, at)) {
            Delivery.Sending -> AnswerStep.Sending to null
            is Delivery.Waiting -> AnswerStep.Waiting to when (val on = d.on) {
                WaitsOn.Connection -> "once this phone is connected again"
                is WaitsOn.Machine -> "once ${on.name} is back"
                WaitsOn.Question -> "once its own question is answered"
                WaitsOn.Board -> "once its newest list is read"
                WaitsOn.Turn -> "after your message before it"
                is WaitsOn.Access -> "once this phone has access again"
                // Only what answers a question of its own waits for its conversation.
                WaitsOn.Conversation, is WaitsOn.Another -> "with the next try"
            }
            is Delivery.Refused -> AnswerStep.Failed to when (val why = d.why) {
                Why.Gone -> "the session is gone"
                Why.QuestionOver -> "it moved on"
                is Why.Said -> why.text
            }
            is Delivery.Unsure -> AnswerStep.Unsure to null
            // Only its chat, read since, can say that it isn't there.
            is Delivery.Held, Delivery.NotSeen, Delivery.Ended -> (if (m.why == Outbox.UNSEEN) AnswerStep.NotSeen else AnswerStep.Sent) to null
        }
    }

    /** The newest message of answer [id]: sent again it is another one. */
    private fun find(id: String): OutMessage? = outbox.messages.value.lastOrNull { it.board?.answer == id }
}
