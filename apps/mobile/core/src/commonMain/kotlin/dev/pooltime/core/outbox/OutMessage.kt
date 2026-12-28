package dev.pooltime.core.outbox

import dev.pooltime.core.net.ApiError
import dev.pooltime.core.net.machineOffline
import dev.pooltime.core.net.neverConnected
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.NoticeKind
import dev.pooltime.core.transcript.Picks
import dev.pooltime.core.transcript.Question
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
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
    @SerialName("first_try") val firstTry: Long? = null,
    /** A try before this one may have arrived. */
    val maybe: Boolean = false,
    @SerialName("taken_at") val takenAt: Long? = null,
    /** Why the last try failed, or what the machine said about one it took. */
    val why: String? = null,
    /** The question or plan it answers, whose card stays away meanwhile. */
    val card: String? = null,
    /** [card] is a plan. */
    val plan: Boolean = false,
    /** The question dialog it is for, and the answer to each of its questions. */
    val dialog: String? = null,
    val answers: List<DialogAnswer> = emptyList(),
    /** Prompts it can't be: those that said the same before it was sent, or were another message. */
    val known: Set<String> = emptySet(),
    /** The conversation's last row when it was sent; null when none was loaded. */
    val after: String? = null,
)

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
}

fun failureOf(e: Throwable): Failure = when {
    e.machineOffline() -> Failure.NotSent
    e is ApiError.Unreachable -> if (neverConnected(e)) Failure.NotSent else Failure.Maybe
    // Nothing was accepted; it goes once this device is let in again.
    e is ApiError.Unauthorized || e is ApiError.CertificateMismatch || e is ApiError.VersionMismatch -> Failure.NotSent
    e is ApiError.Forbidden -> Failure.Final
    e is ApiError.Server -> when {
        e.code == MOVED_ON || e.code == ANSWERED_FIRST -> Failure.Over
        // The session isn't listed: its machine may be on its way back ([Outbox] says when it is gone).
        e.status == 404 || e.status == 429 -> Failure.NotSent
        e.status == 200 || e.status == 408 || e.status == 409 || e.status >= 500 -> Failure.Maybe
        else -> Failure.Final
    }
    else -> Failure.Maybe
}

/** The server's codes for an answer to a question that is over. */
private const val MOVED_ON = "moved_on"
private const val ANSWERED_FIRST = "answered_first"

/** How much this device's clock and a machine's may differ. */
private const val SKEW_MS = 5 * 60_000L

/** A slash command may leave nothing in the conversation: this long after it was taken, it ran. */
const val COMMAND_SETTLES_MS = 30_000L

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

/** The prompts of [items] that say [text]. */
fun saying(items: List<Item>, text: String): Set<String> {
    val want = norm(text)
    return items.filter { promptText(it)?.let(::norm) == want }.mapTo(HashSet()) { it.key }
}

/**
 * Whether the prompt [row] is [text] as Claude Code or the agent wrote it differently: with a
 * secret masked, a long paste cut short, or a word changed (a tag's path). Two messages that only
 * say much the same are not: one of them would be taken for delivered.
 */
private fun rewritten(text: String, row: String): Boolean {
    val said = norm(text).split(' ').filter { it.isNotEmpty() }
    val there = norm(row).split(' ').filter { it.isNotEmpty() }
    if (said.isEmpty() || there.isEmpty()) return false
    val left = said.groupingBy { it }.eachCount().toMutableMap()
    val same = there.count { w ->
        val n = left[w] ?: 0
        if (n > 0) left[w] = n - 1
        n > 0
    }
    val most = maxOf(said.size, there.size)
    return when {
        HIDDEN in row -> same * 10 >= there.size * 5 || most <= 3
        there.size >= CUT_WORDS && said.size > there.size -> same * 10 >= there.size * 9
        else -> most >= 10 && same * 10 >= most * 9
    }
}

/** No shorter text is cut short. */
private const val CUT_WORDS = 100

/**
 * Which of [messages] (one session's, oldest first) the conversation [items] shows, each with the
 * row that is it. Only what was sent at least once can be there. A row counts once, and never one
 * from before the message was sent: rows after [OutMessage.after], or, where that one isn't loaded,
 * rows no older than the message.
 */
fun arrivals(messages: List<OutMessage>, items: List<Item>): Map<String, String> {
    val sent = messages.filter { it.tries > 0 }
    if (sent.isEmpty() || items.isEmpty()) return emptyMap()
    val index = HashMap<String, Int>(items.size)
    items.forEachIndexed { i, it -> index[it.key] = i }
    val out = LinkedHashMap<String, String>()
    fun rows(m: OutMessage): List<Item> {
        val at = m.after?.let(index::get)
        val new = if (at != null) items.subList(at + 1, items.size) else items.filter { i -> atOf(i)?.let { it >= m.createdAt - SKEW_MS } == true }
        return new.filter { it.key !in m.known && it.key !in out.values && promptText(it) != null }
    }
    for (m in sent) if (m.dialog != null) answerRow(m, items)?.let { out[m.id] = it }
    // A message's own words first, so none takes another's prompt.
    for (m in sent) if (m.id !in out) rows(m).firstOrNull { norm(promptText(it)!!) == norm(m.text) && hasImages(m, it) }?.let { out[m.id] = it.key }
    for (m in sent) if (m.id !in out) rows(m).firstOrNull { rewritten(m.text, promptText(it)!!) }?.let { out[m.id] = it.key }
    return out
}

/** Only images: a prompt with none (nor an older agent's tag for one) is not it. */
private fun hasImages(m: OutMessage, row: Item): Boolean =
    norm(m.text).isNotEmpty() || (row is Item.UserText && (row.images > 0 || IMAGE_TAG.containsMatchIn(row.text)))

/** The row of the question [m] answers, once its result has what [m] said. */
private fun answerRow(m: OutMessage, items: List<Item>): String? {
    val row = items.lastOrNull { it is Item.Tool && it.call.id == m.dialog } as? Item.Tool ?: return null
    val result = row.call.result ?: return null
    val there = norm(result.text)
    val said = if (m.answers.isEmpty()) listOf(m.text) else m.answers.flatMap { it.picked + listOfNotNull(it.words) }
    val all = said.all { norm(it) in there }
    return row.key.takeIf { all || (result.truncated && m.state == OutState.Taken) }
}

/** Whether [items] reach back to when [m] was sent, so that it would be there if it had arrived. */
fun reaches(m: OutMessage, items: List<Item>): Boolean =
    (m.after != null && items.any { it.key == m.after }) ||
        items.firstNotNullOfOrNull(::atOf)?.let { it < m.createdAt - SKEW_MS } == true

/** Whether [m] is a slash command the session ran: it may leave nothing in the conversation. */
fun commandRan(m: OutMessage, busy: Boolean, now: Long): Boolean =
    m.state == OutState.Taken && m.card == null && m.text.startsWith("/") && !busy && now - (m.takenAt ?: now) >= COMMAND_SETTLES_MS

/** The conversation shows [m]'s question answered, and not by [m]: it can't be the answer any more. */
fun answeredElsewhere(m: OutMessage, items: List<Item>): Boolean =
    m.dialog != null && (m.state == OutState.Waiting || m.state == OutState.Unsure) &&
        items.any { it is Item.Tool && it.call.id == m.dialog && !it.call.running }
