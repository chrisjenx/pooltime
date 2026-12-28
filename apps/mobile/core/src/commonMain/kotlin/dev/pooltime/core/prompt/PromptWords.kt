package dev.pooltime.core.prompt

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.processAlive
import dev.pooltime.core.sessions.runningTurn

/** What became of a prompt or an answer, in a line and (dimmer) a second one. */
data class Outcome(val head: String, val more: String? = null)

/** An answer that [name] took. That it works again is said only while its row shows that. */
fun takenOutcome(t: Taken, name: String, s: FleetSession?): Outcome = Outcome(
    when {
        t.allowed -> "Allowed once · taken."
        t.withWords -> "Denied, with your words · taken."
        else -> "Denied · taken."
    },
    if (s != null && s.promptHooks.isEmpty() && runningTurn(s)) "$name works again." else name,
)

/** Where [x] of the session [name] stands, when there is anything to say of it; [s] is its row, while that is current. */
fun outcomeOf(x: PromptItem, name: String, machine: String, s: FleetSession?): Outcome? {
    val yours = when (x.sent) {
        true -> "your Allow"
        false -> "your Deny"
        null -> "your answer"
    }
    return when (x.step) {
        PromptStep.Sending -> Outcome("Sending…")
        PromptStep.Checking -> Outcome("No reply came. Looking what became of $yours…", "It isn’t sent again.")
        PromptStep.Over -> when {
            // An own answer before this one may be what came first.
            x.unsure && x.note == PromptNote.AnsweredFirst -> Outcome("Another answer came first, maybe your own from before.", "This one was not used.")
            x.unsure -> Outcome("It no longer waits there.", "Whether $yours was used isn’t known. The session shows what it did.")
            x.note == PromptNote.AnsweredFirst -> Outcome("It was answered there already.", "Yours was not used.")
            x.note == PromptNote.MovedOn -> Outcome("It no longer waits there.", "Yours was not used.")
            x.note == PromptNote.NoHook -> Outcome("Yours was not used.", "It may still stand in the session: answer it there.")
            x.note != null -> refused(x.note, name, machine)
            answered(x, s) -> Outcome("It was answered there already.", "Nothing was sent from here.")
            else -> Outcome("It can’t be answered from here any more.", "Nothing was sent from here. It may still stand in the session.")
        }
        PromptStep.Open -> x.note?.let { refused(it, name, machine) }
            ?: Outcome("Your answer from before may have arrived.", "It still waits there.").takeIf { x.unsure }
    }
}

private fun refused(note: PromptNote, name: String, machine: String): Outcome? = when (note) {
    PromptNote.MachineAway -> Outcome("Not taken: ${machine.ifBlank { "its machine" }} can’t be reached.", "Nothing was sent to $name.")
    PromptNote.NotSent -> Outcome("Not sent: the fleet can’t be reached.", "Nothing goes later by itself.")
    PromptNote.Moving -> Outcome("Not taken: $name is moving to another machine.")
    PromptNote.Unsupported -> Outcome("Not taken: ${machine.ifBlank { "its machine" }} takes no answers from here.", "Answer it at a terminal, in the session.")
    PromptNote.Gone -> Outcome("Not taken: no machine has $name now.")
    PromptNote.NotWhole -> Outcome("Not taken: not all of it was shown here.")
    PromptNote.Refused -> Outcome("Not taken: the server refused it.")
    PromptNote.NoReply -> Outcome("No reply came, and it still waits there.", "Answer again if you want to: the first answer counts.")
    PromptNote.Changed -> Outcome("It asks for something else now.", "Read it again.")
    PromptNote.AnsweredFirst, PromptNote.MovedOn, PromptNote.NoHook -> null
}

/**
 * Whether [x], which nothing was sent to, must have been answered in the session: that stands at no
 * prompt now. A subagent's is no longer offered here as soon as somebody opens its session, where it
 * comes up then; and one stopped or moved was answered by nobody.
 */
private fun answered(x: PromptItem, s: FleetSession?): Boolean =
    s != null && x.prompt.agent == null && !atPrompt(s) && processAlive(s) && s.moving == null

/** What is said where the prompt can only be answered in the session. */
const val ANSWER_THERE = "Answer it there, at a terminal: it can’t be answered from here."
