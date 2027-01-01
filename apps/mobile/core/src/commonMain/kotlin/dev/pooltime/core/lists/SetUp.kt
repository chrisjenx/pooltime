package dev.pooltime.core.lists

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.JsonPrimitive

/**
 * Setting an assistant up (#658): what the fleet server says of it, in the server's words, and the words
 * of the page to approve as `pooltime view` has them (`src/fleet/view/page/rows/setup.rs`).
 */

/** How much of an area an assistant may decide, as the server offers it. */
data class Level(val id: String, val name: String, /** What it then does, in a sentence. */ val does: String, /** The same in a few words. */ val brief: String) {
    /** How many of three dots it has. */
    val dots: Int get() = when (id) {
        "ask" -> 1
        "some" -> 2
        else -> 3
    }
}

/** Something an assistant's decisions fall under. */
data class Area(val id: String, val name: String, val offered: List<Level>, /** What holds at every level. */ val note: String = "", /** Where its list is now. */ val level: String = "ask") {
    fun at(level: String): Level? = offered.firstOrNull { it.id == level }
}

/** A step that work goes through. [beside]: what its name alone may not say, as that only the owner passes it. */
data class Step(val name: String, val beside: String)

/** The level it proposes for an area. */
data class Pick(val area: Area, val level: Level, val why: String, /** The owner had set it before. */ val kept: Boolean, /** A higher one that it suggests. */ val suggests: Level?)

data class Found(val title: String, val words: String, /** `#188`. */ val number: String)
data class Watched(val name: String, val why: String)

/** The page that an assistant proposes and its owner approves. */
data class SetUpPage(
    /** Just as it came: the yes is to this. */
    val raw: JsonObject,
    val how: String,
    val steps: List<Step>,
    /** What of the steps pooltime checks on GitHub. */
    val checked: String,
    val picks: List<Pick>,
    val from: String,
    val found: List<Found>,
    val watches: List<Watched>,
    val leaves: List<Watched>,
)

/** What there was when it looked. */
data class Looked(val github: Boolean, val issues: Long, val pulls: Long, val sessions: Long)

enum class SetUpState { Reading, Ready, Failed, Approved }

/** How far the set-up of an assistant is. */
data class SetUp(
    val state: SetUpState,
    /** Why it failed, or why it takes longer. */
    val why: String? = null,
    /** When it was started, by the server's clock (Unix ms). */
    val since: Long = 0,
    val looked: Looked? = null,
    /** With [SetUpState.Ready]; null there: something is on it that this app can't show, so it takes no yes. */
    val page: SetUpPage? = null,
    /** What the owner said is wrong with the page, until there is another. */
    val said: String? = null,
    /** The keys of all they said of its pages: each ends in the id it was sent under. */
    val told: List<String> = emptyList(),
)

internal fun areasOf(top: JsonObject): List<Area> = top.list("areas").mapNotNull { e ->
    val a = e as? JsonObject ?: return@mapNotNull null
    Area(
        a.text("area") ?: return@mapNotNull null, plain(a.text("name")),
        a.list("offered").mapNotNull { l -> (l as? JsonObject)?.let { Level(it.text("level") ?: return@mapNotNull null, plain(it.text("name")), it.text("does").orEmpty(), plain(it.text("brief"))) } },
        plain(a.text("note")), a.text("level") ?: "ask",
    )
}

/** `setup` of a list; null for one that wasn't set up. */
internal fun setUpOf(top: JsonObject, areas: List<Area>): SetUp? {
    val s = top["setup"] as? JsonObject ?: return null
    val state = when (s.text("state")) {
        "reading" -> SetUpState.Reading
        "failed" -> SetUpState.Failed
        "approved" -> SetUpState.Approved
        // What a newer server says takes no yes here either.
        else -> SetUpState.Ready
    }
    val told = (top["messages"] as? JsonObject).orEmpty().entries.sortedBy { it.key.drop(1).toLongOrNull() ?: 0 }.mapNotNull { it.value as? JsonObject }.filter { it.bool("of_page") == true }
    val said = told.lastOrNull { it.long("sorted_at") == null }
    return SetUp(
        state,
        why = s.text("why")?.let(::plain),
        since = s.long("started_at") ?: 0,
        looked = (s["looked"] as? JsonObject)?.let { Looked(it.bool("github") == true, it.long("issues") ?: 0, it.long("pulls") ?: 0, it.long("sessions") ?: 0) },
        page = (s["page"] as? JsonObject)?.takeIf { s.text("state") == "ready" }?.let { pageOf(it, areas) },
        said = said?.text("text"),
        told = told.mapNotNull { it.text("key") },
    )
}

private val TEXT = { e: JsonElement -> e is JsonPrimitive && e.isString }
private val FLAG = { e: JsonElement -> e is JsonPrimitive && e.booleanOrNull != null && !e.isString }
private val MANY = { e: JsonElement -> e is JsonArray }
private val SUGGESTS = mapOf("level" to TEXT, "does" to TEXT)
private val PAGE = mapOf("how" to TEXT, "stages" to MANY, "levels" to MANY, "from" to TEXT, "found" to MANY, "sessions" to MANY)
private val LEVEL = mapOf("area" to TEXT, "name" to TEXT, "level" to TEXT, "does" to TEXT, "why" to TEXT, "kept" to FLAG, "suggests" to { e -> e is JsonObject && e.isOf(SUGGESTS) })
private val STAGE = mapOf("name" to TEXT, "group" to TEXT, "check" to TEXT, "words" to FLAG, "kinds" to { e: JsonElement -> e is JsonArray && e.all(TEXT) }, "area" to TEXT)
private val FOUND = mapOf("title" to TEXT, "words" to TEXT, "link" to TEXT)
private val SESSION = mapOf("id" to TEXT, "name" to TEXT, "watch" to FLAG, "why" to TEXT)

/** It has nothing but what [known] says, each as it says. */
private fun JsonObject.isOf(known: Map<String, (JsonElement) -> Boolean>): Boolean = all { (k, v) -> v is JsonNull || known[k]?.invoke(v) == true }
private val GROUPS = setOf("waiting", "moving", "yours", "done")

/** Null where not all of it can be shown for what it is: a yes would go to something unseen. */
private fun pageOf(p: JsonObject, areas: List<Area>): SetUpPage? {
    fun each(name: String, known: Map<String, (JsonElement) -> Boolean>): List<JsonObject>? = (p[name] as? JsonArray)?.map { (it as? JsonObject)?.takeIf { o -> o.isOf(known) } ?: return null }
    if (!p.isOf(PAGE)) return null
    val stages = each("stages", STAGE) ?: return null
    val picks = (each("levels", LEVEL) ?: return null).map { l ->
        val area = areas.firstOrNull { it.id == l.text("area") } ?: return null
        val level = area.at(l.text("level") ?: return null) ?: return null
        // The words that it was shown with are those that the yes is to.
        if (l.text("does") != level.does) return null
        val suggests = l["suggests"]?.takeIf { it !is JsonNull }?.let { s -> area.at((s as? JsonObject)?.text("level") ?: return null) ?: return null }
        Pick(area, level, plain(l.text("why")), l.bool("kept") == true, suggests)
    }
    if (areas.isEmpty() || picks.map { it.area.id } != areas.map { it.id }) return null
    val found = each("found", FOUND) ?: return null
    val sessions = each("sessions", SESSION) ?: return null
    return SetUpPage(
        raw = p,
        how = plain(p.text("how")),
        steps = stages.map { s ->
            if (s.text("group") !in GROUPS) return null
            Step(plain(s.text("name")).ifEmpty { return null }, beside(s, areas) ?: return null)
        },
        checked = checked(stages),
        picks = picks,
        from = plain(p.text("from")),
        found = found.map { f ->
            val number = f.text("link")?.substringAfterLast('/')?.takeIf { n -> n.isNotEmpty() && n.all { it.isDigit() } }
            Found(plain(f.text("title")).ifEmpty { return null }, plain(f.text("words")), number?.let { "#$it" }.orEmpty())
        },
        watches = sessions.filter { it.bool("watch") == true }.map(::watched),
        leaves = sessions.filter { it.bool("watch") != true }.map(::watched),
    )
}

private fun watched(s: JsonObject) = Watched(plain(s.text("name")).ifEmpty { s.text("id").orEmpty().take(8) }, plain(s.text("why")))

/** Whether [text] has a word for the owner in it. */
private fun namesTheOwner(text: String): Boolean = text.lowercase().split(Regex("[^\\p{L}\\p{N}]+")).any { it.startsWith("you") || it.startsWith("owner") }

private fun beside(s: JsonObject, areas: List<Area>): String? {
    val name = plain(s.text("name")).lowercase()
    val yours = s.text("group") == "yours"
    val kinds = s.list("kinds").map { plain((it as? JsonPrimitive)?.contentOrNull ?: return null) }
    val whose = buildList {
        // `your look` says whose it is, where that is so.
        if (yours && !name.startsWith("your ")) add("you")
        if (!yours && namesTheOwner(name)) add("passes without you")
        if (s.bool("words") == true) add("also by what you write")
        s["area"]?.takeIf { it !is JsonNull }?.let { a ->
            val area = areas.firstOrNull { it.id == (a as? JsonPrimitive)?.contentOrNull } ?: return null
            add("unless “${area.name}” lets it")
        }
    }.joinToString(", ")
    return listOf(if (kinds.isEmpty()) "" else "only ${kinds.joinToString(", ")}", whose).filter { it.isNotEmpty() }.joinToString("; ")
}

/** What of the steps something checks, in the page's words: the names are the assistant's, and can say that of any. */
private fun checked(stages: List<JsonObject>): String {
    val checks = stages.mapNotNull { s ->
        when (s.text("check") ?: return@mapNotNull null) {
            "pr-checks" -> "checks green"
            "pr-merged" -> "merged"
            "issue-closed" -> "issue closed"
            "in-release" -> "released"
            else -> "a script of yours"
        }
    }.fold(listOf<String>()) { all, c -> if (all.lastOrNull() == c) all else all + c }
    val word = stages.any { it.text("group") != "yours" && it.text("check") == null }
    val yours = stages.any { it.text("group") == "yours" }
    val rest = if (word && yours) "a session's word, or yours" else if (word) "a session's word" else if (yours) "your word" else ""
    return when {
        checks.isEmpty() -> "Nothing is checked on GitHub: it takes $rest"
        rest.isEmpty() -> "Checked on GitHub: ${checks.joinToString(", ")}"
        else -> "Checked on GitHub: ${checks.joinToString(", ")}; else $rest"
    }
}

/** What the assistant says of a level, without a `because` of its own. */
fun reason(why: String): String = (if (why.startsWith("because ", ignoreCase = true)) why.drop(8) else why).trimEnd('.').trim()

/** Something that is missing for an assistant, in the server's words: what and why, then the one thing to do. */
data class Missing(val what: String, /** Nothing can start while it is missing. */ val stops: Boolean, val says: String, val todo: String?)

/** What a start would do, as the server looked it up (`POST /assistants/check`). */
data class Checked(
    val profile: String?,
    val machine: String?,
    /** `online, has the repository`. */
    val says: String,
    val missing: List<Missing>,
    /** What a start does first on the machine: it goes with the yes just as it came. */
    val prepare: JsonObject?,
    /** Those that could run it, each with what is said of it. */
    val machines: List<Pair<String, String>>,
    /** How much is open on the list of an assistant that was turned off. */
    val before: Long?,
    /** The repository has to be brought there first. */
    val gets: Boolean,
) {
    val stop: Missing? get() = missing.firstOrNull { it.stops }

    fun has(what: String): Missing? = missing.firstOrNull { it.what == what }
}

fun parseChecked(text: String): Checked {
    val v = root(text)
    val prepare = v["prepare"]?.takeIf { it !is JsonNull }
    val missing = v.list("missing").map { e ->
        val m = e as? JsonObject
        // What this app can't tell stops too.
        Missing(plain(m?.text("what")), m?.bool("stops") ?: true, plain(m?.text("says")), m?.text("todo")?.let(::plain)?.ifEmpty { null })
    }
    val is_ = Checked(
        v.text("profile"), v.text("machine"), plain(v.text("says")), missing, prepare as? JsonObject,
        v.list("machines").mapNotNull { m -> (m as? JsonObject)?.let { (it.text("name") ?: return@mapNotNull null) to plain(it.text("says")) } },
        (v["before"] as? JsonObject)?.long("open"),
        gets = v.bool("has") == false,
    )
    val shown = if (prepare == null) is_.has("trust") == null else prepare is JsonObject && is_.showsAll(prepare)
    if (shown || is_.stop != null) return is_
    return is_.copy(missing = is_.missing + Missing("newer", true, "A start would do something that this app can't show you.", "Update the app."))
}

/** Whether the screen says all that a start would do first. */
private fun Checked.showsAll(p: JsonObject): Boolean {
    val trust = p["trust"]?.takeIf { it !is JsonNull }
    val folder = p.text("trust")
    val trusts = if (trust == null) has("trust") == null else folder != null && has("trust")?.says?.contains("the folder $folder ") == true
    val plugin = p["plugin"]?.let { p.bool("plugin") ?: return false } == true
    return p.keys.all { it == "trust" || it == "plugin" } && trusts && plugin == (has("plugin") != null)
}

private val PROJECT = Regex("[a-z0-9][a-z0-9-]{0,99}/[a-z0-9_][a-z0-9._-]{0,99}")
private val REMOTE = Regex("github\\.com[:/]([a-z0-9-]+/[a-z0-9._-]+)")

/** Whether [project] is `owner/repo` as on GitHub. */
fun isProject(project: String): Boolean = PROJECT.matches(project) && !project.endsWith(".git")

/** What was typed or pasted, as `owner/repo` on GitHub. */
fun typedProject(text: String): String? {
    val t = text.trim().lowercase()
    return (REMOTE.find(t)?.groupValues?.get(1)?.removeSuffix(".git") ?: t).takeIf(::isProject)
}
