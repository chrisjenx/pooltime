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
    // Answers that may have arrived: this is said before anything of one that didn't.
    val before = x.unknown.sortedDescending().joinToString(" or ") { "your ${answer(it)}" }
    val sent = x.unknown.sortedDescending().joinToString(" and ") { if (it) "an Allow" else "a Deny" }
    return when (x.step) {
        PromptStep.Sending -> Outcome("Sending…")
        PromptStep.Checking -> Outcome("No reply came. Looking what became of ${x.sent?.let { "your ${answer(it)}" } ?: "your answer"}…", "It isn’t sent again.")
        PromptStep.Over -> when {
            x.unsure -> Outcome(
                when {
                    x.note == PromptNote.AnsweredFirst -> "It was answered already, maybe by your first answer."
                    x.note == PromptNote.MovedOn -> "It no longer waits there."
                    x.note == null && moved(x, s) -> "It was answered already."
                    else -> OVER
                },
                when (x.note) {
                    null -> "It may have been your answer. You sent $sent."
                    PromptNote.AnsweredFirst -> "You sent $sent before."
                    else -> "Your first answer may have counted. You sent $sent before."
                },
            )
            x.note == PromptNote.AnsweredFirst -> Outcome("It was answered already.", "Yours was not used.")
            x.note == PromptNote.MovedOn -> Outcome("It no longer waits there.", "Yours was not used.")
            x.note == PromptNote.NoHook -> Outcome("Yours was not used.", "It may still stand in the session: answer it there.")
            x.note != null -> refusal(x.note, machine, name)?.outcome
            moved(x, s) -> Outcome("It was answered already.", "Nothing was sent from here.")
            else -> Outcome(OVER, "Nothing was sent from here. It may still stand in the session.")
        }
        PromptStep.Open -> when (x.note) {
            PromptNote.NoReply -> Outcome("No reply came, and it still waits there.", "Answer again if you want to: the first answer counts.")
            PromptNote.Changed -> Outcome("It asks for something else now.", "Read it again." + if (x.unsure) " You sent $sent before, and it may have counted." else "")
            else -> {
                val no = x.note?.let { refusal(it, machine, name) }
                if (!x.unsure) no?.outcome
                else Outcome(
                    "${before.replaceFirstChar { it.uppercase() }} from before may have arrived.",
                    if (no == null) "It still waits there." else "This ${x.sent?.let(::answer) ?: "answer"} was ${no.what}: ${no.why}.",
                )
            }
        }
    }
}

private const val OVER = "It can’t be answered from here any more."

private fun answer(allow: Boolean) = if (allow) "Allow" else "Deny"

/** Why an answer had no effect: [what] it was, and [more] where there is more to say. */
private class Refusal(val what: String, val why: String, val more: String? = null) {
    val outcome get() = Outcome("${what.replaceFirstChar { it.uppercase() }}: $why.", more)
}

private fun refusal(note: PromptNote, machine: String, name: String): Refusal? = when (note) {
    PromptNote.MachineAway -> Refusal("not taken", "${machine.ifBlank { "its machine" }} can’t be reached", "Nothing was sent to $name.")
    PromptNote.NotSent -> Refusal("not sent", "the fleet can’t be reached", "Nothing goes later by itself.")
    PromptNote.Moving -> Refusal("not taken", "$name is moving to another machine")
    PromptNote.Unsupported -> Refusal("not taken", "${machine.ifBlank { "its machine" }} takes no answers from here", "Answer it at a terminal, in the session.")
    PromptNote.Gone -> Refusal("not taken", "no machine has $name now")
    PromptNote.NotWhole -> Refusal("not taken", "not all of it was shown here")
    PromptNote.Refused -> Refusal("not taken", "the server refused it")
    PromptNote.NoReply, PromptNote.Changed, PromptNote.AnsweredFirst, PromptNote.MovedOn, PromptNote.NoHook -> null
}

/**
 * Whether [x] must have been answered, here or elsewhere: its session stands at no prompt now. A subagent's is no longer offered here as soon as somebody opens its session, where it
 * comes up then; and one stopped or moved was answered by nobody.
 */
private fun moved(x: PromptItem, s: FleetSession?): Boolean =
    s != null && x.prompt.agent == null && !atPrompt(s) && processAlive(s) && s.moving == null

/** What is said where the prompt can only be answered in the session. */
const val ANSWER_THERE = "Answer it there, at a terminal: it can’t be answered from here."
