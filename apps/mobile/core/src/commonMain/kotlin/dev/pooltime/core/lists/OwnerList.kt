package dev.pooltime.core.lists

import dev.pooltime.core.board.Asker
import dev.pooltime.core.board.BoardOption
import dev.pooltime.core.board.BoardPicture
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.Said
import dev.pooltime.core.proto.FleetJson
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.longOrNull

/** Which assistants' lists there are, without what is on them (`GET /lists`). */
data class ListHead(
    val id: String,
    val rev: Long,
    /** How far its set-up is: that can change with time alone. */
    val setUp: String = "",
    /** [OwnerList.sessions]. */
    val sessions: List<String>? = null,
)

/** Whether an assistant works, as its owner set it (`list::Running`). */
enum class Running { SettingUp, On, Paused, Off }

/** Where a request stands (`list::stands::Place`). */
enum class Place {
    /** It should move, and nothing moves it. */
    Still,

    /** At a stage of the project's ([Wanted.stage]), or in work where no stage says more. */
    InWork,

    /** It waits for its owner's answer. */
    Waits,
    NotStarted,

    /** The assistant came across it by itself, and nobody is on it. */
    Found,
    Done,
}

/** Something the owner asked for, and how far it is. */
data class Wanted(
    /** `R12`. */
    val id: String,
    val title: String,
    /** The owner's own words. */
    val words: String,
    val place: Place,
    /** The project's name for where it is; empty where no stage says. */
    val stage: String,
    /** What happens with it, in a line. */
    val line: String,
    /** Since when it is so, by the server's clock (Unix ms). */
    val since: Long,
    /** The request it is a part of. */
    val parent: String? = null,
    /** The sessions on it. */
    val who: List<Asker> = emptyList(),
    /** Its pull requests and other links. */
    val links: List<String> = emptyList(),
)

/** A question of the assistant's own. */
data class ListQuestion(
    /** As the app shows a question anywhere. */
    val question: BoardQuestion,
    /** All of it that an answer is to, as the server sent it: an answer says that this was shown. */
    val shown: JsonObject,
    /** What it leads to can't be undone. */
    val forGood: Boolean = false,
    /** The session whose machine has the picture at each path; the assistant's own where there is none. */
    val picturesOf: Map<String, String> = emptyMap(),
    /** The request it is about (`R12`). */
    val about: String? = null,
)

/** An assistant's list, as far as the app shows it. */
data class OwnerList(
    val id: String,
    val profile: String,
    val project: String,
    val rev: Long,
    /** What the owner calls the project. */
    val title: String,
    /** The assistant's session. */
    val assistant: String?,
    val running: Running,
    /** The server's clock when it was read (Unix ms). */
    val now: Long,
    /** The project's stages, in their order. */
    val stages: List<String>,
    /** In the order they were asked for. */
    val wanted: List<Wanted>,
    /** Those that wait, the oldest first. */
    val questions: List<ListQuestion>,
    /** How many of its questions this app can't show. */
    val unread: Int = 0,
    /** How it was set up, or is now. */
    val setUp: SetUp? = null,
    /** What its decisions fall under, with the levels there are. */
    val areas: List<Area> = emptyList(),
    /** The sessions that are its, which only the server's overview of the lists says: null from an older server. */
    val sessions: List<String>? = null,
) {
    /** What is under way: first what stands still, then by the project's stages; within one, as it was asked for. */
    val inWork: List<Wanted> by lazy {
        val at = stages.withIndex().associate { (i, s) -> s to i }
        wanted.filter { it.parent == null && (it.place == Place.Still || it.place == Place.InWork) }
            .sortedWith(compareBy({ it.place != Place.Still }, { at[it.stage] ?: Int.MAX_VALUE }))
    }

    fun at(place: Place): List<Wanted> = wanted.filter { it.parent == null && it.place == place }

    /** The parts of request [id]. */
    fun parts(id: String): List<Wanted> = wanted.filter { it.parent == id }

    /** The open question [id] (`Q7`). */
    fun question(id: String): ListQuestion? = questions.firstOrNull { it.question.id == id }
}

/** A list can't be shown; [message] says why, for people and with nothing of the list. */
class ListUnreadable(message: String) : Exception(message)

/** What an answer to a question is to (`Question::asks`). */
private val ASKS = setOf("text", "options", "pick", "why", "detail", "pictures", "run", "for_good", "request", "stage", "yes", "areas", "rule")

fun parseHeads(text: String): List<ListHead> = (root(text)["lists"] as? JsonArray).orEmpty().mapNotNull { e ->
    val o = e as? JsonObject ?: return@mapNotNull null
    val s = o["setup"] as? JsonObject
    ListHead(o.text("id") ?: return@mapNotNull null, o.long("rev") ?: 0, s?.let { "${it.text("state")} ${it.text("why")}" }.orEmpty(), (o["sessions"] as? JsonArray)?.mapNotNull { (it as? JsonPrimitive)?.contentOrNull })
}

/**
 * The list in [text], read as far as it goes: unknown fields are ignored, and one thing that can't be
 * read hides nothing else ([OwnerList.unread]).
 */
fun parseList(text: String): OwnerList {
    val top = root(text)
    val about = top["about"] as? JsonObject ?: throw ListUnreadable("the list is not readable")
    val wanted = top.numbered("requests").mapNotNull { (id, r) -> wantedOf(id, r) }
    val of = wanted.associateBy { it.id }
    val open = top.numbered("questions").filter { (_, q) -> q.bool("open") == true }
    val areas = areasOf(top)
    val questions = open.mapNotNull { (id, q) -> questionOf(id, q, of) }.sortedBy { it.question.at ?: Long.MAX_VALUE }
    return OwnerList(
        id = top.text("id") ?: throw ListUnreadable("the list is not readable"),
        profile = top.text("profile").orEmpty(),
        project = top.text("project").orEmpty(),
        rev = top.long("rev") ?: 0,
        title = plain(about.text("title")).ifEmpty { top.text("project")?.substringAfterLast('/').orEmpty() }.ifEmpty { "assistant" },
        assistant = about.text("assistant"),
        running = when (about.text("running")) {
            "on" -> Running.On
            "paused" -> Running.Paused
            "off" -> Running.Off
            else -> Running.SettingUp
        },
        now = top.long("now") ?: 0,
        stages = about.list("stages").mapNotNull { (it as? JsonObject)?.text("name") },
        wanted = wanted,
        questions = questions,
        unread = open.size - questions.size,
        setUp = setUpOf(top, areas),
        areas = areas,
    )
}

internal fun root(text: String): JsonObject =
    runCatching { FleetJson.parseToJsonElement(text) as? JsonObject }.getOrNull() ?: throw ListUnreadable("the list is not readable")

private fun wantedOf(id: String, r: JsonObject): Wanted? {
    val stands = r["stands"] as? JsonObject
    val at = r["stage"] as? JsonObject
    val place = when (stands?.text("at")) {
        "still" -> Place.Still
        "stage", "in_work", "closing" -> Place.InWork
        "waits" -> Place.Waits
        "not_started" -> Place.NotStarted
        "found" -> Place.Found
        "done" -> Place.Done
        // An older server says only the stage.
        else -> when {
            r["closed_at"] is JsonPrimitive -> Place.Done
            at?.text("group") == "waiting" -> if (r.text("own") != null) Place.Found else Place.NotStarted
            else -> Place.InWork
        }
    }
    return Wanted(
        id = id,
        title = plain(r.text("title")).ifEmpty { return null },
        words = r.text("words").orEmpty(),
        place = place,
        stage = plain(stands?.text("stage") ?: at?.text("name")),
        line = plain(stands?.text("line") ?: r.text("line")),
        since = stands?.long("since") ?: r.long("closed_at") ?: r.long("line_at") ?: r.long("asked_at") ?: 0,
        parent = r.long("parent")?.let { "R$it" },
        who = r.list("who").mapNotNull { w -> (w as? JsonObject)?.let { Asker(plain(it.text("name")), it.text("id") ?: return@mapNotNull null) } },
        links = r.list("links").mapNotNull { (it as? JsonPrimitive)?.contentOrNull },
    )
}

/** [of]: what was asked for, by id: who is on it, and the owner's own words for it. */
private fun questionOf(id: String, q: JsonObject, of: Map<String, Wanted>): ListQuestion? {
    val pick = q.long("pick")?.toInt()
    val about = q.long("request")?.let { "R$it" }
    val pictures = q.list("pictures").mapNotNull { it as? JsonObject }
    val options = q.list("options").mapIndexed { i, e ->
        val o = e as? JsonObject
        // An answer names its option by its place: one that can't be shown leaves none of them to pick.
        BoardOption(o?.text("label")?.ifBlank { null } ?: return null, pick = i + 1 == pick, description = o.text("text").orEmpty(), number = i + 1)
    }
    val run = q["run"] as? JsonObject
    val detail = listOfNotNull(q.text("detail")?.ifBlank { null }, run?.let { "To run on ${it.text("on").orEmpty()}:\n\n${fenced(it.text("text").orEmpty())}" })
    return ListQuestion(
        question = BoardQuestion(
            id = id,
            text = q.text("text")?.ifBlank { null } ?: return null,
            detail = detail.joinToString("\n\n"),
            why = q.text("why").orEmpty(),
            at = q.long("at"),
            from = of[about]?.who?.firstOrNull(),
            said = listOfNotNull(of[about]?.words?.ifBlank { null }?.let { Said(it) }),
            options = options,
            pictures = pictures.mapNotNull { p -> BoardPicture(p.text("path")?.ifBlank { null } ?: return@mapNotNull null, p.text("caption").orEmpty()) },
        ),
        shown = JsonObject(q.filterKeys { it in ASKS }),
        forGood = q.bool("for_good") == true,
        picturesOf = pictures.mapNotNull { p -> p.text("session")?.let { s -> p.text("path")?.let { it to s } } }.toMap(),
        about = about,
    )
}

/** [text] as a block of code that nothing in it ends. */
private fun fenced(text: String): String {
    val longest = Regex("`+").findAll(text).maxOfOrNull { it.value.length } ?: 0
    val fence = "`".repeat(maxOf(3, longest + 1))
    return "$fence\n$text\n$fence"
}

/** Shows nothing itself, or only a blank that isn't a space: as the server's `proto::hides`, and the halves of its marks beyond 16 bits. */
private fun hides(c: Char): Boolean = c.code.let {
    it == 0xAD || it == 0x61C || it == 0x180E || it in 0x200B..0x200F || it in 0x2028..0x202E || it in 0x2060..0x206F || it == 0xFEFF ||
        it == 0x115F || it == 0x1160 || it == 0x2800 || it == 0x3164 || it == 0xFFA0 || it == 0xDB40
}

/** On one line, without what can't be seen. */
internal fun plain(text: String?): String {
    val t = text.orEmpty()
    val out = StringBuilder(t.length)
    for ((i, c) in t.withIndex()) {
        val joins = c == JOINER && t.getOrNull(i - 1)?.let(::inEmoji) == true && t.getOrNull(i + 1)?.let(::inEmoji) == true
        // A mark beyond 16 bits goes with both its halves.
        val half = c.isLowSurrogate() && t.getOrNull(i - 1) == MARKS
        out.append(if (half || !joins && (c.isISOControl() || c.isWhitespace() || hides(c))) ' ' else c)
    }
    return out.split(' ').filter { it.isNotEmpty() }.joinToString(" ")
}

/** Makes one emoji of two: 👩 and 💻 are 👩‍💻. */
private const val JOINER = '\u200D'
private const val MARKS = '\uDB40'

/** Part of an emoji: half of one beyond 16 bits, a sign, or what makes a sign one. */
private fun inEmoji(c: Char): Boolean = c != MARKS && c.isSurrogate() || c.code in 0x2190..0x27FF || c.code in 0x2900..0x2BFF || c.code == 0xFE0F

/** `{"R1": {…}, "R12": {…}}` by their numbers. */
private fun JsonObject.numbered(name: String): List<Pair<String, JsonObject>> = (this[name] as? JsonObject).orEmpty()
    .mapNotNull { (k, v) -> (v as? JsonObject)?.let { k to it } }.sortedBy { (k, _) -> k.drop(1).toLongOrNull() ?: Long.MAX_VALUE }

internal fun JsonObject.text(name: String): String? = (this[name] as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull
internal fun JsonObject.long(name: String): Long? = (this[name] as? JsonPrimitive)?.takeIf { !it.isString }?.longOrNull
internal fun JsonObject.bool(name: String): Boolean? = (this[name] as? JsonPrimitive)?.booleanOrNull
internal fun JsonObject.list(name: String): List<JsonElement> = (this[name] as? JsonArray).orEmpty()
