package dev.pooltime.core.board

import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.groupOf
import dev.pooltime.core.sessions.stateGroup
import dev.pooltime.core.proto.Snapshot
import kotlinx.serialization.KSerializer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.Transient
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonDecoder
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonPrimitive

/** What a session's row says of the board it publishes: the questions it keeps for its owner. */
@Serializable
data class BoardInfo(
    /** Whose board it is, in one word where it can be ("shop"). */
    val title: String = "",
    /** How many of its questions are open. */
    val waiting: Int = 0,
    /** Changes with the file. */
    @Serializable(with = VersionText::class) val version: String = "",
    /** The file, on the session's machine. */
    val path: String = "",
)

/** A version as text, whether it comes as a number or a string. */
internal object VersionText : KSerializer<String> {
    override val descriptor = PrimitiveSerialDescriptor("BoardVersion", PrimitiveKind.STRING)
    override fun serialize(encoder: Encoder, value: String) = encoder.encodeString(value)
    override fun deserialize(decoder: Decoder): String =
        ((decoder as? JsonDecoder)?.decodeJsonElement() as? JsonPrimitive)?.contentOrNull.orEmpty()
}

/** A session's board (`board.json`, version 1). */
data class Board(val title: String, val questions: List<BoardQuestion>)

@Serializable
data class BoardQuestion(
    val id: String,
    val text: String,
    /** Markdown. */
    val detail: String = "",
    /** Why the picked option. */
    val why: String = "",
    /** When it was asked: Unix ms ([parseBoard] turns the file's seconds into them). */
    val at: Long? = null,
    val from: Asker? = null,
    /** False: another session asks the owner itself, and the board's session has not looked at it. */
    val prepared: Boolean = true,
    val state: String = OPEN,
    val options: List<BoardOption> = emptyList(),
    /** What goes before the owner's own words in the reply. */
    @SerialName("own_words") val ownWords: String? = null,
    val pictures: List<BoardPicture> = emptyList(),
    val said: List<Said> = emptyList(),
    /** An HTML page with more to see. */
    val page: String? = null,
    /** The words of a [KEPT] question's answer. */
    val answer: String? = null,
) {
    val open: Boolean get() = state == OPEN

    /** Answered, but the session that asked doesn't have the answer yet. */
    val kept: Boolean get() = state == KEPT

    /** The reply that picks [option]. */
    fun reply(option: BoardOption): String = option.send?.takeIf { it.isNotBlank() } ?: reply(option.label)

    /** The reply that answers with the owner's own [words]. */
    fun reply(words: String): String = (ownWords?.takeIf { it.isNotBlank() } ?: "$id: ") + words.trim()

    /**
     * What picking [option] sends, where its label doesn't tell: the two come from the file and need
     * not agree. Null for the option's number after the question's id, or a reply with the label in it.
     */
    fun sends(option: BoardOption): String? =
        reply(option).trim().takeUnless { it == "$id: ${option.number}" || it.hasWords(option.label.trim()) }

    /** What goes before the owner's own words, where it is more than the question's id. */
    val sendsBefore: String? get() = ownWords?.trim()?.takeUnless { it.isEmpty() || it == "$id:" }

    companion object {
        const val OPEN = "open"
        const val KEPT = "kept"
    }
}

/** Whether [words] stand in this text as whole words: "No" isn't in "Nothing". */
private fun String.hasWords(words: String): Boolean {
    var i = indexOf(words)
    while (i >= 0) {
        val end = i + words.length
        val cutsBefore = i > 0 && this[i - 1].isLetterOrDigit() && words.first().isLetterOrDigit()
        val cutsAfter = end < length && this[end].isLetterOrDigit() && words.last().isLetterOrDigit()
        if (!cutsBefore && !cutsAfter) return true
        i = indexOf(words, i + 1)
    }
    return false
}

@Serializable
data class BoardOption(
    val label: String = "",
    /** The exact reply that picks it. */
    val send: String? = null,
    /** The one the board's session would take. */
    val pick: Boolean = false,
    val description: String = "",
    /** Its place in the file, from 1; 0 when that isn't known. */
    @Transient val number: Int = 0,
)

/** The session that asks. */
@Serializable
data class Asker(val name: String = "", val session: String = "")

@Serializable
data class BoardPicture(
    val path: String = "",
    val caption: String = "",
    /** What the owner said of it before. */
    val said: String = "",
)

/** Words the owner said before, and where. */
@Serializable
data class Said(val text: String = "", val where: String = "")

/** The board file can't be shown; [message] says why, for people. */
class BoardUnreadable(message: String, cause: Throwable? = null) : Exception(message, cause)

private const val VERSION = 1

/** Unix times below this are seconds (in ms it would be 1973). */
private const val SECONDS_BELOW = 100_000_000_000L

/**
 * The board in [text]. Unknown fields are ignored and missing ones have a default; a question
 * without an id or a text is left out rather than spoiling the others.
 */
fun parseBoard(text: String): Board {
    val top = try {
        FleetJson.parseToJsonElement(text) as? JsonObject
    } catch (e: Exception) {
        throw BoardUnreadable("the list is not readable", e)
    } ?: throw BoardUnreadable("the list is not readable")
    val v = runCatching { top["v"]?.jsonPrimitive?.intOrNull }.getOrNull()
    if (v != VERSION) throw BoardUnreadable("this list is made for a newer app: update pooltime on this phone")
    val questions = (top["questions"] as? JsonArray).orEmpty().mapNotNull { e ->
        runCatching { FleetJson.decodeFromJsonElement(BoardQuestion.serializer(), e) }.getOrNull()
    }.filter { it.id.isNotBlank() && it.text.isNotBlank() }.distinctBy { it.id }.map { q ->
        q.copy(
            at = q.at?.takeIf { it > 0 }?.let { if (it < SECONDS_BELOW) it * 1000 else it },
            options = q.options.mapIndexed { i, o -> o.copy(number = i + 1) }.filter { it.label.isNotBlank() },
            pictures = q.pictures.filter { it.path.isNotBlank() },
            said = q.said.filter { it.text.isNotBlank() },
        )
    }
    return Board((top["title"] as? JsonPrimitive)?.contentOrNull.orEmpty().trim(), questions)
}

/** The board of [s], when it publishes one that can be fetched. */
fun boardOf(s: FleetSession?): BoardInfo? = s?.board?.takeIf { it.path.isNotBlank() }

/** The row's words for the questions a session keeps for its owner; null when none waits. */
fun boardLine(s: FleetSession): String? = when (val n = boardOf(s)?.waiting ?: 0) {
    in Int.MIN_VALUE..0 -> null
    1 -> "1 question for you"
    else -> "$n questions for you"
}

/** How many sessions wait for their owner (the badge): each once, however much it wants. */
fun waitingSessions(snap: Snapshot): Int = snap.sessions.count { s ->
    groupOf(s) != Group.Automated && (stateGroup(s) == Group.NeedsInput || boardLine(s) != null)
}

/**
 * What there is to look at before answering, as a few words on the question's row: its pictures, or
 * the tickets its detail lists. Null for one that is quick to answer.
 */
fun boardTag(q: BoardQuestion): String? {
    val pictures = q.pictures.size
    if (pictures > 0) return if (pictures == 1) "1 picture" else "$pictures pictures"
    val tickets = detailParts(q.detail).sumOf { (it as? DetailPart.Tickets)?.rows?.size ?: 0 }
    return if (tickets < 2) null else "$tickets tickets"
}

/** A line of a detail that is a ticket: `- #763 A route can use a closed road (medium)`. */
data class Ticket(
    val id: String,
    /** Where [id] links to, when the line says. */
    val link: String?,
    /** Markdown. */
    val text: String,
    /** The short note at the end (its size, say). */
    val note: String?,
)

/** A question's detail in the pieces the screen draws: markdown, and runs of [Ticket] lines. */
sealed interface DetailPart {
    data class Markdown(val text: String) : DetailPart
    data class Tickets(val rows: List<Ticket>) : DetailPart
}

private val TICKET = Regex("""^\s*(?:[-*+]|\d+[.)])\s+(?:\*\*)?(?:\[(#\d+|[A-Z][A-Z0-9]+-\d+)]\((\S+?)\)|(#\d+|[A-Z][A-Z0-9]+-\d+))(?:\*\*)?\s*[:·–—-]?\s+(\S.*)$""")
private val NOTE = Regex("""^(.*\S)\s*(?:\(([^()]{1,16})\)|\s·\s([^·]{1,16}))\s*$""")

fun detailParts(detail: String): List<DetailPart> {
    val out = mutableListOf<DetailPart>()
    val text = mutableListOf<String>()
    val rows = mutableListOf<Ticket>()
    fun flushText() {
        text.joinToString("\n").trim('\n').takeIf { it.isNotBlank() }?.let { out += DetailPart.Markdown(it) }
        text.clear()
    }
    fun flushRows() {
        if (rows.isNotEmpty()) out += DetailPart.Tickets(rows.toList())
        rows.clear()
    }
    var fenced = false
    for (line in detail.lines()) {
        if (line.trimStart().startsWith("```")) fenced = !fenced
        val m = if (fenced) null else TICKET.find(line)
        when {
            m != null -> {
                flushText()
                val (linked, link, plain, rest) = m.destructured
                val note = NOTE.find(rest)
                rows += Ticket(
                    linked.ifEmpty { plain },
                    link.ifEmpty { null },
                    note?.groupValues?.get(1) ?: rest.trim(),
                    note?.let { n -> n.groupValues[2].ifEmpty { n.groupValues[3] }.trim() },
                )
            }
            // A blank line between tickets doesn't end the run.
            line.isBlank() && rows.isNotEmpty() -> {}
            else -> {
                flushRows()
                text += line
            }
        }
    }
    flushRows()
    flushText()
    return out
}
