package dev.pooltime.core.board

import dev.pooltime.core.markdown.withoutMarks
import dev.pooltime.core.outbox.approval
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.asksItself
import dev.pooltime.core.sessions.cut
import dev.pooltime.core.sessions.runningTurn
import dev.pooltime.core.util.clockTime
import dev.pooltime.core.util.localOffsetMs
import dev.pooltime.core.vm.BoardItem
import dev.pooltime.core.vm.Stand

/** An answer as a line quotes it: its first line, not too much of it. */
fun quoted(answer: String, max: Int = 48): String {
    val line = answer.trim().lineSequence().firstOrNull().orEmpty().trim()
    val cut = if (line.length > max) cut(line, max) else if (line.length < answer.trim().length) "$line…" else line
    return "“$cut”"
}

/** Whole seconds until [at], as a countdown of [most] ms shows them: 5 at the start, never 0. */
fun secondsLeft(at: Long, now: Long, most: Long = BoardAnswers.HOLD_MS): Int = ((at - now + 999) / 1000).toInt().coerceIn(1, (most / 1000).toInt())

/**
 * How [item] stands beyond waiting for an answer, in words that say only what is known; null when
 * there is nothing to say. [board] is whose board it is.
 */
fun standLine(item: BoardItem, board: String, now: Long, offset: (Long) -> Long = ::localOffsetMs): String? {
    val a = item.answer
    // A session that waits gets its answer itself: its assistant has no part in it.
    val name = if (item.need != null) askerOf(item) else item.of ?: board
    val to = goesTo(item, name)
    return when (item.stand) {
        Stand.Asks -> when (a?.step) {
            AnswerStep.Failed -> "Not sent: ${a.why}"
            AnswerStep.Unsure -> if (a.why == null) "The connection dropped while ${quoted(a.label)} was sent. It may have arrived." else "${quoted(a.label)} may have arrived. The last try did not: ${a.why}"
            AnswerStep.Sent -> "$name has ${quoted(a.label)} since ${clockTime(a.at, now, offset)} and still asks this"
            else -> if (item.question?.prepared == false) "Asked by ${askerOf(item)} itself, not prepared by $name" else null
        }
        Stand.OnItsWay -> when (a?.step) {
            AnswerStep.Holding -> if (a.why != null) "${quoted(a.label)} goes to $to ${a.why}" else "${quoted(a.label)} goes to $to in ${secondsLeft(a.at, now, item.holds)} s"
            AnswerStep.Sent -> if (a.straight) "$to has ${quoted(a.label)} since ${clockTime(a.at, now, offset)}" else "$name has ${quoted(a.label)} since ${clockTime(a.at, now, offset)}" + item.reads?.takeIf { !a.read }?.let { " and reads it $it" }.orEmpty()
            AnswerStep.AtMachine -> "Its machine keeps ${quoted(a.label)} for $to: ${a.why}"
            AnswerStep.NotSeen -> "$to took ${quoted(a.label)}, but its chat doesn't show it"
            AnswerStep.Waiting -> if (a.maybe) "Not confirmed yet: ${quoted(a.label)} may have arrived, and goes to $to again ${a.why}" else if (a.to.through) "${turnedAway(item, name)} ${a.why}" else "${quoted(a.label)} is kept on this phone and goes to $to ${a.why}"
            AnswerStep.Sending -> if (a.maybe) "Not confirmed yet: ${quoted(a.label)} may have arrived, and is on its way to $to again" else if (a.to.through) turnedAway(item, name) else "${quoted(a.label)} is on its way to $to"
            AnswerStep.Unsure -> "The connection dropped while ${quoted(a.label)} was sent to $to. It may have arrived."
            AnswerStep.AnsweredFirst -> if (a.maybe) "$to had an answer to this already, perhaps ${quoted(a.label)}" else "$to had an answer to this already, so ${quoted(a.label)} was not sent"
            else -> "${quoted(a?.label.orEmpty())} is on its way to $to"
        }
        Stand.Kept -> {
            val answer = item.question?.answer?.takeIf { it.isNotBlank() }?.let(::quoted) ?: "Your answer"
            "$answer is kept: ${askerOf(item)} doesn't have it yet"
        }
        Stand.Unsent -> "No longer asked. What you typed was not sent."
        Stand.Prompt -> null
        Stand.PromptOver -> "No longer waits here"
    }
}

/** Whom the answer to [item] goes to: the session that asks, or the one whose list it is on ([name]). */
fun goesTo(item: BoardItem, name: String): String = if (item.need != null || item.answer?.straight == true) askerOf(item) else item.of ?: name

private fun turnedAway(item: BoardItem, name: String): String = "${askerOf(item)} didn't take ${quoted(item.answer?.label.orEmpty())} directly, so it goes through $name"

/** Said of a question that its owner sees less of than the session wrote; null when all of it shows. */
fun hiddenLine(q: BoardQuestion): String? = if (q.hides) "••• hides what looks like a key or password" else null

/** Said of an answer that can't go to the session that asks [item] as it is, while others can: [name] passes it on. */
fun throughLine(item: BoardItem, name: String): String = "Goes through $name: ${askerOf(item)} may ask you again"

/** When [s] reads what it was sent, as far as its row tells; null for one that is quiet, or that nothing is known of now. */
fun readsWhen(s: FleetSession?): String? = when {
    s == null -> null
    asksItself(s) -> if (approval(s)) "after an approval it waits for" else "after its own question"
    runningTurn(s) -> "at its next step"
    else -> null
}

/** The same in a word or two, where the whole line stands beside it; null when there is nothing to say. */
fun standWord(item: BoardItem): String? = when (item.stand) {
    Stand.Asks -> when (item.answer?.step) {
        null -> null
        AnswerStep.Failed -> "Not sent"
        AnswerStep.Unsure -> "Not confirmed"
        else -> "Sent"
    }
    Stand.OnItsWay -> if (item.answer?.rest == true) "Not sent yet" else if (item.answer?.step == AnswerStep.AnsweredFirst) "Answered" else if (item.answer?.maybe == true) "Not confirmed" else if (item.answer?.step == AnswerStep.Sent) "Sent" else "On its way"
    Stand.Kept -> "Kept"
    Stand.Unsent -> "Not sent"
    Stand.Prompt -> null
    Stand.PromptOver -> "Over"
}

/** What became of an answer that was not sent, for its owner. */
fun noticeLine(n: BoardNotice): String {
    val what = "${quoted(n.label)} was not sent"
    val kept = if (n.words && (n.why == Dropped.Gone || n.why == Dropped.Changed)) "$what, and is kept in the list" else what
    val asked = withoutMarks(n.asked)
    return when (n.why) {
        Dropped.Gone -> "$kept. No longer asked: $asked"
        Dropped.Changed -> "$kept. The question has changed: $asked"
        Dropped.Closed -> "$what, the app was closed first: $asked"
        Dropped.NotKept -> "$what, this phone's storage is full: $asked"
        Dropped.Before -> "$what, your answer before it may have arrived: $asked"
        Dropped.WentOn -> "$what, the session has gone on since: $asked"
        Dropped.Options -> "$kept. The answers to this have changed: $asked"
    }
}

/** Who asks [item], for a sentence: as the fleet calls that session, and only for one that it doesn't list as the board does. */
fun askerOf(item: BoardItem?): String = item?.asker ?: item?.question?.from?.name?.ifBlank { null } ?: "the session"

/** The session has had it for long and its list still asks: its chat may say why. */
fun slow(a: BoardAnswer?, now: Long): Boolean = a?.step == AnswerStep.Sent && !a.straight && now - a.at >= BoardAnswers.SLOW_MS
