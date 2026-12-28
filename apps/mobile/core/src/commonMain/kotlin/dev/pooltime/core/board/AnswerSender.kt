package dev.pooltime.core.board

import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.OutMessage
import dev.pooltime.core.outbox.OutState
import dev.pooltime.core.outbox.Outbox
import dev.pooltime.core.outbox.Surroundings
import dev.pooltime.core.outbox.WaitsOn
import dev.pooltime.core.outbox.Why
import dev.pooltime.core.outbox.deliveryOf
import dev.pooltime.core.outbox.heldByQuestion
import dev.pooltime.core.repo.SessionsState
import dev.pooltime.core.sessions.offlineMark
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine

/**
 * How answers get to their sessions: the one place a board sends from. They go through the
 * [Outbox] as any message does, so none is lost on the way, and the session's chat shows them too.
 */
class AnswerSender(private val outbox: Outbox, private val fleet: StateFlow<SessionsState>, private val clock: () -> Long = ::nowMs) {
    /** Told of a message the session's conversation shows, and as which row, before it leaves the outbox. */
    var onShown: (String, String) -> Unit by outbox::onShown

    /** Something about the messages may have changed. */
    val changes: Flow<Unit> = combine(outbox.messages, fleet) { _, _ -> }

    /** Keep [text] for session [session] and send it; [known] rows of its conversation are not it. The message's id. */
    fun send(session: String, text: String, known: Set<String>): String {
        val s = fleet.value.snapshot?.let { it.sessions + it.offlineSessions }?.firstOrNull { it.sessionId == session }
        return outbox.add(OutMessage(outbox.id(), session, s?.jobId.orEmpty(), s?.name.orEmpty(), text, createdAt = clock(), known = known)).id
    }

    /** Send message [id] again; under which id, or null when it is no longer kept. */
    fun again(id: String, known: Set<String>): String? {
        val m = find(id) ?: return null
        val before = outbox.messages.value.mapTo(HashSet()) { it.id }
        outbox.again(id, known)
        return if (find(id) != null) id else outbox.messages.value.lastOrNull { it.id !in before && it.text == m.text }?.id
    }

    /** Take message [id] back; false when it is on its way, or not kept any more. */
    fun takeBack(id: String): Boolean = outbox.takeBack(id) != null

    /** Whether message [id] surely never left this device. */
    fun unsent(id: String): Boolean = find(id)?.let { !it.maybe && it.state != OutState.Taken } == true

    /** The message that replaced one with [text], which the chat sent again under another id. */
    fun successor(text: String, after: Long): String? = outbox.messages.value.lastOrNull { it.text == text && it.createdAt >= after }?.id

    /** Where message [id] is, and why when it waits or failed; null when it is no longer kept. */
    fun where(id: String): Pair<AnswerStep, String?>? {
        val m = find(id) ?: return null
        val s = fleet.value
        val session = s.snapshot?.sessions?.firstOrNull { it.sessionId == m.session }
        val now = clock()
        val first = outbox.messages.value.firstOrNull {
            it.session == m.session && (it.state == OutState.Sending || (it.state == OutState.Waiting && (it.card != null || session?.let { s -> heldByQuestion(it, s, now) } != true)))
        }
        val at = Surroundings(session, offlineMark(s.snapshot, m.session), s.link, question = false, open = null, reaches = false, now = now, first = first?.id)
        return when (val d = deliveryOf(m, at)) {
            Delivery.Sending -> AnswerStep.Sending to null
            is Delivery.Waiting -> AnswerStep.Waiting to when (val on = d.on) {
                WaitsOn.Connection -> "once this phone is connected again"
                is WaitsOn.Machine -> "once ${on.name} is back"
                WaitsOn.Question -> "once its own question is answered"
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
            is Delivery.Held, Delivery.NotSeen, Delivery.Ended -> AnswerStep.Sent to null
        }
    }

    private fun find(id: String): OutMessage? = outbox.messages.value.firstOrNull { it.id == id }
}
