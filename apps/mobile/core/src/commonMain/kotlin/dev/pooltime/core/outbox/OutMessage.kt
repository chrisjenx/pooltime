package dev.pooltime.core.outbox

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.machineOffline
import dev.pooltime.core.net.neverConnected
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.NoticeKind
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.Question
import dev.pooltime.core.transcript.ToolKind
import dev.pooltime.core.transcript.isoMs
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.core.transcript.standsIn
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.Transient
import kotlin.time.Instant

/** How far a message has got. */
@Serializable
enum class OutState {
    /** On this device only, as far as is known: it goes by itself. */
    Waiting,
    Sending,

    /** It may have arrived and nothing can say whether: it doesn't go again by itself. */
    Unsure,

    /** Not delivered, and sending it again as it is would not help. */
    Refused,

    /** The session has it; its conversation doesn't show it yet. */
    Taken,
}

/** The owner's answer to one question of a dialog (`dialog::DialogAnswer`). */
@Serializable
data class DialogAnswer(
    val question: String,
    val picked: List<String> = emptyList(),
    val words: String? = null,
)

/** The last message of a session by its id, and the line of it that asks what is answered (`after::After`). */
@Serializable
data class After(val id: String, val line: String)

/** A question of a dialog as its owner had it on screen, its texts whole and as they came (`dialog::Shown`). */
@Serializable
data class ShownQuestion(val question: String, val options: List<ShownOption> = emptyList())

@Serializable
data class ShownOption(val label: String, val description: String? = null)

/**
 * The question of a session's board a message answers, whole. It goes only while the newest board
 * asks exactly this ([Outbox.mayAnswer]): its text means nothing, or something else, to another.
 */
@Serializable
data class BoardRef(
    /** Whose board: the publishing session's job, which stays when its id changes. */
    val board: String,
    /** The answer: the same for every message it is sent as. */
    val answer: String,
    val question: String,
    /** The question's text, and when it was asked. */
    val asked: String,
    val at: Long? = null,
    /** What stood under it to look at ([dev.pooltime.core.board.BoardQuestion.look]). */
    val look: String? = null,
    /** The label of the option picked, or null when [words] were typed. */
    val option: String? = null,
    val words: String? = null,
    /** The reply as it goes to the session that publishes the board. */
    val send: String,
    /**
     * The open dialog of session [asker] this is a question of: the answer goes there, not to the
     * board's session. With [shown], as it stood on screen when its owner answered. Null: it goes
     * through the board's session.
     */
    val dialog: String? = null,
    val asker: String? = null,
    val shown: ShownQuestion? = null,
    /** [asker] didn't take it, so it goes through the board's session. */
    val through: Boolean = false,
    /** What session [asker] asked in its text: the answer goes there as its owner's next message, while that is still the last thing it said. */
    val after: After? = null,
    /** Its owner saw it finished: whichever way it goes, it says the label or the words they saw and no other reply of the board's. */
    val seen: Boolean = false,
    /** What the fleet called session [asker] when it was answered. */
    @SerialName("asker_name") val askerName: String? = null,
) {
    /** It goes to the session that asked, not to the board's. */
    val straight: Boolean get() = dialog != null || after != null

    /** The wait of [asker] it is for: its dialog, or its message. */
    val wait: String? get() = dialog ?: after?.id

    /** Whether both answer one question: a dialog's by its words there, any other by its id on the board. */
    fun sameQuestion(o: BoardRef): Boolean = when {
        after != null && o.after != null -> asker == o.asker && (after.id == o.after.id || (asked == o.asked && at == o.at && (at != null || question == o.question)))
        // A dialog is another wait than a message.
        (after != null && o.dialog != null) || (dialog != null && o.after != null) -> false
        after != null || o.after != null -> asked == o.asked && (question == o.question || (at != null && at == o.at))
        dialog != null && o.dialog != null -> dialog == o.dialog && asked == o.asked
        dialog == null && o.dialog == null -> question == o.question
        else -> question == o.question && asked == o.asked
    }
}

/**
 * A message the owner sent to a session, kept on this device from the tap on Send until the
 * session's conversation shows it (or the owner deletes it).
 */
@Serializable
data class OutMessage(
    /** The server and the machine know it by this id: sent again, it is delivered once. */
    val id: String,
    val session: String,
    /** The session's job, by which it is found when its id changed. */
    val job: String = "",
    /** The session's name, for when it is no longer listed. */
    val name: String = "",
    val text: String,
    /** How many images go with it (kept apart, see [Outbox.imagesOf]). */
    val images: Int = 0,
    @SerialName("created_at") val createdAt: Long,
    val state: OutState = OutState.Waiting,
    val tries: Int = 0,
    /** When it was first sent in a way that may have arrived. */
    @SerialName("first_try") val firstTry: Long? = null,
    /** A try before this one may have arrived. */
    val maybe: Boolean = false,
    @SerialName("taken_at") val takenAt: Long? = null,
    /** Why the last try failed. */
    val why: String? = null,
    /** What the machine said about one it took and keeps, until the session is known to have run since. */
    val note: String? = null,
    /** When the session's last turn had ended when the machine said [note]. */
    val ended: Long? = null,
    /** Since when the session that took it has been out of the fleet. */
    @SerialName("gone_at") val goneAt: Long? = null,
    /** The question or plan it answers, whose card stays away meanwhile. */
    val card: String? = null,
    /** [card] is a plan. */
    val plan: Boolean = false,
    /** The question dialog (or plan) it is for, and the answer to each of its questions. */
    val dialog: String? = null,
    val answers: List<DialogAnswer> = emptyList(),
    /** The session waited for its owner when this was written, so it may be meant for that. */
    val asked: Boolean = false,
    /** Prompts it can't be: those that said the same before it was sent, or were another message. */
    val known: Set<String> = emptySet(),
    /** The conversation's last row when it was sent; null when the server's wasn't loaded. */
    val after: String? = null,
    /** What it answers on the session's board. */
    val board: BoardRef? = null,
    /** The other questions of the same dialog it answers too, all of one board. */
    val also: List<BoardRef> = emptyList(),
    /** The questions of [dialog] as their owner saw them: it goes into that dialog, asking exactly this, or nowhere. */
    val shown: List<ShownQuestion> = emptyList(),
    /** What its session said last and this answers: it goes while that is so, or nowhere. */
    val follows: After? = null,
    /** It was kept back (a question, an away machine, no connection, a try that did not go): from then on it goes by itself only as no answer to one. */
    val waited: Boolean = false,
    /** Sent as no answer, its session's machine found a question open. */
    val refused: Boolean = false,
    /** The last try said nothing of a dialog: where it may have arrived ([maybe]), it is repeated only that way. */
    val bare: Boolean = false,
    /** It is on its way as its owner's answer; not kept. */
    @Transient val answering: Boolean = false,
) {
    /** The machine holds it against what its owner saw, so whatever its session does, it is for that machine to say whether it goes. */
    val checked: Boolean get() = shown.isNotEmpty() || follows != null

    /**
     * A machine looks for what may have arrived on the terms it went by: asked again as no answer, it could miss a try
     * that said nothing of a dialog, and deliver it twice.
     */
    val repeatsBare: Boolean get() = maybe && bare

    /** All that it answers on a board. */
    val refs: List<BoardRef> get() = listOfNotNull(board) + also
}

/** Whether the session may have [m]: only then can its conversation show it. */
fun mayBeThere(m: OutMessage): Boolean = m.maybe || m.state == OutState.Sending || m.state == OutState.Unsure || m.state == OutState.Taken

/** What the plan card sends for its Approve. */
const val PLAN_APPROVED = "Yes, go ahead with the plan."

/** What it sends before the owner's words for Keep planning. */
const val PLAN_REFUSED = "No, keep planning: "

/** [picks] as an answer to each of [questions] that has one. */
fun dialogAnswers(questions: List<Question>, picks: Picks): List<DialogAnswer> = questions.mapIndexedNotNull { i, q ->
    val picked = q.options.map { it.label }.filter { picks.isChosen(i, it) }
    val words = picks.other[i]?.trim()?.takeIf { picks.isOther(i) && it.isNotEmpty() }
    if (picked.isEmpty() && words == null) null else DialogAnswer(q.question, picked, words)
}

/** What a failed try says about the message. */
enum class Failure {
    /** It surely went nowhere. */
    NotSent,

    /** It may have arrived. */
    Maybe,

    /** It was refused: the same message would be again. */
    Final,

    /** The question it answers is over. */
    Over,

    /** And that because it had another answer. */
    Answered,

    /** It surely went nowhere: the dialog doesn't ask what its owner saw, or can't be answered from afar. */
    NotAsShown,
}

fun failureOf(e: Throwable): Failure = when {
    e.machineOffline() -> Failure.NotSent
    e is ApiError.Unreachable -> if (neverConnected(e)) Failure.NotSent else Failure.Maybe
    // Nothing was accepted; it goes once this device is let in again.
    e is ApiError.Unauthorized || e is ApiError.CertificateMismatch || e is ApiError.VersionMismatch -> Failure.NotSent
    e is ApiError.Forbidden -> Failure.Final
    e is ApiError.Server -> when {
        e.code == MOVED_ON -> Failure.Over
        e.code == ANSWERED_FIRST -> Failure.Answered
        e.code == NOT_AS_SHOWN -> Failure.NotAsShown
        // Its session moves or restarts, or its machine is away: nothing was taken.
        e.code == TRY_AGAIN -> Failure.NotSent
        // The session isn't listed: its machine may be on its way back ([Outbox] says when it is gone).
        e.status == 404 || e.status == 429 -> Failure.NotSent
        e.status == 200 || e.status == 408 || e.status >= 500 -> Failure.Maybe
        else -> Failure.Final
    }
    else -> Failure.Maybe
}

/** The server's codes for an answer to a question that is over. */
private const val MOVED_ON = "moved_on"
private const val ANSWERED_FIRST = "answered_first"
private const val NOT_AS_SHOWN = "not_as_shown"

/** And for a message that can't be taken just now. */
private const val TRY_AGAIN = "try_again"

/** How much this device's clock and a machine's may differ. */
private const val SKEW_MS = 5 * 60_000L

/** And how much they usually do. */
private const val TICK_MS = 2_000L

/** `/compact keep the plan`, not `/tmp/shot.png looks wrong`. */
private val COMMAND = Regex("""^/[A-Za-z][\w:.-]*(\s|$)""")

/** Whether [text] is a slash command, which may leave nothing in the conversation. */
fun isCommand(text: String): Boolean = COMMAND.containsMatchIn(text)

/** Text as compared between a message and the conversation: image tags out, whitespace collapsed. */
private fun norm(text: String): String =
    text.replace(IMAGE_TAG, " ").trim().split(WHITESPACE).filter { it.isNotEmpty() }.joinToString(" ")

/** `[Image #n]`, and the `[Image: source: <path>]` an older agent left in a queued message's text. */
private val IMAGE_TAG = Regex("""\[Image(?: #\d+|: source: [^\]]*)]""")
private val WHITESPACE = Regex("""\s+""")

/** What stands in the conversation for what was masked (`peek::HIDDEN`). */
private const val HIDDEN = "•••"

/** What a message can arrive as: a person's prompt (queued or not), or a slash command they ran. */
private fun promptText(item: Item): String? = when {
    item is Item.UserText -> item.text.takeIf { !item.pending && item.person }
    item is Item.Notice && item.kind == NoticeKind.Command -> item.text
    else -> null
}

private fun atOf(item: Item): Long? = when (item) {
    is Item.UserText -> item.at
    is Item.Tool -> item.call.startedAt
    else -> null
}?.let { runCatching { Instant.parse(it).toEpochMilliseconds() }.getOrNull() }

/** The prompts of [items] that say [text], also masked or shortened. */
fun saying(items: List<Item>, text: String): Set<String> {
    val want = norm(text)
    return items.filter { i -> promptText(i)?.let { norm(it) == want || rewritten(text, it) } == true }.mapTo(HashSet()) { it.key }
}

/**
 * Whether the prompt [row] is [text] as Claude Code or the agent wrote it differently: with a
 * secret masked, a long paste cut short, or a tag's path changed. Two messages that only say much
 * the same are not: one of them would be taken for delivered.
 */
private fun rewritten(text: String, row: String): Boolean {
    val said = norm(text)
    val there = norm(row)
    if (said.isEmpty() || there.isEmpty()) return false
    if (HIDDEN in there) return masked(said, there)
    val a = said.split(' ')
    val b = there.split(' ')
    if (b.size >= CUT_WORDS && a.size > b.size) return a.subList(0, b.size - 1) == b.subList(0, b.size - 1)
    val left = HashMap<String, Int>()
    for (w in a) left[w] = (left[w] ?: 0) + 1
    for (w in b) left[w] = (left[w] ?: 0) - 1
    val differ = left.filterValues { it != 0 }
    // Only what stands for a file.
    return a.size >= 3 && differ.values.sumOf { if (it < 0) -it else it } * 4 <= a.size + b.size &&
        differ.keys.all { w -> w.any { it == '/' || it == '[' || it == ']' } }
}

/** Whether [there] is [said] with parts of it masked: what isn't masked is all there, in order. */
private fun masked(said: String, there: String): Boolean {
    val parts = there.split(HIDDEN)
    if (parts.all { it.isBlank() }) return ' ' !in said && said.length >= SECRET_LENGTH
    if (!said.startsWith(parts.first())) return false
    var at = parts.first().length
    for (p in parts.drop(1).dropLast(1)) {
        val i = said.indexOf(p, at + 1)
        if (i < 0) return false
        at = i + p.length
    }
    val end = parts.last()
    return said.length > at + end.length && said.endsWith(end)
}

/** Nothing shorter is masked as a secret. */
private const val SECRET_LENGTH = 8

/** No shorter text is cut short. */
private const val CUT_WORDS = 100

/**
 * Which of [messages] (one session's, oldest first) the conversation [items] shows, each with the
 * row that is it. Only what the session may have can be there. A row counts once, and never one
 * from before the message was sent: rows after [OutMessage.after], or, where that one isn't loaded,
 * rows no older than the message (the two clocks may differ, so for one the session surely has, a
 * little older too); and for one that waited first, none from before it went. Prompts that waited
 * for a session together arrive as one.
 */
fun arrivals(messages: List<OutMessage>, items: List<Item>): Map<String, String> {
    val sent = messages.filter(::mayBeThere)
    if (sent.isEmpty() || items.isEmpty()) return emptyMap()
    val index = HashMap<String, Int>(items.size)
    items.forEachIndexed { i, it -> index[it.key] = i }
    val out = LinkedHashMap<String, String>()
    fun rows(m: OutMessage): List<Item> {
        val at = m.after?.let(index::get)
        // One that may not have arrived isn't what was typed elsewhere before it went.
        val taken = m.state == OutState.Taken
        val from = m.createdAt - if (taken) SKEW_MS else 0
        val new = if (at != null) items.subList(at + 1, items.size) else items.filter { i -> atOf(i)?.let { it >= from } == true }
        val went = m.firstTry?.let { if (!taken) it - TICK_MS else if (it - m.createdAt > SKEW_MS) it - SKEW_MS else null }
        return new.filter { i ->
            i.key !in m.known && i.key !in out.values && promptText(i) != null && (went == null || atOf(i)?.let { it >= went } != false)
        }
    }
    for (m in sent) if (m.card != null) answerRow(m, items)?.let { out[m.id] = it }
    // A message's own words first, so none takes another's prompt.
    for (m in sent) if (m.id !in out) rows(m).firstOrNull { norm(promptText(it)!!) == norm(m.text) && hasImages(m, it) }?.let { out[m.id] = it.key }
    for (m in sent) if (m.id !in out) rows(m).firstOrNull { rewritten(m.text, promptText(it)!!) }?.let { out[m.id] = it.key }
    val left = sent.filter { it.id !in out && norm(it.text).isNotEmpty() }
    for (i in left.indices) {
        if (left[i].id in out) continue
        for (row in rows(left[i])) {
            val n = joined(left.subList(i, left.size), norm(promptText(row)!!))
            if (n > 0) for (m in left.subList(i, i + n)) out[m.id] = row.key
            if (n > 0) break
        }
    }
    return out
}

/** How many of [messages], from the first and at least two, make up [row] one after the other; 0 when they don't. */
private fun joined(messages: List<OutMessage>, row: String): Int {
    var text = ""
    for ((i, m) in messages.withIndex()) {
        text = if (i == 0) norm(m.text) else "$text ${norm(m.text)}"
        if (!row.startsWith(text)) return 0
        if (row.length == text.length) return if (i > 0) i + 1 else 0
    }
    return 0
}

/** Only images: a prompt with none (nor an older agent's tag for one) is not it. */
private fun hasImages(m: OutMessage, row: Item): Boolean =
    norm(m.text).isNotEmpty() || (row is Item.UserText && (row.images > 0 || IMAGE_TAG.containsMatchIn(row.text)))

/**
 * The row of the question or plan [m] answers. One that wasn't in the conversation then comes with an
 * id of its own once it is answered: the newest that asks the same and wasn't over before.
 */
private fun cardRow(m: OutMessage, items: List<Item>): Item.Tool? {
    val rows = items.filterIsInstance<Item.Tool>()
    if (!standsIn(m.card)) return rows.lastOrNull { it.call.id == m.card }
    val asked = m.answers.map { norm(it.question) }
    val after = m.after?.let { key -> items.indexOfFirst { it.key == key } } ?: -1
    val new = if (after >= 0) items.subList(after + 1, items.size).filterIsInstance<Item.Tool>() else rows.filter { r -> isoMs(r.call.endedAt)?.let { it >= m.createdAt - SKEW_MS } == true }
    return new.lastOrNull { r -> r.call.kind == ToolKind.AskUserQuestion && questionsOf(r.call.input).map { norm(it.question) }.containsAll(asked) }
}

/** The row of the question or plan [m] answers, once its result has what [m] said. */
private fun answerRow(m: OutMessage, items: List<Item>): String? {
    val row = cardRow(m, items) ?: return null
    val result = row.call.result ?: return null
    // A plan's result doesn't repeat an approval.
    if (m.plan) {
        val words = m.text.removePrefix(PLAN_REFUSED).trim()
        return row.key.takeIf { if (m.text == PLAN_APPROVED) m.state == OutState.Taken || (!result.isError && result.text.contains("approved your plan", ignoreCase = true)) else norm(words) in norm(result.text) }
    }
    if (result.truncated && m.state == OutState.Taken) return row.key
    val given = answersIn(norm(result.text), questionsOf(row.call.input).map { norm(it.question) })
    val mine = if (m.answers.isEmpty()) {
        given.isNotEmpty() && given.values.any { says(it, norm(m.text)) }
    } else {
        m.answers.all { a ->
            val its = given[norm(a.question)] ?: return@all false
            (a.picked + listOfNotNull(a.words)).all { says(its, norm(it)) }
        }
    }
    return row.key.takeIf { mine }
}

/** What [result] says was answered to each of [questions]: `"Which color?"="Red"`. */
private fun answersIn(result: String, questions: List<String>): Map<String, String> {
    val starts = questions.mapNotNull { q -> "\"$q\"=".let { k -> result.indexOf(k).takeIf { it >= 0 }?.let { Triple(q, it, it + k.length) } } }.sortedBy { it.second }
    return starts.mapIndexed { i, (q, _, from) -> q to result.substring(from, starts.getOrNull(i + 1)?.second ?: result.length) }.toMap()
}

/** Whether the answer [its] has [words] as one of its parts: `Red` in `"Blue, Red"`, not in `"Dark Red"`. */
private fun says(its: String, words: String): Boolean {
    if (HIDDEN in its) return true
    var i = its.indexOf(words)
    while (i >= 0) {
        val end = i + words.length
        if ((i == 0 || its[i - 1] == '"' || its.startsWith(", ", i - 2)) && (end == its.length || its[end] == '"' || its[end] == ',')) return true
        i = its.indexOf(words, i + 1)
    }
    return false
}

/** Whether [items] reach back to when [m] was sent, so that it would be there if it had arrived. */
fun reaches(m: OutMessage, items: List<Item>): Boolean =
    (m.after != null && items.any { it.key == m.after }) ||
        items.firstNotNullOfOrNull(::atOf)?.let { it < m.createdAt - SKEW_MS } == true

/** The conversation shows [m]'s question answered, and not by [m]: it can't be the answer any more. */
fun answeredElsewhere(m: OutMessage, items: List<Item>): Boolean =
    m.card != null && (m.state == OutState.Waiting || m.state == OutState.Unsure) &&
        cardRow(m, items)?.call?.running == false
