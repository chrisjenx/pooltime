package dev.pooltime.core.board

import dev.pooltime.core.util.clockTime
import dev.pooltime.core.util.localOffsetMs
import dev.pooltime.core.vm.BoardItem
import dev.pooltime.core.vm.Stand

/** An answer as a line quotes it: its first line, not too much of it. */
fun quoted(answer: String, max: Int = 48): String {
    val line = answer.trim().lineSequence().firstOrNull().orEmpty().trim()
    val cut = if (line.length > max) line.take(max - 1).trimEnd() + "…" else if (line.length < answer.trim().length) "$line…" else line
    return "“$cut”"
}

/** Whole seconds until [at], as a countdown shows them: 5 at the start, never 0. */
fun secondsLeft(at: Long, now: Long): Int = ((at - now + 999) / 1000).toInt().coerceIn(1, (BoardAnswers.HOLD_MS / 1000).toInt())

/**
 * How [item] stands beyond waiting for an answer, in words that say only what is known; null when
 * there is nothing to say. [name] is whose board it is.
 */
fun standLine(item: BoardItem, name: String, now: Long, offset: (Long) -> Long = ::localOffsetMs): String? {
    val a = item.answer
    return when (item.stand) {
        Stand.Asks -> when (a?.step) {
            AnswerStep.Failed -> "Not sent: ${a.why}"
            AnswerStep.Unsure -> "The connection dropped while ${quoted(a.label)} was sent. It may have arrived."
            else -> if (item.question?.prepared == false) "Asked by ${askerOf(item.question)} itself, not prepared by $name" else null
        }
        Stand.OnItsWay -> when (a?.step) {
            AnswerStep.Holding -> "${quoted(a.label)} goes to $name in ${secondsLeft(a.at, now)} s"
            // Sent is not taken: that shows only once the question is off the list.
            AnswerStep.Sent -> "${quoted(a.label)} is on its way to $name since ${clockTime(a.at, now, offset)}"
            AnswerStep.Waiting -> "${quoted(a.label)} is kept on this phone and goes to $name ${a.why}"
            else -> "${quoted(a?.label.orEmpty())} is on its way to $name"
        }
        Stand.Kept -> {
            val answer = item.question?.answer?.takeIf { it.isNotBlank() }?.let(::quoted) ?: "Your answer"
            "$answer is kept: ${askerOf(item.question)} doesn't have it yet"
        }
        Stand.Unsent -> "No longer asked. What you typed was not sent."
    }
}

/** Who asks [q], for a sentence. */
fun askerOf(q: BoardQuestion?): String = q?.from?.name?.ifBlank { null } ?: "the session"

/** Sent long ago for a session that takes its messages: its chat may say why. */
fun slow(a: BoardAnswer?, now: Long): Boolean = a?.step == AnswerStep.Sent && now - a.at >= BoardAnswers.SLOW_MS
