package dev.pooltime.core.transcript

import dev.pooltime.core.proto.Block
import dev.pooltime.core.proto.TranscriptEntry
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull

/** What a transcript shows, one row each, keyed stably for lazy lists. */
sealed interface Item {
    val key: String

    data class UserText(override val key: String, val text: String, val images: Int, val at: String?) : Item
    data class AssistantText(override val key: String, val text: String, val truncated: Boolean) : Item
    data class Thinking(override val key: String, val text: String) : Item
    data class Tool(override val key: String, val call: ToolCall) : Item
}

enum class ToolKind {
    Bash, Read, Edit, MultiEdit, Write, NotebookEdit, Grep, Glob, WebFetch, WebSearch, TodoWrite,
    Agent, AskUserQuestion, ExitPlanMode, Skill, Mcp, Other;

    companion object {
        fun of(name: String): ToolKind = when {
            name == "Task" -> Agent
            name.startsWith("mcp__") -> Mcp
            else -> entries.firstOrNull { it.name == name && it != Mcp && it != Other } ?: Other
        }
    }
}

data class ToolResult(val text: String, val isError: Boolean, val images: Int, val agentId: String?, val truncated: Boolean)

/** A tool call with its result once it has one (null while it runs). */
data class ToolCall(
    val id: String,
    val name: String,
    val input: JsonObject,
    val result: ToolResult?,
    val truncated: Boolean = false,
) {
    val kind: ToolKind get() = ToolKind.of(name)
    val running: Boolean get() = result == null

    fun str(key: String): String = (input[key] as? JsonPrimitive)?.contentOrNull ?: ""

    /** The tool's short name (`mcp__server__tool` → `tool`). */
    val shortName: String get() = name.substringAfterLast("__")

    /** One line saying what the call does, like the terminal view's peek. */
    val summary: String
        get() = when (kind) {
            ToolKind.Bash -> str("description").ifBlank { str("command").lineSequence().firstOrNull().orEmpty() }
            ToolKind.Read, ToolKind.Edit, ToolKind.MultiEdit, ToolKind.Write -> basename(str("file_path"))
            ToolKind.NotebookEdit -> basename(str("notebook_path"))
            ToolKind.Grep, ToolKind.Glob -> str("pattern")
            ToolKind.WebFetch -> str("url")
            ToolKind.WebSearch -> str("query")
            ToolKind.Agent -> str("description")
            ToolKind.Skill -> str("skill")
            ToolKind.AskUserQuestion -> questionsOf(input).firstOrNull()?.question.orEmpty()
            ToolKind.ExitPlanMode -> "Plan ready for review"
            ToolKind.TodoWrite -> todosOf(input).let { t -> "${t.count { it.status == "completed" }}/${t.size} done" }
            else -> ""
        }.trim()
}

fun basename(path: String): String = path.trimEnd('/').substringAfterLast('/')

/**
 * Rows for [entries] (one thread: the session's, or one subagent's): text, thinking and tool calls,
 * each call paired with its result wherever that result sits.
 */
fun buildItems(entries: List<TranscriptEntry>): List<Item> {
    val results = HashMap<String, ToolResult>()
    for (e in entries) for (b in e.blocks) {
        if (b.type == Block.TOOL_RESULT && b.toolUseId.isNotEmpty()) {
            results[b.toolUseId] = ToolResult(b.text, b.isError, b.images, b.agentId, b.truncated)
        }
    }
    val out = ArrayList<Item>(entries.size)
    for (e in entries) {
        val base = e.uuid.ifEmpty { "o${e.offset}" }
        val images = e.blocks.count { it.type == Block.IMAGE }
        var imagesShown = false
        e.blocks.forEachIndexed { i, b ->
            val key = "$base:$i"
            when (b.type) {
                Block.TEXT -> if (b.text.isNotBlank()) {
                    out += if (e.role == "user") {
                        imagesShown = true
                        Item.UserText(key, b.text, images, e.at)
                    } else {
                        Item.AssistantText(key, b.text, b.truncated)
                    }
                }
                Block.THINKING -> if (b.text.isNotBlank()) out += Item.Thinking(key, b.text)
                Block.TOOL_USE -> out += Item.Tool(
                    key,
                    ToolCall(b.id, b.name, (b.input as? JsonObject) ?: JsonObject(emptyMap()), results[b.id], b.truncated),
                )
            }
        }
        if (images > 0 && !imagesShown && e.role == "user") out += Item.UserText("$base:img", "", images, e.at)
    }
    return out
}

// --- AskUserQuestion ---

data class QuestionOption(val label: String, val description: String?, val recommended: Boolean)

data class Question(val question: String, val header: String?, val multiSelect: Boolean, val options: List<QuestionOption>)

private fun JsonElement?.str(key: String): String? = ((this as? JsonObject)?.get(key) as? JsonPrimitive)?.contentOrNull

/** The questions of an `AskUserQuestion` call; recommended options first. */
fun questionsOf(input: JsonObject): List<Question> =
    (input["questions"] as? JsonArray).orEmpty().map { q ->
        val opts = ((q as? JsonObject)?.get("options") as? JsonArray).orEmpty().map { o ->
            val label = o.str("label").orEmpty()
            QuestionOption(label, o.str("description"), label.contains("(Recommended)", ignoreCase = true))
        }
        val multi = ((q as? JsonObject)?.get("multiSelect") as? JsonPrimitive)?.booleanOrNull
            ?: ((q as? JsonObject)?.get("multi_select") as? JsonPrimitive)?.booleanOrNull
            ?: false
        Question(q.str("question").orEmpty(), q.str("header"), multi, opts.sortedByDescending { it.recommended })
    }

/**
 * The reply that answers [questions]: for each question its chosen labels (or the free text typed
 * as "Other"), one line per question, prefixed with its header when there are several.
 */
fun answerText(questions: List<Question>, chosen: Map<Int, Set<String>>, other: Map<Int, String>): String =
    questions.mapIndexedNotNull { i, q ->
        val picks = q.options.map { it.label }.filter { it in chosen[i].orEmpty() }
        val free = other[i]?.trim().orEmpty()
        val answer = (picks + listOfNotNull(free.ifEmpty { null })).joinToString(", ")
        if (answer.isEmpty()) null
        else if (questions.size == 1) answer
        else "${q.header?.takeIf { it.isNotBlank() } ?: q.question}: $answer"
    }.joinToString("\n")

/** The newest `AskUserQuestion` still waiting for an answer, if any. */
fun openQuestion(items: List<Item>): ToolCall? =
    items.lastOrNull { it is Item.Tool && it.call.kind == ToolKind.AskUserQuestion }
        ?.let { (it as Item.Tool).call }
        ?.takeIf { it.running }

/** The newest `ExitPlanMode` still waiting for approval, if any. */
fun openPlan(items: List<Item>): ToolCall? =
    items.lastOrNull { it is Item.Tool && it.call.kind == ToolKind.ExitPlanMode }
        ?.let { (it as Item.Tool).call }
        ?.takeIf { it.running }

// --- TodoWrite ---

data class Todo(val content: String, val status: String, val activeForm: String?)

fun todosOf(input: JsonObject): List<Todo> =
    (input["todos"] as? JsonArray).orEmpty().map { t ->
        Todo(t.str("content").orEmpty(), t.str("status").orEmpty(), t.str("activeForm"))
    }

// --- Edits ---

enum class DiffOp { Same, Add, Del }

data class DiffLine(val op: DiffOp, val text: String)

/** A line diff of [old] → [new] (LCS); very long inputs fall back to all-removed, all-added. */
fun lineDiff(old: String, new: String, maxLines: Int = 400): List<DiffLine> {
    val a = if (old.isEmpty()) emptyList() else old.lines()
    val b = if (new.isEmpty()) emptyList() else new.lines()
    if (a.size > maxLines || b.size > maxLines) {
        return a.map { DiffLine(DiffOp.Del, it) } + b.map { DiffLine(DiffOp.Add, it) }
    }
    val lcs = Array(a.size + 1) { IntArray(b.size + 1) }
    for (i in a.indices.reversed()) for (j in b.indices.reversed()) {
        lcs[i][j] = if (a[i] == b[j]) lcs[i + 1][j + 1] + 1 else maxOf(lcs[i + 1][j], lcs[i][j + 1])
    }
    val out = ArrayList<DiffLine>()
    var i = 0
    var j = 0
    while (i < a.size && j < b.size) {
        when {
            a[i] == b[j] -> { out += DiffLine(DiffOp.Same, a[i]); i++; j++ }
            lcs[i + 1][j] >= lcs[i][j + 1] -> out += DiffLine(DiffOp.Del, a[i++])
            else -> out += DiffLine(DiffOp.Add, b[j++])
        }
    }
    while (i < a.size) out += DiffLine(DiffOp.Del, a[i++])
    while (j < b.size) out += DiffLine(DiffOp.Add, b[j++])
    return out
}

/** The (old, new) pairs an Edit, MultiEdit or Write call makes. */
fun editsOf(call: ToolCall): List<Pair<String, String>> = when (call.kind) {
    ToolKind.Edit -> listOf(call.str("old_string") to call.str("new_string"))
    ToolKind.MultiEdit -> (call.input["edits"] as? JsonArray).orEmpty().map { it.str("old_string").orEmpty() to it.str("new_string").orEmpty() }
    ToolKind.Write -> listOf("" to call.str("content"))
    else -> emptyList()
}

// --- Links ---

private val IMAGE_EXT = setOf("png", "jpg", "jpeg", "gif", "webp")

/** What a linked file is, by extension, for picking a viewer. */
enum class FileKind { Image, Pdf, Markdown, Html, Text }

fun fileKind(path: String): FileKind = when (path.substringAfterLast('.', "").lowercase()) {
    in IMAGE_EXT -> FileKind.Image
    "pdf" -> FileKind.Pdf
    "md", "markdown" -> FileKind.Markdown
    "html", "htm" -> FileKind.Html
    else -> FileKind.Text
}

private val PATH_RE = Regex("""(?:file://)?(/(?:[\w.@+-]+/)*[\w.@+-]+\.[A-Za-z0-9]{1,8})""")

/** Absolute file paths (with an extension) and `file://` links in [text], as ranges and paths. */
fun fileLinks(text: String): List<Pair<IntRange, String>> =
    PATH_RE.findAll(text).mapNotNull { m ->
        val before = if (m.range.first > 0) text[m.range.first - 1] else ' '
        // Not part of a URL (https://host/a.png) or a relative path (src/a.rs).
        if (before.isLetterOrDigit() || before == '/' || before == ':' || before == '.') null
        else m.range to m.groupValues[1].replace("%20", " ")
    }.toList()
