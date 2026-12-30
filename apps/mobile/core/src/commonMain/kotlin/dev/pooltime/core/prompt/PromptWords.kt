package dev.pooltime.core.prompt

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.processAlive
import dev.pooltime.core.sessions.runningTurn

/** An answer that a session took, [name] where that isn't the one on screen. That it runs is said only while its row shows that. */
fun takenLine(t: Taken, name: String?, s: FleetSession?): String {
    val what = if (t.allowed) "allowed" else if (t.withWords) "denied, with your words" else "denied"
    val runs = if (t.allowed && s != null && s.promptHooks.isEmpty() && runningTurn(s)) ", it runs" else ""
    return (if (name == null) what.replaceFirstChar { it.uppercase() } else "$name $what") + runs
}

/** Where [x] stands, in a line, when there is anything to say of it; [s] is its session's row, while that is current. */
fun outcomeOf(x: PromptItem, machine: String, s: FleetSession?): String? {
    // Answers that may have arrived: no word of one that didn't may hide them.
    val before = x.unknown.sortedDescending().joinToString(" and ") { "your ${answer(it)}" }.replaceFirstChar { it.uppercase() }
    val sent = x.unknown.sortedDescending().joinToString(" and ", transform = ::answer)
    val counted = if (x.unsure) " $before may have counted." else ""
    return when (x.step) {
        PromptStep.Sending -> "Sending…"
        PromptStep.Checking -> "No reply came. Looking what waits there now…"
        PromptStep.Over -> when {
            x.note == PromptNote.AnsweredFirst || (x.note == null && moved(x, s)) ->
                "It was answered already" + if (x.unsure) ", maybe by you." else if (x.note != null) ", yours was not used." else "."
            x.unsure -> "It no longer waits here.$counted"
            x.note == PromptNote.MovedOn -> "It no longer waits here, yours was not used."
            x.note == PromptNote.NoHook -> "Not taken: answer it in the session."
            else -> x.note?.let { refusal(it, machine) }?.let { "$it." } ?: "It no longer waits here. Look in the session."
        }
        PromptStep.Open -> when (x.note) {
            PromptNote.Changed -> "It asks for something else now.$counted"
            null, PromptNote.NoReply -> if (x.unsure) "$sent sent, not confirmed. It still asks." else null
            else -> refusal(x.note, machine)?.let { if (x.unsure) "$before may have counted. This ${x.sent?.let(::answer) ?: "answer"} was ${it.replaceFirstChar { c -> c.lowercase() }}." else "$it." }
        }
    }
}

private fun answer(allow: Boolean) = if (allow) "Allow" else "Deny"

/** Why an answer had no effect. */
private fun refusal(note: PromptNote, machine: String): String? {
    val there = machine.ifBlank { "its machine" }
    return when (note) {
        PromptNote.MachineAway -> "Not sent: $there can’t be reached"
        PromptNote.NotSent -> "Not sent: the fleet can’t be reached"
        PromptNote.Moving -> "Not taken: the session is moving to another machine"
        PromptNote.Unsupported -> "Not taken: $there takes no answers from here"
        PromptNote.Gone -> "Not taken: no machine has the session now"
        PromptNote.NotWhole -> "Not taken: not all of it was shown here"
        PromptNote.Refused -> "Not taken: the server refused it"
        PromptNote.NoReply, PromptNote.Changed, PromptNote.AnsweredFirst, PromptNote.MovedOn, PromptNote.NoHook -> null
    }
}

/**
 * Whether [x] must have been answered, here or elsewhere: its session stands at no prompt now. A subagent's is no longer offered here as soon as somebody opens its session, where it
 * comes up then; and one stopped or moved was answered by nobody.
 */
private fun moved(x: PromptItem, s: FleetSession?): Boolean =
    s != null && x.prompt.agent == null && !atPrompt(s) && processAlive(s) && s.moving == null
