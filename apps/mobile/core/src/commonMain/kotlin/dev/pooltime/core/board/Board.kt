package dev.pooltime.core.board

import dev.pooltime.core.outbox.BoardRef
import dev.pooltime.core.outbox.ShownOption
import dev.pooltime.core.outbox.ShownQuestion
import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.sessions.Group
import dev.pooltime.core.sessions.groupOf
import dev.pooltime.core.sessions.stateGroup
import dev.pooltime.core.proto.Snapshot
import kotlinx.serialization.KSerializer
import kotlinx.serialization.Serializable
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonDecoder
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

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
    /** It was written lately: whoever keeps it is still at it. */
    val live: Boolean = false,
)

/** A version as text, whether it comes as a number or a string. */
internal object VersionText : KSerializer<String> {
    override val descriptor = PrimitiveSerialDescriptor("BoardVersion", PrimitiveKind.STRING)
    override fun serialize(encoder: Encoder, value: String) = encoder.encodeString(value)
    override fun deserialize(decoder: Decoder): String =
        ((decoder as? JsonDecoder)?.decodeJsonElement() as? JsonPrimitive)?.contentOrNull.orEmpty()
}

/**
 * A session's board (`board.json`, version 1). [unread]: the questions in it that can't be shown,
 * by id where that much could be read.
 */
data class Board(
    val title: String,
    val questions: List<BoardQuestion>,
    val unread: List<String?> = emptyList(),
    /** The sessions it looks after, by any id they go by. */
    val manages: List<String> = emptyList(),
    /** The open dialogs of other sessions its questions stand for. */
    val covers: List<Cover> = emptyList(),
    /** The sessions that asked in their text what its questions stand for, by any id they go by. */
    val texts: List<String> = emptyList(),
) {
    /** The dialog that [q] is a question of; null when the board names none, or several, of its asker. */
    fun dialogOf(q: BoardQuestion): String? =
        q.from?.session?.ifBlank { null }?.let { s -> covers.filter { it.session == s }.map { it.dialog }.distinct().singleOrNull() }

    /** What [q] is known by whatever number the board gives it: its dialog, or the session that asks it in its text and when; null for any other. */
    fun waitOf(q: BoardQuestion): String? = dialogOf(q) ?: q.at?.let { at -> q.from?.session?.takeIf { it in texts }?.let { "$it@$at" } }

    /** The questions that stand here for [dialog], answered ones too. */
    fun questionsOf(dialog: String): List<BoardQuestion> = questions.filter { (it.open || it.kept) && dialogOf(it) == dialog }

    /**
     * Whether [q] is what [ref] answers. A dialog's question is known by its words there, whatever
     * number the board gives it. While the board names no dialog for it, it has to be the same in all.
     * One that a session asked in its text is known by its words and when it was asked.
     */
    fun same(ref: BoardRef, q: BoardQuestion): Boolean =
        if (ref.after != null) dialogOf(q) == null && q.from?.session == ref.asker && q.text == ref.asked && q.at == ref.at && (q.at != null || q.id == ref.question)
        else if (ref.dialog == null) ref.sameAs(q) else q.text == ref.asked && (dialogOf(q)?.let { it == ref.dialog } ?: (ref.sameAs(q) && q.from?.session == ref.asker))

    /** The open question that [ref] answers, or that stands in its place under the same id; one that goes straight to its asker has no such place. */
    fun find(ref: BoardRef): BoardQuestion? = if (!ref.straight) open(ref.question) else questions.firstOrNull { it.open && same(ref, it) }

    /** Question [id], or null when it isn't open here. */
    fun open(id: String): BoardQuestion? = questions.firstOrNull { it.id == id && it.open }

    /** Whether [id] may be one of those that can't be shown. */
    fun mayHide(id: String): Boolean = unread.any { it == null || it == id }

    /** Whether this board asks exactly what [ref] answers, and would take that answer; null when nothing can tell. */
    fun asks(ref: BoardRef): Boolean? = when {
        find(ref) != null || questions.any { it.id == ref.question } -> find(ref)?.let { same(ref, it) && ref.fits(it) && ref.sawAll(it) } == true
        else -> if (mayHide(ref.question)) null else false
    }
}

/** Whether [q] is the question this answers: not another one, nor the same one changed, under its id. */
fun BoardRef.sameAs(q: BoardQuestion): Boolean = q.id == question && q.text == asked && q.at == at

/** Whether [q] shows what its owner looked at when they answered: its detail and its pictures. */
fun BoardRef.sawAll(q: BoardQuestion): Boolean = look == null || look == q.look

/** Whether this is still an answer to [q], the question it is for ([Board.same]): with this option or these words, sent the same way. */
fun BoardRef.fits(q: BoardQuestion): Boolean =
    // Into a dialog go the label or the words, not the board's reply.
    if (dialog != null) shown == q.shown && q.plain
    // Nor does what the board would be told go to a session that asked in its text.
    else if (after != null) offers(q)
    // They saw what it says, whatever else the board would have said for it.
    else if (seen) sameAs(q) && offers(q)
    else sameAs(q) && if (option != null) q.options.any { it.label == option && q.reply(it) == send } else q.reply(words.orEmpty()) == send

private fun BoardRef.offers(q: BoardQuestion): Boolean = option == null || q.options.any { it.label == option }

/** A dialog of [session] that the board stands for, by the id of its call. */
data class Cover(val session: String, val dialog: String)

data class BoardQuestion(
    val id: String,
    val text: String,
    /** Markdown. */
    val detail: String = "",
    /** Why the picked option. */
    val why: String = "",
    /** When it was asked: Unix ms (the file has seconds). */
    val at: Long? = null,
    val from: Asker? = null,
    /** False: another session asks the owner itself, and the board's session has not looked at it. */
    val prepared: Boolean = true,
    val state: String = OPEN,
    val options: List<BoardOption> = emptyList(),
    /** What goes before the owner's own words in the reply. */
    val ownWords: String? = null,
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

    /** Stands for all there is to look at before answering: another detail or other pictures make another one. */
    val look: String by lazy {
        val parts = listOf(detail) + pictures.flatMap { listOf(it.path, it.caption) }
        // FNV-1a, each part with its length: the same on every device and after every start.
        var h = -0x340d631b7bdddcdbL
        fun add(n: Int) {
            h = (h xor n.toLong()) * 0x100000001b3L
        }
        for (p in parts) {
            add(p.length)
            p.forEach { add(it.code) }
        }
        h.toULong().toString(16)
    }

    /** Its own words and those of its choices, as its asker's machine compares them. */
    val shown: ShownQuestion get() = ShownQuestion(text, options.map { ShownOption(it.label, it.description.ifEmpty { null }) })

    /** What stands for a masked credential is part of it: its owner reads less than the session wrote. */
    val hides: Boolean get() = HIDDEN in text || options.any { HIDDEN in it.label || HIDDEN in it.description }

    /** An answer says no more than what stands on screen: [sends] and [sendsBefore] have nothing to add. */
    val plain: Boolean get() = sendsBefore == null && options.none { sends(it) != null }

    /** The reply that picks [option]. */
    fun reply(option: BoardOption): String = option.send?.takeIf { it.isNotBlank() } ?: reply(option.label)

    /** The reply that answers with the owner's own [words]. */
    fun reply(words: String): String = (ownWords?.takeIf { it.isNotBlank() } ?: "$id: ") + words.trim()

    /**
     * What picking [option] sends, where that is anything but its label or its number after the
     * question's id: the two come from the file and need not agree.
     */
    fun sends(option: BoardOption): String? =
        reply(option).trim().takeUnless { it == "$id: ${option.number}" || it == "$id: ${option.label}" || it == option.label }

    /** What goes before the owner's own words, where it is more than the question's id. */
    val sendsBefore: String? get() = ownWords?.trim()?.takeUnless { it.isEmpty() || it == "$id:" }

    companion object {
        const val OPEN = "open"
        const val KEPT = "kept"

        /** `peek::HIDDEN`. */
        private const val HIDDEN = "•••"
    }
}

data class BoardOption(
    val label: String = "",
    /** The exact reply that picks it. */
    val send: String? = null,
    /** The one the board's session would take. */
    val pick: Boolean = false,
    val description: String = "",
    /** Its place in the file, from 1; 0 when that isn't known. */
    val number: Int = 0,
)

/** The session that asks. */
data class Asker(val name: String = "", val session: String = "")

data class BoardPicture(
    val path: String = "",
    val caption: String = "",
    /** What the owner said of it before. */
    val said: String = "",
)

/** Words the owner said before, and where. */
data class Said(val text: String = "", val where: String = "")

/** The board file can't be shown; [message] says why, for people. */
class BoardUnreadable(message: String, cause: Throwable? = null) : Exception(message, cause)

private const val VERSION = 1L

/** Unix times below this are seconds (in ms it would be 1973). */
private const val SECONDS_BELOW = 100_000_000_000L

/**
 * The board in [text], read as far as it goes: unknown fields are ignored, missing and odd ones have
 * a default. A question without an id or a text, or with the id of one before it, can't be shown:
 * [Board.unread] says that it is there.
 */
fun parseBoard(text: String): Board {
    val top = try {
        FleetJson.parseToJsonElement(text) as? JsonObject
    } catch (e: Exception) {
        throw BoardUnreadable("the list is not readable", e)
    } ?: throw BoardUnreadable("the list is not readable")
    if (top.number("v")?.toLong() != VERSION) throw BoardUnreadable("this list is made for a newer app: update pooltime on this phone")
    val list = top["questions"]
    if (list != null && list !is JsonArray && list !is JsonNull) throw BoardUnreadable("the list is not readable")
    val questions = mutableListOf<BoardQuestion>()
    val unread = mutableListOf<String?>()
    for (e in (list as? JsonArray).orEmpty()) {
        val q = (e as? JsonObject)?.let(::question)
        if (q != null && questions.none { it.id == q.id }) questions += q else unread += (e as? JsonObject)?.text("id")?.ifBlank { null }
    }
    val manages = top.list("manages").mapNotNull { (it as? JsonPrimitive)?.contentOrNull?.ifBlank { null } }
    val covers = top.list("covers").mapNotNull { e ->
        val c = e as? JsonObject ?: return@mapNotNull null
        Cover(c.text("session")?.ifBlank { null } ?: return@mapNotNull null, c.text("dialog")?.ifBlank { null } ?: return@mapNotNull null)
    }
    val texts = top.list("covers").mapNotNull { e ->
        (e as? JsonObject)?.takeIf { !it.text("needs").isNullOrBlank() }?.text("session")?.ifBlank { null }
    }
    return Board(top.text("title").orEmpty().trim(), questions, unread, manages, covers, texts)
}

private fun question(o: JsonObject): BoardQuestion? = BoardQuestion(
    id = o.text("id")?.ifBlank { null } ?: return null,
    text = o.text("text")?.ifBlank { null } ?: return null,
    detail = o.text("detail").orEmpty(),
    why = o.text("why").orEmpty(),
    at = o.number("at")?.toLong()?.takeIf { it > 0 }?.let { if (it < SECONDS_BELOW) it * 1000 else it },
    from = when (val f = o["from"]) {
        is JsonObject -> Asker(f.text("name").orEmpty(), f.text("session").orEmpty())
        else -> o.text("from")?.let { Asker(it) }
    },
    prepared = o.text("prepared") != "false",
    state = o.text("state") ?: BoardQuestion.OPEN,
    // Its number is its place in the file, whatever stands before it.
    options = o.list("options").mapIndexedNotNull { i, e ->
        when (e) {
            is JsonObject -> {
                val send = e["send"]
                // One whose reply can't be read is no answer: its label could stand for anything.
                if (send != null && send !is JsonPrimitive) return@mapIndexedNotNull null
                BoardOption(e.text("label").orEmpty(), e.text("send"), e.text("pick") == "true", e.text("description").orEmpty(), i + 1)
            }
            else -> BoardOption((e as? JsonPrimitive)?.contentOrNull.orEmpty(), number = i + 1)
        }
    }.filter { it.label.isNotBlank() },
    ownWords = o.text("own_words"),
    pictures = o.list("pictures").map { e ->
        if (e is JsonObject) BoardPicture(e.text("path").orEmpty(), e.text("caption").orEmpty(), e.text("said").orEmpty())
        else BoardPicture((e as? JsonPrimitive)?.contentOrNull.orEmpty())
    }.filter { it.path.isNotBlank() },
    said = o.list("said").map { e ->
        if (e is JsonObject) Said(e.text("text").orEmpty(), e.text("where").orEmpty()) else Said((e as? JsonPrimitive)?.contentOrNull.orEmpty())
    }.filter { it.text.isNotBlank() },
    page = o.text("page"),
    answer = o.text("answer"),
)

/** Field [name] as text, whether it came as a string, a number or a yes or no; null for anything else. */
private fun JsonObject.text(name: String): String? = (this[name] as? JsonPrimitive)?.contentOrNull
private fun JsonObject.number(name: String): Double? = text(name)?.toDoubleOrNull()
private fun JsonObject.list(name: String): List<JsonElement> = (this[name] as? JsonArray).orEmpty()

/** The board of [s], when it publishes one that can be fetched. */
fun boardOf(s: FleetSession?): BoardInfo? = s?.board?.takeIf { it.path.isNotBlank() }

/** How many questions stand on the board of [s], whether someone still keeps that or not. */
fun questionsOf(s: FleetSession): Int = (boardOf(s)?.waiting ?: 0).coerceAtLeast(0)

/** The row's words for the questions a session keeps for its owner; null when none waits. */
fun boardLine(s: FleetSession): String? = when (val n = questionsOf(s)) {
    0 -> null
    1 -> "1 question"
    else -> "$n questions"
}

/** How many questions for its owner stand on the board of [s], while someone keeps that: it needs its owner for them, once. */
fun boardAsks(s: FleetSession): Int = boardOf(s)?.takeIf { it.live }?.waiting ?: 0

/** How many sessions wait for their owner (the badge): each once, however much it wants. */
fun waitingSessions(snap: Snapshot): Int = snap.sessions.count { groupOf(it) != Group.Automated && stateGroup(it) == Group.NeedsInput }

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
