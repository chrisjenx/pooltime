package dev.pooltime.core.transcript

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/**
 * One piece of background work a session started, as its transcript tells it: a background shell,
 * a subagent, a monitor, a workflow or an MCP call Claude Code moved to the background. [status] is
 * what the transcript last said (a start, a `<task-notification>`, a `TaskStop`, a resume); work
 * with no report yet is [TaskStatus.Running].
 */
data class BackgroundItem(
    /** The call that started it, or the notification's row when its start is not in view. */
    val key: String,
    val taskId: String?,
    val kind: WorkKind,
    /** What it is: the description, the command or the MCP tool. */
    val title: String,
    val status: TaskStatus,
    val startedAt: String?,
    val endedAt: String?,
    /** Claude Code's one line when it reported (`Background command "…" completed (exit code 0)`). */
    val summary: String?,
    /** What it returned, as the transcript has it (a subagent's answer, an MCP call's JSON). */
    val result: String?,
    /** The last output a `BashOutput` / `TaskOutput` read. */
    val output: String?,
    val outputFile: String?,
    val call: ToolCall,
)

/** The background work in [items], newest first, one per task (its latest state). */
fun backgroundWork(items: List<Item>): List<BackgroundItem> {
    val seen = HashSet<String>()
    val out = ArrayList<BackgroundItem>()
    for (item in items.asReversed()) {
        val call = (item as? Item.Tool)?.call ?: continue
        val task = call.task ?: continue
        // A notification whose start is out of view repeats for a monitor's events: keep the latest.
        if (task.id != null && !seen.add(task.id)) continue
        out += BackgroundItem(
            key = item.key,
            taskId = task.id,
            kind = call.workKind,
            title = titleOf(call),
            status = task.status,
            startedAt = call.startedAt,
            endedAt = task.endedAt,
            summary = task.summary,
            result = task.result,
            output = task.output,
            outputFile = task.outputFile,
            call = call,
        )
    }
    return out
}

/** How many of [work] still run. */
fun runningCount(work: List<BackgroundItem>): Int = work.count { it.status == TaskStatus.Running }

private val QUOTED = Regex(""""([^"]+)"""")
private val MCP_TOOL = Regex("""\(([\w.-]+/[\w.-]+)\)""")

/** A short name for the work [call] started. */
fun titleOf(call: ToolCall): String {
    if (call.name == NOTIFICATION_TOOL) {
        val s = call.task?.summary.orEmpty()
        return QUOTED.find(s)?.groupValues?.get(1)
            ?: MCP_TOOL.find(s)?.groupValues?.get(1)
            ?: s.ifBlank { call.task?.id.orEmpty() }
    }
    return when {
        call.kind == ToolKind.Mcp -> call.name.removePrefix("mcp__").replace("__", "/")
        call.name == "Monitor" || call.name == "Workflow" -> call.str("description").ifBlank { call.str("command").lineSequence().firstOrNull().orEmpty() }
        else -> call.summary
    }.ifBlank { call.shortName }
}

/**
 * A task's result split for showing: [fields] pretty-printed JSON (without the tail), and [tail]
 * the output lines an MCP task returned in a `tail` array. [text] is the result as it came when
 * it is not a JSON object.
 */
data class ResultView(val fields: String?, val tail: List<String>, val text: String?)

private val pretty = Json { prettyPrint = true }

/** [result] as [ResultView]: a JSON object pretty-printed with its `tail` lines apart. */
fun resultView(result: String): ResultView {
    val t = result.trim()
    val obj = if (t.startsWith("{") && t.endsWith("}")) runCatching { Json.parseToJsonElement(t) as? JsonObject }.getOrNull() else null
    if (obj == null) return ResultView(null, emptyList(), result)
    val tail = (obj["tail"] as? JsonArray)?.mapNotNull { (it as? JsonPrimitive)?.contentOrNull }
    val rest = if (tail != null) JsonObject(obj - "tail") else obj
    val fields = if (rest.isEmpty()) null else pretty.encodeToString(JsonObject.serializer(), rest)
    return ResultView(fields, tail.orEmpty(), null)
}
