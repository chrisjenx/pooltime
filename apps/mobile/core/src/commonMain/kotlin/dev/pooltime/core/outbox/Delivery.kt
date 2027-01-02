package dev.pooltime.core.outbox

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionState
import dev.pooltime.core.proto.SessionStatus
import dev.pooltime.core.repo.Link
import dev.pooltime.core.transcript.standsIn
import dev.pooltime.core.sessions.OfflineMark
import dev.pooltime.core.sessions.asks
import dev.pooltime.core.sessions.runningTurn

/** Where a message the conversation doesn't show yet is, as its bubble says it. */
sealed interface Delivery {
    data object Sending : Delivery

    /** It goes by itself; [maybe]: again, as nothing said yet whether it arrived. */
    data class Waiting(val on: WaitsOn, val maybe: Boolean = false) : Delivery

    /** The session has it and reads it once it gets to it. */
    data class Held(val by: HeldBy) : Delivery

    /** Not delivered: it needs the owner. */
    data class Refused(val why: Why) : Delivery

    /** Nothing can say whether it arrived; [why] in the server's words, when it said something. [gone]: its session was removed since. */
    data class Unsure(val why: String? = null, val gone: Boolean = false) : Delivery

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

    /**
     * The session asks a question by now, which this must not answer: [text] as far as it is known here. [refused]: it was
     * sent as no answer, and the session's machine found a question open. [guarded]: the server and the machine can be
     * told that it answers nothing; else it leaves only as an answer while the question is there. [checking]: the machine
     * is looking. [ready]: a button's press can go out now.
     */
    data class Question(val text: String? = null, val refused: Boolean = false, val guarded: Boolean = true, val checking: Boolean = false, val ready: Boolean = true) : WaitsOn

    /** An answer, until the conversation shows that its question is still open. */
    data object Conversation : WaitsOn

    /** An answer to a question of a board, until the newest board is seen to ask it still. */
    data object Board : WaitsOn

    /** An earlier message to the session goes first. */
    data object Turn : WaitsOn

    /** The server doesn't let this device in, and trying again won't help; [why] in words for its owner. */
    data class Access(val why: String) : WaitsOn

    /** The last try failed; [why] in the server's words, when it said something. */
    data class Another(val why: String?) : WaitsOn
}

sealed interface HeldBy {
    /** It works, and reads it at its next step. */
    data object Work : HeldBy

    /** Its open question comes first. */
    data object Question : HeldBy

    /** An approval comes first, given at a terminal or, when [here], from here; [needs] in the session's words (`approve Bash`). */
    data class Approval(val needs: String?, val here: Boolean = false) : HeldBy

    /** Its machine keeps it for now; [why] in the machine's words. */
    data class Machine(val why: String) : HeldBy

    /** It was just handed over. */
    data object Start : HeldBy
}

sealed interface Why {
    data object Gone : Why
    data object QuestionOver : Why

    /** The board it answers doesn't ask that any more. */
    data object NotAsked : Why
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
    /** The message that goes next. */
    val first: String? = null,
    /** [Outbox.held]. */
    val held: Boolean = false,
    /** [Outbox.guards]. */
    val guards: Boolean = false,
    /** What the open question card asks. */
    val card: String? = null,
)

/** How long a session may take to show a message it took while it did nothing else. */
const val SHOWS_WITHIN_MS = 30_000L

fun deliveryOf(m: OutMessage, at: Surroundings): Delivery = when (m.state) {
    // What was refused, or waited for the question still there, keeps its line while the machine looks.
    OutState.Sending -> at.session?.takeIf { at.guards && !m.bare && m.card == null && !m.answering && (m.refused || (m.waited && waitsForQuestion(m, it, at.guards, at.open, at.now))) }
        ?.let { Delivery.Waiting(question(m, it, at).copy(checking = true)) } ?: Delivery.Sending
    OutState.Unsure -> Delivery.Unsure(m.why)
    OutState.Refused -> if (m.why == Outbox.GONE && m.maybe) Delivery.Unsure(gone = true) else Delivery.Refused(
        when (m.why) {
            Outbox.GONE -> Why.Gone
            Outbox.OVER, Outbox.ANSWERED -> if (m.board != null) Why.NotAsked else Why.QuestionOver
            else -> Why.Said(m.why ?: "the server refused it")
        },
    )
    OutState.Waiting -> {
        fun waits(on: WaitsOn) = Delivery.Waiting(on, m.maybe)
        val new = m.tries == 0 && !m.maybe
        when {
            at.offline != null -> waits(WaitsOn.Machine(at.offline.machine))
            m.card == null && at.session != null && (m.refused || waitsForQuestion(m, at.session, at.guards && !m.repeatsBare, at.open, at.now)) -> waits(question(m, at.session, at))
            new && at.link == Link.Connecting -> Delivery.Sending
            at.link is Link.Failed -> waits(WaitsOn.Access(at.link.error.message ?: "the server refuses this phone"))
            m.why == Outbox.LOCKED -> waits(WaitsOn.Access("this phone's access was revoked"))
            at.link != Link.Live -> waits(WaitsOn.Connection)
            m.card != null && m.shown.isEmpty() && m.why == null && m.card != at.open && m.card != at.session?.dialogHook -> waits(WaitsOn.Conversation)
            at.held -> waits(WaitsOn.Board)
            new && at.first != null && at.first != m.id -> waits(WaitsOn.Turn)
            new && m.why == null -> Delivery.Sending
            else -> waits(WaitsOn.Another(m.why))
        }
    }
    OutState.Taken -> {
        val s = at.session
        val late = at.reaches && at.now - (m.takenAt ?: m.createdAt) >= SHOWS_WITHIN_MS
        when {
            at.gone -> Delivery.Ended
            // Kept for a session that did not start: until it runs ([Outbox] drops the note then), it has nothing of it.
            m.note != null -> Delivery.Held(HeldBy.Machine(m.note))
            s == null || at.offline != null -> Delivery.Held(HeldBy.Start)
            // An approval is in front of everything, a question too.
            asks(s) && approval(s) -> Delivery.Held(HeldBy.Approval(s.needs, here = s.promptHooks.isNotEmpty()))
            // The answer to the very question that is open can't wait for that question.
            m.card != null && (m.card == at.open || asks(s)) -> if (late) Delivery.NotSeen else Delivery.Held(HeldBy.Start)
            at.question || asks(s) -> Delivery.Held(HeldBy.Question)
            runningTurn(s) -> Delivery.Held(HeldBy.Work)
            late -> Delivery.NotSeen
            else -> Delivery.Held(HeldBy.Start)
        }
    }
}

private fun question(m: OutMessage, s: FleetSession, at: Surroundings) =
    WaitsOn.Question(askedText(s) ?: at.card, refused = m.refused, guarded = at.guards && !m.repeatsBare, ready = at.link == Link.Live)

/** What [s] asks, as far as the list of sessions says. */
private fun askedText(s: FleetSession): String? = s.question?.questions?.firstOrNull()?.question?.takeIf { it.isNotBlank() }
    ?: s.needs?.trim()?.takeIf { it.startsWith("answer:", ignoreCase = true) }?.substringAfter(':')?.trim()?.takeIf { it.isNotEmpty() }

/**
 * Whether plain message [m] stays here until its owner says otherwise. Where it can be sent as no answer
 * ([guards]), only while there is a question to show: [session]'s, or the one its conversation has [open]. With none,
 * it goes by itself, and the machine refuses it where a question is open after all.
 */
fun waitsForQuestion(m: OutMessage, session: FleetSession, guards: Boolean, open: String?, now: Long): Boolean =
    heldByQuestion(m, session, now) && (!guards || open != null || askedText(session) != null)

/**
 * Whether plain message [m] has to stay here for now: [session] asks something, and would take it as
 * the answer. What answers its last message goes: the machine takes it for nothing else. One just written to a session that asked is meant for that, where no card says what.
 */
fun heldByQuestion(m: OutMessage, session: FleetSession, now: Long): Boolean =
    false && m.follows == null && (session.dialogHook != null || (asksOwner(session) && !(m.asked && now - m.createdAt in 0 until JUST_MS)))

private const val JUST_MS = 10_000L

/** Whether what [m] answers is over, as its session's state tells: another question is open, or the turn ended. */
fun answerTooLate(m: OutMessage, session: FleetSession): Boolean {
    if (m.card == null) return false
    // Its call may be in the conversation by now, under another id: the machine knows, and refuses any other.
    session.dialogHook?.let { return it != m.card && standsIn(it) == standsIn(m.card) }
    return !asks(session) && session.state != SessionState.Working && session.state != SessionState.Unknown
}

/**
 * Whether a dialog that takes the next message as its answer is open. An approval isn't one: Claude
 * Code keeps the message for later then.
 */
fun asksOwner(s: FleetSession): Boolean =
    s.dialogHook != null || (asks(s) && s.status == SessionStatus.Waiting && !approval(s))

/** What [s] asks is an approval: no message answers it. */
internal fun approval(s: FleetSession): Boolean {
    val what = listOfNotNull(s.waitingFor, s.needs).joinToString(" ").lowercase()
    return "plan" !in what && ("permission" in what || "approval" in what || s.needs?.trim()?.startsWith("approve", ignoreCase = true) == true)
}
