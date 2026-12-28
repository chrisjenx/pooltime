package dev.pooltime.core.outbox

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.repo.Link
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.sessions.needsInput
import dev.pooltime.core.sessions.runningTurn

/** Where a message the conversation doesn't show yet is, as its bubble says it. */
sealed interface Delivery {
    data object Sending : Delivery

    /** Not sent yet; it goes by itself. */
    data class Waiting(val on: WaitsOn) : Delivery

    /** The session has it and reads it once it gets to it. */
    data class Held(val by: HeldBy) : Delivery

    /** Not delivered: it needs the owner. */
    data class Refused(val why: Why) : Delivery

    /** Nothing can say whether it arrived; [why] in the server's words, when it said something. */
    data class Unsure(val why: String? = null) : Delivery

    /** The session took it, and its conversation doesn't show it. */
    data object NotSeen : Delivery

    /** The session took it, and was removed before its conversation showed it here. */
    data object Ended : Delivery
}

/** Whether the owner has to do something about it. */
val Delivery.stuck: Boolean get() = this is Delivery.Refused || this is Delivery.Unsure || this == Delivery.NotSeen || this == Delivery.Ended

sealed interface WaitsOn {
    data object Connection : WaitsOn
    data class Machine(val name: String) : WaitsOn

    /** The session asks a question by now, which this must not answer. */
    data object Question : WaitsOn

    /** The last try failed; [why] in the server's words, when it said something. */
    data class Another(val why: String?) : WaitsOn
}

sealed interface HeldBy {
    /** It works, and reads it at its next step. */
    data object Work : HeldBy

    /** Its open question comes first. */
    data object Question : HeldBy

    /** An approval comes first, which only a terminal gives; [needs] in the session's words (`approve Bash`). */
    data class Approval(val needs: String?) : HeldBy

    /** It was just handed over. */
    data object Start : HeldBy
}

sealed interface Why {
    data object Gone : Why
    data object QuestionOver : Why
    data class Said(val text: String) : Why
}

/** What the screen knows of the session when it says where a message is. */
class Surroundings(
    val session: FleetSession?,
    val offline: OfflineMark?,
    val link: Link,
    /** A question card is open. */
    val question: Boolean,
    /** The question or plan the conversation still shows as open, by its tool call. */
    val open: String?,
    /** The conversation is the server's and reaches back to when the message was sent. */
    val reaches: Boolean,
    val now: Long,
    /** The session is no longer in the fleet. */
    val gone: Boolean = false,
)

/** How long a session may take to show a message it took while it did nothing else. */
const val SHOWS_WITHIN_MS = 30_000L

fun deliveryOf(m: OutMessage, at: Surroundings): Delivery = when (m.state) {
    OutState.Sending -> Delivery.Sending
    OutState.Unsure -> Delivery.Unsure(m.why)
    OutState.Refused -> Delivery.Refused(
        when (m.why) {
            Outbox.GONE -> Why.Gone
            Outbox.OVER -> Why.QuestionOver
            else -> Why.Said(m.why ?: "the server refused it")
        },
    )
    OutState.Waiting -> when {
        at.offline != null -> Delivery.Waiting(WaitsOn.Machine(at.offline.machine))
        heldByQuestion(m, at.session) -> Delivery.Waiting(WaitsOn.Question)
        m.tries == 0 && !m.maybe -> Delivery.Sending
        m.why == Outbox.LOCKED -> Delivery.Waiting(WaitsOn.Another("this phone's access was revoked"))
        at.link != Link.Live -> Delivery.Waiting(WaitsOn.Connection)
        else -> Delivery.Waiting(WaitsOn.Another(m.why))
    }
    OutState.Taken -> {
        val s = at.session
        val late = at.reaches && at.now - (m.takenAt ?: m.createdAt) >= SHOWS_WITHIN_MS
        when {
            at.gone -> Delivery.Ended
            s == null || at.offline != null -> Delivery.Held(HeldBy.Start)
            // An approval is in front of everything, a question too.
            needsInput(s) && approval(s) -> Delivery.Held(HeldBy.Approval(s.needs))
            // The answer to the very question that is open can't wait for that question.
            m.card != null && (m.card == at.open || needsInput(s)) -> if (late) Delivery.NotSeen else Delivery.Held(HeldBy.Start)
            at.question || needsInput(s) -> Delivery.Held(HeldBy.Question)
            runningTurn(s) -> Delivery.Held(HeldBy.Work)
            late -> Delivery.NotSeen
            else -> Delivery.Held(HeldBy.Start)
        }
    }
}

/**
 * Whether [m] has to stay here for now: the session asks something that [m] wasn't written for, and
 * would take it as the answer.
 */
fun heldByQuestion(m: OutMessage, session: FleetSession?): Boolean =
    m.card == null && session != null && (session.dialogHook != null || (!m.asked && asksOwner(session)))

/** Whether what [m] answers is over, as far as its session's state tells: another question is open, or the turn ended. */
fun answerTooLate(m: OutMessage, session: FleetSession, first: Boolean): Boolean {
    if (m.card == null) return false
    session.dialogHook?.let { return it != m.card }
    return !first && !needsInput(session) && session.state != SessionState.Working && session.state != SessionState.Unknown
}

/**
 * Whether a dialog that takes the next message as its answer is open. An approval isn't one: Claude
 * Code keeps the message for later then.
 */
fun asksOwner(s: FleetSession): Boolean =
    s.dialogHook != null || (needsInput(s) && s.status == SessionStatus.Waiting && !approval(s))

private fun approval(s: FleetSession): Boolean {
    val what = listOfNotNull(s.waitingFor, s.needs).joinToString(" ").lowercase()
    return "plan" !in what && ("permission" in what || "approval" in what || s.needs?.trim()?.startsWith("approve", ignoreCase = true) == true)
}
