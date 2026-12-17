package dev.pooltime.core.transcript

import dev.pooltime.core.proto.Block
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlin.time.ExperimentalTime
import kotlin.time.Instant

/**
 * User-role text that Claude Code (the harness) wrote, not the user: background task notifications,
 * system reminders, slash command echoes and their output, interrupt markers and messages from
 * other agents. [parseUserText] splits a user text block into these and the user's own words, so
 * the transcript shows only the latter as "you said" bubbles.
 */
sealed interface UserPart {
    /** The user's own words. */
    data class Plain(val text: String) : UserPart

    /** `<task-notification>`: a background task (shell, subagent, monitor, workflow, MCP task) ended or changed. */
    data class TaskNotice(
        val taskId: String?,
        val toolUseId: String?,
        val status: String?,
        val summary: String?,
        val result: String?,
        val outputFile: String?,
        /** What a monitor saw (`<event>`): a monitor reports each event while it keeps running. */
        val event: String? = null,
        /** The notification was cut short (the agent caps long rows): its last field is partial. */
        val truncated: Boolean = false,
    ) : UserPart

    /** `<system-reminder>`: context the harness gave the model. */
    data class Reminder(val text: String) : UserPart

    /** A slash command the user ran: `/name args`. */
    data class Command(val name: String, val args: String) : UserPart

    /** What a local slash command printed (`<local-command-stdout>` / `-stderr`). */
    data class CommandOutput(val text: String, val error: Boolean) : UserPart

    /** `[Request interrupted by user…]`. */
    data class Interrupted(val text: String) : UserPart

    /** A message from another agent (a teammate, SendMessage). */
    data class AgentMessage(val from: String?, val text: String) : UserPart
}

private val TAG_RE = Regex(
    """<(task-notification|system-reminder|command-name|command-message|command-args|local-command-stdout|local-command-stderr|local-command-caveat|agent-message|teammate-message)(\s[^>]*)?>([\s\S]*?)</\1>""",
)
private val ATTR_RE = Regex("""([\w-]+)\s*=\s*"([^"]*)"""")
/** Exactly a command's `<command-message>`, `<command-name>` and `<command-args>`, in any order. */
private val COMMAND_BLOCK_RE = Regex(
    """(?:\s*<(command-message|command-name|command-args)>[^<]*</\1>){3}\s*""",
)

/** Terminal escape sequences (colours, cursor moves) a local command printed. */
private val ANSI_RE = Regex("""\u001B(?:\[[0-?]*[ -/]*[@-~]|][^\u0007\u001B]*(?:\u0007|\u001B\\)|[@-Z\\-_])""")

private fun plainOutput(s: String): String = s.replace(ANSI_RE, "").trim()

private val INTERRUPTED_RE = Regex("""^\[Request interrupted by user[^\]]*]\s*$""")

private fun inner(xml: String, tag: String): String? =
    Regex("""<$tag>([\s\S]*?)</$tag>""").find(xml)?.groupValues?.get(1)?.trim()?.takeIf { it.isNotEmpty() }

/** [inner], or for a notification cut short, the tag's text up to the cut. */
private fun innerOrRest(xml: String, tag: String): String? =
    inner(xml, tag) ?: xml.indexOf("<$tag>").takeIf { it >= 0 }?.let { i ->
        xml.substring(i + tag.length + 2).trimEnd().removeSuffix("…").trim().takeIf { it.isNotEmpty() }
    }

private fun taskNotice(body: String, truncated: Boolean = false): UserPart.TaskNotice {
    val field = if (truncated) ::innerOrRest else ::inner
    return UserPart.TaskNotice(
        taskId = field(body, "task-id"),
        toolUseId = field(body, "tool-use-id"),
        status = field(body, "status")?.lowercase(),
        summary = field(body, "summary"),
        result = field(body, "result"),
        outputFile = field(body, "output-file"),
        event = field(body, "event"),
        truncated = truncated,
    )
}

private const val NOTICE_OPEN = "<task-notification>"

/** A preamble line the harness may put before a notification is short; longer text is the user's. */
private const val MAX_PREAMBLE = 300

/** Who wrote a user row: the harness, a person, or unknown (a transcript that doesn't say). */
enum class Author { Harness, Person, Unknown }

private val PERSON_ORIGINS = setOf("human", "user", "typed", "prompt", "person")

/** `promptSource` values that name the harness, not a person. */
private val HARNESS_SOURCES = setOf("system", "harness", "task-notification")

/**
 * The author of [e] (a user row): what Claude Code recorded (`isMeta`, `origin.kind`,
 * `promptSource`); [Author.Unknown] when it recorded nothing.
 */
fun authorOf(e: dev.pooltime.core.proto.TranscriptEntry): Author = when {
    e.meta -> Author.Harness
    e.origin != null -> if (e.origin.lowercase() in PERSON_ORIGINS) Author.Person else Author.Harness
    e.promptSource != null -> if (e.promptSource.lowercase() in HARNESS_SOURCES) Author.Harness else Author.Person
    else -> Author.Unknown
}

/**
 * [text] (one user text block) as the user's words and the harness's parts, in order, by [author]:
 * - [Author.Harness]: every harness tag is read, and a short line before a notification dropped.
 * - [Author.Person]: the text as typed, tags and all; only a block that is nothing but one
 *   `<system-reminder>` (which Claude Code adds as a block of its own) is the harness's.
 * - [Author.Unknown]: the harness's only when the whole block is harness parts (or the interrupt
 *   line); anything else is the person's words, verbatim.
 */
fun parseUserText(text: String, author: Author = Author.Harness): List<UserPart> = when (author) {
    Author.Harness -> parseHarness(text, dropPreamble = true)
    Author.Person -> {
        val t = text.trim()
        val single = t.startsWith("<system-reminder>") && t.endsWith("</system-reminder>") && t.indexOf("<system-reminder>", 1) < 0
        when {
            single -> parseHarness(t, dropPreamble = false)
            // A slash command or skill the person ran, as Claude Code writes it: only the
            // command's three tags, nothing typed around them.
            COMMAND_BLOCK_RE.matches(t) -> parseHarness(t, dropPreamble = false)
            else -> listOf(UserPart.Plain(text))
        }
    }
    Author.Unknown -> parseHarness(text, dropPreamble = false).let { parts ->
        if (parts.any { it is UserPart.Plain }) listOf(UserPart.Plain(text)) else parts
    }
}

private fun parseHarness(text: String, dropPreamble: Boolean): List<UserPart> {
    val trimmed = text.trim()
    if (INTERRUPTED_RE.matches(trimmed)) return listOf(UserPart.Interrupted(trimmed.removePrefix("[").removeSuffix("]")))
    if ('<' !in text) return listOf(UserPart.Plain(text))
    val parts = ArrayList<UserPart>()
    val plain = StringBuilder()
    var command: String? = null
    var args = ""
    var last = 0
    for (m in TAG_RE.findAll(text)) {
        plain.append(text, last, m.range.first)
        last = m.range.last + 1
        val body = m.groupValues[3]
        when (m.groupValues[1]) {
            "task-notification" -> parts += taskNotice(body)
            "system-reminder" -> parts += UserPart.Reminder(body.trim())
            "command-name" -> command = body.trim()
            "command-message" -> if (command == null) command = body.trim()
            "command-args" -> args = body.trim()
            "local-command-stdout" -> plainOutput(body).let { if (it.isNotEmpty()) parts += UserPart.CommandOutput(it, error = false) }
            "local-command-stderr" -> plainOutput(body).let { if (it.isNotEmpty()) parts += UserPart.CommandOutput(it, error = true) }
            "local-command-caveat" -> {}
            else -> {
                val attrs = ATTR_RE.findAll(m.groupValues[2]).associate { it.groupValues[1] to it.groupValues[2] }
                val from = attrs["from"] ?: attrs["sender"] ?: attrs["name"] ?: attrs["agent"] ?: attrs["teammate_id"]
                parts += UserPart.AgentMessage(from, body.trim())
            }
        }
    }
    // A notification the agent cut short (a long result) has no closing tag: still a notification.
    val open = text.indexOf(NOTICE_OPEN, last)
    if (open >= 0) {
        plain.append(text, last, open)
        parts += taskNotice(text.substring(open + NOTICE_OPEN.length), truncated = true)
    } else {
        plain.append(text, last, text.length)
    }
    command?.let { c -> parts.add(0, UserPart.Command(if (c.startsWith("/")) c else "/$c", args)) }
    val rest = plain.toString().trim()
    val notice = parts.any { it is UserPart.TaskNotice }
    when {
        rest.isEmpty() -> {}
        // The harness's own line before a notification ("A background task finished:").
        dropPreamble && notice && rest.length <= MAX_PREAMBLE && '\n' !in rest -> {}
        INTERRUPTED_RE.matches(rest) -> parts += UserPart.Interrupted(rest.removePrefix("[").removeSuffix("]"))
        else -> parts.add(0, UserPart.Plain(rest))
    }
    return parts
}

/** [text] without `<system-reminder>` blocks (Claude Code appends them to some tool results). */
fun stripReminders(text: String): String =
    if ("<system-reminder>" !in text) text else text.replace(Regex("""\s*<system-reminder>[\s\S]*?</system-reminder>\s*"""), "\n").trim()

// --- Work items: tool calls, subagents, background shells, monitors, workflows, MCP tasks ---

/** What kind of work a call is, for its icon. */
enum class WorkKind { Tool, Subagent, Shell, Mcp, Monitor, Workflow, Task }

/** The state of background work a call started, from its `<task-notification>`. */
enum class TaskStatus { Running, Completed, Failed, Killed }

data class TaskInfo(
    val id: String?,
    val status: TaskStatus,
    val summary: String? = null,
    val result: String? = null,
    /** When the notification arrived (ISO 8601), the end of the work. */
    val endedAt: String? = null,
    /** The last output read with BashOutput / TaskOutput, when the transcript has it. */
    val output: String? = null,
    /** Where Claude Code writes the work's output (on the session's machine). */
    val outputFile: String? = null,
    /** Its notification was cut short: [result] is partial. */
    val truncated: Boolean = false,
    /** When a message resumed it (a subagent runs again after it finished). */
    val resumedAt: String? = null,
)

/** Something that happened to background work, in transcript order (see [buildItems]). */
internal sealed interface TaskEvent {
    val at: String?
    val taskId: String?
    val toolUseId: String? get() = null

    /** Its `<task-notification>`. */
    data class Notice(val n: UserPart.TaskNotice, override val at: String?) : TaskEvent {
        override val taskId: String? get() = n.taskId
        override val toolUseId: String? get() = n.toolUseId
    }

    /** `TaskStop` (or the older `KillShell` / `KillBash`) stopped it. */
    data class Stopped(override val taskId: String, override val at: String?) : TaskEvent

    /** `SendMessage` resumed a subagent that had finished. */
    data class Resumed(override val taskId: String, override val at: String?) : TaskEvent

    /** `BashOutput` / `TaskOutput` read what it printed so far. */
    data class Output(override val taskId: String, val text: String, override val at: String?) : TaskEvent
}

private fun JsonObject.text(key: String): String? = (this[key] as? JsonPrimitive)?.contentOrNull?.takeIf { it.isNotBlank() }

private val RESUMED_RE = Regex("""(?i)\b(resuming agent|resumed agent|agent resumed|revived)""")
private val RESUMED_ID_RE = Regex(""""resumedAgentId"\s*:\s*"([\w-]+)"""")

/** What [use]'s result [r] did to background work, if anything. */
internal fun taskEventOf(use: Block, r: ToolResult, at: String?): TaskEvent? {
    if (r.isError) return null
    val input = use.input as? JsonObject ?: return null
    return when (use.name) {
        "TaskStop", "KillShell", "KillBash" -> (input.text("task_id") ?: input.text("shell_id") ?: input.text("bash_id"))?.let { TaskEvent.Stopped(it, at) }
        "SendMessage" -> if (!RESUMED_RE.containsMatchIn(r.text)) null else {
            (RESUMED_ID_RE.find(r.text)?.groupValues?.get(1) ?: input.text("to"))?.let { TaskEvent.Resumed(it, at) }
        }
        "BashOutput", "TaskOutput" -> (input.text("task_id") ?: input.text("bash_id") ?: input.text("shell_id"))
            ?.takeIf { r.text.isNotBlank() }?.let { TaskEvent.Output(it, r.text, at) }
        else -> null
    }
}

fun taskStatus(s: String?): TaskStatus = when (s?.lowercase()) {
    null, "", "running", "started", "in_progress", "pending" -> TaskStatus.Running
    "completed", "complete", "done", "success", "succeeded" -> TaskStatus.Completed
    "killed", "stopped", "cancelled", "canceled", "aborted" -> TaskStatus.Killed
    else -> TaskStatus.Failed
}

private val LAUNCH_ID_RES = listOf(
    Regex("""(?i)\bwith ID:\s*([\w-]{4,})"""),
    Regex("""(?i)\bagentId:\s*([\w-]{4,})"""),
    Regex("""(?i)\btask[ _-]?id["':=\s]+([\w-]{4,})"""),
    Regex("""(?i)\b(?:monitor|workflow|task|shell)\s+(?:id\s+)?([a-z0-9]{6,}[\w-]*)\s+(?:started|launched|running)"""),
    // An MCP call Claude Code moved to the background: "… moved to the background as task k1a2b3c4d …".
    Regex("""(?i)\bbackground as task\s+([a-z0-9][\w-]{3,})"""),
    // A monitor: "Monitor started (task b1a2b3c4d, expires in 30m …)".
    Regex("""(?i)\(task\s+([a-z0-9][\w-]{3,})[,)]"""),
)
private val LAUNCHED_RE = Regex("""(?i)(running in (?:the )?background|launched successfully|started in (?:the )?background|moved to the background|async agent|is now running|monitor started|workflow started)""")

/** The id of the background task [call]'s result says it started, or null when it ran in the foreground. */
fun launchedTaskId(call: ToolCall): String? {
    val r = call.result ?: return null
    if (r.isError) return null
    val background = call.input["run_in_background"]?.toString() == "true" || LAUNCHED_RE.containsMatchIn(r.text)
    if (!background) return null
    return r.agentId?.takeIf { it.isNotBlank() } ?: LAUNCH_ID_RES.firstNotNullOfOrNull { it.find(r.text)?.groupValues?.get(1) } ?: ""
}

/** The kind of work [call] is. */
val ToolCall.workKind: WorkKind
    get() = when {
        name == NOTIFICATION_TOOL -> task?.summary?.let(::kindOfSummary) ?: WorkKind.Task
        kind == ToolKind.Agent -> WorkKind.Subagent
        name == "Monitor" -> WorkKind.Monitor
        name == "Workflow" -> WorkKind.Workflow
        kind == ToolKind.Mcp -> WorkKind.Mcp
        kind == ToolKind.Bash && (input["run_in_background"]?.toString() == "true" || task != null) -> WorkKind.Shell
        else -> WorkKind.Tool
    }

/**
 * The kind of work a notification's summary names. Claude Code starts each the same way:
 * `Background command "…"`, `Agent "…"` / `Background agent "…"`, `MCP task k… (server/tool)`,
 * `Monitor event: "…"` / `Monitor "…" stream ended`; older words are looked for anywhere.
 */
fun kindOfSummary(s: String): WorkKind = s.trimStart().let { t ->
    when {
        t.startsWith("MCP task", ignoreCase = true) -> WorkKind.Mcp
        t.startsWith("Monitor", ignoreCase = true) -> WorkKind.Monitor
        t.startsWith("Workflow", ignoreCase = true) -> WorkKind.Workflow
        t.startsWith("Background command", ignoreCase = true) || t.startsWith("Background shell", ignoreCase = true) -> WorkKind.Shell
        t.startsWith("Agent ", ignoreCase = true) || t.startsWith("Background agent", ignoreCase = true) -> WorkKind.Subagent
        else -> kindOfWords(t)
    }
}

private fun kindOfWords(s: String): WorkKind = when {
    s.contains("command", ignoreCase = true) || s.contains("shell", ignoreCase = true) -> WorkKind.Shell
    s.contains("agent", ignoreCase = true) && !s.contains("MCP", ignoreCase = true) -> WorkKind.Subagent
    s.contains("MCP", ignoreCase = true) -> WorkKind.Mcp
    s.contains("monitor", ignoreCase = true) -> WorkKind.Monitor
    s.contains("workflow", ignoreCase = true) -> WorkKind.Workflow
    else -> WorkKind.Task
}

/** The name given to a notification no call in view started (its start is on an older page or gone). */
const val NOTIFICATION_TOOL = "BackgroundTask"

/** Still running: no result yet, or background work it started that has not reported back. */
val ToolCall.active: Boolean get() = result == null || task?.status == TaskStatus.Running

/** Finished with an error (the call's result, or its background work). */
val ToolCall.failed: Boolean
    get() = result?.isError == true || task?.status == TaskStatus.Failed || task?.status == TaskStatus.Killed

@OptIn(ExperimentalTime::class)
fun isoMs(iso: String?): Long? = iso?.let { runCatching { Instant.parse(it).toEpochMilliseconds() }.getOrNull() }

/** How long [call] ran ("8s", "3m 05s", "1h 02m"); while active, up to [now]. Null without times. */
fun durationOf(call: ToolCall, now: Long): String? {
    val start = isoMs(call.startedAt) ?: return null
    val end = (if (call.active) now else isoMs(call.task?.endedAt ?: call.endedAt)) ?: return null
    return formatDuration(end - start)
}

fun formatDuration(ms: Long): String? {
    if (ms < 0) return null
    val s = ms / 1000
    return when {
        s < 1 -> "<1s"
        s < 60 -> "${s}s"
        s < 3600 -> "${s / 60}m ${(s % 60).toString().padStart(2, '0')}s"
        else -> "${s / 3600}h ${((s % 3600) / 60).toString().padStart(2, '0')}m"
    }
}
