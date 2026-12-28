package dev.pooltime.core.transcript

import dev.pooltime.core.outbox.Delivery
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

    /**
     * [uuid]: the prompt's transcript row (what a rewind names); empty when the row had none.
     * [queued]: sent while Claude was working and handed to it mid-turn. [pending]: sent from this
     * device and not in the transcript yet ([kept] says where it is). [person]: a person's prompt, not
     * words the harness wrote in the user's turn.
     */
    data class UserText(
        override val key: String,
        val text: String,
        val images: Int,
        val at: String?,
        val uuid: String = "",
        val queued: Boolean = false,
        val pending: Boolean = false,
        val person: Boolean = true,
        /** Where it is, for a message this device keeps until the conversation shows it. */
        val kept: KeptUi? = null,
    ) : Item
    data class AssistantText(override val key: String, val text: String, val truncated: Boolean) : Item
    data class Thinking(override val key: String, val text: String) : Item
    data class Tool(override val key: String, val call: ToolCall) : Item

    /** Something the harness wrote in the user's turn (not the user's words): see [NoticeKind]. */
    data class Notice(override val key: String, val kind: NoticeKind, val text: String, val from: String? = null) : Item

    /**
     * The conversation was compacted (`/compact` or automatically), as the terminal's one line:
     * [trigger] `auto` or `manual` and the tokens before and after when known, and the [summary]
     * Claude Code wrote (null while it is not loaded).
     */
    data class Compacted(
        override val key: String,
        val trigger: String?,
        val preTokens: Long?,
        val postTokens: Long?,
        val summary: String?,
        val truncated: Boolean = false,
    ) : Item
}

/**
 * How a message this device keeps is shown. [id] names it in the outbox. [count]: how many messages
 * before it, and it, are at the same point ([delivery]), said once under the last; 0 under the others.
 */
data class KeptUi(
    val id: String,
    val delivery: Delivery,
    /** It is an answer to a question or plan card. */
    val answer: Boolean = false,
    val plan: Boolean = false,
    val count: Int = 1,
    /** The session's machine, for the words. */
    val machine: String = "",
    /** A slash command, which may leave nothing in the conversation. */
    val command: Boolean = false,
    /** The session's name when it was sent, for where the session itself is gone. */
    val session: String = "",
)

/** What a [Item.Notice] is. A [TaskNote] is a notification about no one task; its [Item.Notice.from] is the summary. */
enum class NoticeKind { Reminder, Command, CommandOutput, CommandError, Interrupted, AgentMessage, TaskNote }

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
    /** When the call was made and when its result came (ISO 8601, as Claude Code wrote them). */
    val startedAt: String? = null,
    val endedAt: String? = null,
    /** Background work the call started (a shell, subagent, monitor, workflow or MCP task), once known. */
    val task: TaskInfo? = null,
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
 * each call paired with its result wherever that result sits and with the `<task-notification>` of
 * background work it started. What the harness wrote in the user's turn (notifications, reminders,
 * slash command echoes, interrupts, other agents' messages) never shows as the user's words.
 */
fun buildItems(entries: List<TranscriptEntry>): List<Item> {
    val results = HashMap<String, Pair<ToolResult, String?>>()
    // Each user text block, parsed once.
    val parsed = HashMap<Pair<Int, Int>, List<UserPart>>()
    // What happened to background work, in transcript order: notifications, stops, resumes, output reads.
    val events = ArrayList<TaskEvent>()
    val uses = HashMap<String, Block>()
    entries.forEachIndexed { ei, e ->
        e.blocks.forEachIndexed { bi, b ->
            if (b.type == Block.TOOL_USE) {
                uses[b.id] = b
            } else if (b.type == Block.TOOL_RESULT && b.toolUseId.isNotEmpty()) {
                val r = ToolResult(stripReminders(b.text), b.isError, b.images, b.agentId, b.truncated)
                results[b.toolUseId] = r to e.at
                uses[b.toolUseId]?.let { use -> taskEventOf(use, r, e.at)?.let(events::add) }
            } else if (b.type == Block.TEXT && e.role == "user" && !e.compactSummary && b.text.isNotBlank()) {
                val parts = parseUserText(b.text, authorOf(e))
                parsed[ei to bi] = parts
                for (p in parts) if (p is UserPart.TaskNotice) events += TaskEvent.Notice(p, e.at)
            }
        }
    }
    // Calls by id, and the background work each started, to pair notifications with their start.
    val calls = LinkedHashMap<String, ToolCall>()
    val byTask = HashMap<String, String>()
    for (e in entries) for (b in e.blocks) {
        if (b.type != Block.TOOL_USE) continue
        val r = results[b.id]
        var call = ToolCall(b.id, b.name, (b.input as? JsonObject) ?: JsonObject(emptyMap()), r?.first, b.truncated, e.at, r?.second)
        launchedTaskId(call)?.let { id ->
            call = call.copy(task = TaskInfo(id.ifEmpty { null }, TaskStatus.Running))
            if (id.isNotEmpty()) byTask[id] = b.id
            // A named subagent can be messaged (and so resumed) by its name.
            call.str("name").takeIf { it.isNotBlank() && call.kind == ToolKind.Agent }?.let { byTask.getOrPut(it) { b.id } }
        }
        calls[b.id] = call
    }
    val claimed = HashSet<UserPart.TaskNotice>()
    for (ev in events) {
        val id = ev.toolUseId?.takeIf { it in calls } ?: ev.taskId?.let { byTask[it] } ?: continue
        val c = calls[id] ?: continue
        val t = c.task ?: TaskInfo(ev.taskId, TaskStatus.Running)
        calls[id] = c.copy(
            task = when (ev) {
                is TaskEvent.Notice -> {
                    claimed += ev.n
                    TaskInfo(
                        ev.n.taskId ?: t.id,
                        taskStatus(ev.n.status),
                        ev.n.summary ?: ev.n.event,
                        ev.n.result ?: ev.n.event?.takeIf { ev.n.summary != null } ?: t.result,
                        // A monitor's event says it still runs: no end yet.
                        ev.at.takeIf { taskStatus(ev.n.status) != TaskStatus.Running },
                        output = t.output,
                        outputFile = ev.n.outputFile ?: t.outputFile,
                        truncated = ev.n.truncated,
                    )
                }
                // Stopped by TaskStop; a later notification (if any) says the same.
                is TaskEvent.Stopped -> if (t.status == TaskStatus.Running) t.copy(status = TaskStatus.Killed, endedAt = ev.at) else t
                // A subagent resumed by a message runs again until its next notification.
                is TaskEvent.Resumed -> t.copy(status = TaskStatus.Running, endedAt = null, resumedAt = ev.at)
                is TaskEvent.Output -> t.copy(output = ev.text)
            },
        )
    }
    val out = ArrayList<Item>(entries.size)
    entries.forEachIndexed { ei, e ->
        val base = e.uuid.ifEmpty { "o${e.offset}" }
        e.compact?.let { c ->
            out += Item.Compacted("$base:compact", c.trigger, c.preTokens, c.postTokens, null)
            return@forEachIndexed
        }
        if (e.compactSummary && e.role == "user") {
            val text = e.blocks.filter { it.type == Block.TEXT }.joinToString("\n\n") { it.text }.trim()
            val truncated = e.blocks.any { it.type == Block.TEXT && it.truncated }
            // Its boundary is the row before (nothing else of the conversation sits between them);
            // without one (on an older page, or an older agent), the summary alone is the row.
            val at = out.indexOfLast { it is Item.Compacted }
            val boundary = (out.getOrNull(at) as? Item.Compacted)?.takeIf { it.summary == null && at == out.lastIndex }
            if (boundary != null) out[at] = boundary.copy(summary = text, truncated = truncated)
            else out += Item.Compacted("$base:compact", null, null, null, text, truncated)
            return@forEachIndexed
        }
        val images = e.blocks.count { it.type == Block.IMAGE }
        val person = e.role == "user" && authorOf(e) != Author.Harness
        var imagesShown = false
        e.blocks.forEachIndexed { i, b ->
            val key = "$base:$i"
            when (b.type) {
                Block.TEXT -> if (b.text.isNotBlank()) {
                    if (e.role == "user") {
                        val parts = parsed[ei to i].orEmpty()
                        parts.forEachIndexed { k, p ->
                            val pk = if (k == 0) key else "$key:$k"
                            when (p) {
                                is UserPart.Plain -> if (p.text.isNotBlank()) {
                                    imagesShown = true
                                    // A queued message is no rewind point (Claude Code's own list has only turns).
                                    out += Item.UserText(pk, p.text.trim(), images, e.at, if (e.queued) "" else e.uuid, queued = e.queued, person = person)
                                }
                                is UserPart.TaskNotice -> if (p.taskId == null && p.toolUseId == null) {
                                    // Not about any one task (a goal check-in): a note, not work.
                                    out += Item.Notice(pk, NoticeKind.TaskNote, p.result ?: p.event ?: p.summary.orEmpty(), from = p.summary)
                                } else if (p !in claimed) {
                                    // Its start is on an older page (or gone): the notification stands alone.
                                    val status = taskStatus(p.status)
                                    val task = TaskInfo(
                                        p.taskId, status, p.summary ?: p.event, p.result ?: p.event?.takeIf { p.summary != null },
                                        e.at.takeIf { status != TaskStatus.Running }, outputFile = p.outputFile, truncated = p.truncated,
                                    )
                                    out += Item.Tool(pk, ToolCall("task:" + (p.taskId ?: pk), NOTIFICATION_TOOL, JsonObject(emptyMap()), ToolResult(p.summary.orEmpty(), task.status == TaskStatus.Failed, 0, null, false), startedAt = null, endedAt = e.at, task = task))
                                }
                                is UserPart.Reminder -> out += Item.Notice(pk, NoticeKind.Reminder, p.text)
                                is UserPart.Command -> out += Item.Notice(pk, NoticeKind.Command, (p.name + " " + p.args).trim())
                                is UserPart.CommandOutput -> out += Item.Notice(pk, if (p.error) NoticeKind.CommandError else NoticeKind.CommandOutput, p.text)
                                is UserPart.Interrupted -> out += Item.Notice(pk, NoticeKind.Interrupted, p.text)
                                is UserPart.AgentMessage -> out += Item.Notice(pk, NoticeKind.AgentMessage, p.text, p.from)
                            }
                        }
                    } else {
                        out += Item.AssistantText(key, b.text, b.truncated)
                    }
                }
                Block.THINKING -> if (b.text.isNotBlank()) out += Item.Thinking(key, b.text)
                Block.TOOL_USE -> out += Item.Tool(key, calls[b.id] ?: ToolCall(b.id, b.name, (b.input as? JsonObject) ?: JsonObject(emptyMap()), null, b.truncated, e.at))
            }
        }
        if (images > 0 && !imagesShown && e.role == "user") out += Item.UserText("$base:img", "", images, e.at, if (e.queued) "" else e.uuid, queued = e.queued, person = person)
    }
    return out
}

// --- Compaction ---

/** "manual · 120.5k → 9.2k" (tokens before and after): what is known about a compaction, short enough for its row. */
fun compactionDetail(item: Item.Compacted): String {
    val pre = item.preTokens
    val post = item.postTokens
    val tokens = when {
        pre != null && post != null -> "${shortTokens(pre)} → ${shortTokens(post)}"
        pre != null -> "${shortTokens(pre)} tokens"
        else -> null
    }
    return listOfNotNull(item.trigger?.takeIf { it.isNotBlank() }, tokens).joinToString(" · ")
}

/** "120.5k tokens before, 9.2k after", or null when the sizes are not known. */
fun compactionTokens(item: Item.Compacted): String? {
    val pre = item.preTokens ?: return null
    val post = item.postTokens ?: return "${shortTokens(pre)} tokens before"
    return "${shortTokens(pre)} tokens before, ${shortTokens(post)} after"
}

private fun shortTokens(n: Long): String = when {
    n >= 1_000_000 -> oneDecimal(n / 100_000) + "M"
    n >= 1_000 -> oneDecimal(n / 100) + "k"
    else -> n.toString()
}

/** Tenths as "12.3" ("12" for a whole number). */
private fun oneDecimal(tenths: Long): String = if (tenths % 10 == 0L) "${tenths / 10}" else "${tenths / 10}.${tenths % 10}"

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
 * What is picked on a question card, per question index: option labels, and whether "Other" is
 * chosen with its text. A single-select question has one choice: an option or "Other", as in
 * Claude Code's own question dialog.
 */
data class Picks(
    val chosen: Map<Int, Set<String>> = emptyMap(),
    val otherOn: Set<Int> = emptySet(),
    val other: Map<Int, String> = emptyMap(),
) {
    fun toggle(q: Question, i: Int, label: String): Picks {
        val cur = chosen[i].orEmpty()
        return if (q.multiSelect) copy(chosen = chosen + (i to (if (label in cur) cur - label else cur + label)))
        else copy(chosen = chosen + (i to setOf(label)), otherOn = otherOn - i)
    }

    fun toggleOther(q: Question, i: Int): Picks =
        if (q.multiSelect) copy(otherOn = if (i in otherOn) otherOn - i else otherOn + i)
        else copy(otherOn = otherOn + i, chosen = chosen - i)

    /** Typing in "Other" chooses it. */
    fun typeOther(q: Question, i: Int, text: String): Picks {
        val on = if (text.isBlank() && q.multiSelect) this else toggleOn(q, i)
        return on.copy(other = other + (i to text))
    }

    private fun toggleOn(q: Question, i: Int): Picks = if (i in otherOn) this else toggleOther(q, i)

    fun isChosen(i: Int, label: String): Boolean = label in chosen[i].orEmpty()
    fun isOther(i: Int): Boolean = i in otherOn

    /** The answer to question [i], or null when it has none yet. */
    fun answer(q: Question, i: Int): String? {
        val picks = q.options.map { it.label }.filter { it in chosen[i].orEmpty() }
        val free = other[i]?.trim().orEmpty().takeIf { i in otherOn && it.isNotEmpty() }
        return (picks + listOfNotNull(free)).joinToString(", ").ifEmpty { null }
    }

    fun complete(questions: List<Question>): Boolean = questions.indices.all { answer(questions[it], it) != null }
}

/**
 * The reply that answers [questions]: for each question its chosen labels (and the text typed as
 * "Other"); one line per question, prefixed with its header (or the question) when there are
 * several. Sent as the session's next message, which is the only input path a phone has.
 */
fun answerText(questions: List<Question>, picks: Picks): String =
    questions.mapIndexedNotNull { i, q ->
        val answer = picks.answer(q, i) ?: return@mapIndexedNotNull null
        if (questions.size == 1) answer
        else "${q.header?.takeIf { it.isNotBlank() } ?: q.question}: $answer"
    }.joinToString("\n")

/** [answerText] for picks given as plain maps ("Other" counts when it has text). */
fun answerText(questions: List<Question>, chosen: Map<Int, Set<String>>, other: Map<Int, String>): String =
    answerText(questions, Picks(chosen, other.filterValues { it.isNotBlank() }.keys, other))

/**
 * The newest `AskUserQuestion` still waiting for an answer, if any: no result yet, and nothing
 * after it that only an answer lets happen (a message from the user, or a finished tool call).
 */
fun openQuestion(items: List<Item>): ToolCall? = openCall(items, ToolKind.AskUserQuestion)

/** The newest `ExitPlanMode` still waiting for approval, if any (as [openQuestion]). */
fun openPlan(items: List<Item>): ToolCall? = openCall(items, ToolKind.ExitPlanMode)

private fun openCall(items: List<Item>, kind: ToolKind): ToolCall? {
    val at = items.indexOfLast { it is Item.Tool && it.call.kind == kind }
    if (at < 0) return null
    val call = (items[at] as Item.Tool).call
    if (!call.running) return null
    val moved = items.subList(at + 1, items.size).any { it is Item.UserText || (it is Item.Tool && !it.call.running) }
    return call.takeUnless { moved }
}

// --- Choices written as text ---

private val LIST_ITEM = Regex("""^\s*(?:\d{1,2}[.)]|[-*•]|[A-Za-z][.)])\s+(.+)$""")
private val BOLD_LEAD = Regex("""^\*\*(.+?)\*\*""")
private const val MAX_CHOICE = 60
private val CHOICE_WORDS = Regex("""(?i)\b(which|prefer|choose|pick|options?|approach|go with|either|one of)\b""")

/**
 * Short options Claude listed in plain text and then asked to pick from (a numbered or bulleted
 * list next to a closing question), as chip labels; null when [text] does not end that way. A
 * bold lead (`**Ship it.** because …`) is the label; otherwise the item up to a dash or colon.
 */
fun textChoices(text: String): List<String>? {
    val lines = text.trimEnd().lines()
    val last = lines.indexOfLast { LIST_ITEM.matches(it) }
    if (last < 0) return null
    var first = last
    while (first > 0 && (LIST_ITEM.matches(lines[first - 1]) || (lines[first - 1].isNotBlank() && lines[first - 1].startsWith("  ")))) first--
    val items = lines.subList(first, last + 1).filter { LIST_ITEM.matches(it) }
    if (items.size !in 2..6) return null
    val after = lines.subList(last + 1, lines.size).filter { it.isNotBlank() && !it.startsWith("  ") }
    val before = lines.subList(0, first).lastOrNull { it.isNotBlank() }.orEmpty().trim()
    // A question that asks for a pick comes right after the list (at most two lines), or (ending
    // in "?") introduces it; a list of findings followed by "Shall I open the PR?" is not a choice.
    val picky = (after + before).any { CHOICE_WORDS.containsMatchIn(it) }
    val asks = picky && when {
        after.isNotEmpty() -> after.size <= 2 && after.last().trim().endsWith("?")
        else -> before.endsWith("?")
    }
    if (!asks) return null
    val labels = items.map { label(LIST_ITEM.matchEntire(it)!!.groupValues[1]) }
    if (labels.any { it.isEmpty() || it.length > MAX_CHOICE }) return null
    return labels.distinct().takeIf { it.size == labels.size }
}

private fun label(item: String): String {
    val t = item.trim()
    BOLD_LEAD.find(t)?.let { return it.groupValues[1].trim().trimEnd('.', ':', ',', ';').trim() }
    val cut = listOf(" — ", " – ", " - ", ": ").mapNotNull { sep -> t.indexOf(sep).takeIf { it > 0 } }.minOrNull()
    return (if (cut != null) t.substring(0, cut) else t).replace("**", "").replace("`", "").trim().trimEnd('.', '?', ':').trim()
}

/** [textChoices] of the conversation's last message, when Claude ended its turn with it. */
fun closingChoices(items: List<Item>): List<String>? {
    val last = items.lastOrNull { it !is Item.Thinking && !(it is Item.Notice && it.kind == NoticeKind.Reminder) } as? Item.AssistantText ?: return null
    return textChoices(last.text)
}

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
