package dev.pooltime.ui.screens.transcript

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.pooltime.core.transcript.DiffOp
import dev.pooltime.core.transcript.compactionDetail
import dev.pooltime.core.transcript.compactionTokens
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.Row
import dev.pooltime.core.transcript.groupSummary
import dev.pooltime.core.transcript.groupTools
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.ToolKind
import dev.pooltime.core.transcript.editsOf
import dev.pooltime.core.transcript.lineDiff
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.core.transcript.todosOf
import dev.pooltime.core.transcript.NOTIFICATION_TOOL
import dev.pooltime.core.transcript.NoticeKind
import dev.pooltime.core.transcript.TaskInfo
import dev.pooltime.core.transcript.TaskStatus
import dev.pooltime.core.transcript.WorkKind
import dev.pooltime.core.transcript.active
import dev.pooltime.core.transcript.durationOf
import dev.pooltime.core.transcript.failed
import dev.pooltime.core.transcript.workKind
import dev.pooltime.core.transcript.resultView
import dev.pooltime.core.util.nowMs
import dev.pooltime.ui.components.LinkedText
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.Email
import androidx.compose.material.icons.filled.List
import androidx.compose.material.icons.filled.Notifications
import androidx.compose.material.icons.filled.Person
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.Icon
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.produceState
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import kotlinx.coroutines.delay
import dev.pooltime.ui.components.CodeBlock
import dev.pooltime.ui.components.FILE_LINK
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Mono
import dev.pooltime.ui.theme.Spacing
import androidx.compose.foundation.layout.BoxWithConstraints
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement

/**
 * Subagent rows by agent id, and the loader for one not fetched yet. One stable instance per
 * screen whose fields are snapshot state: a new batch updates it without making every row
 * recompose (only open Agent cards read it).
 */
@Stable
class Subagents(val load: (String) -> Unit) {
    var items: Map<String, List<Item>> by mutableStateOf(emptyMap())
    var agentOf: (ToolCall) -> String? by mutableStateOf({ _: ToolCall -> null })
}

@Composable
fun ItemRow(item: Item, onLink: LinkHandler, subagents: Subagents, depth: Int = 0) {
    when (item) {
        is Item.UserText -> UserBubble(item, onLink, mainThread = depth == 0)
        is Item.AssistantText -> MarkdownText(item.text, onLink, Modifier.fillMaxWidth().padding(vertical = 4.dp))
        is Item.Thinking -> ThinkingRow(item.text)
        is Item.Tool -> ToolCard(item.call, onLink, subagents, depth)
        is Item.Notice -> NoticeRow(item, onLink)
        is Item.Compacted -> CompactedRow(item, onLink)
    }
}

/**
 * A compaction as one activity row, like the terminal's "Conversation compacted" line: auto or
 * manual and the tokens before and after; tapping shows the summary Claude Code wrote.
 */
@Composable
fun CompactedRow(item: Item.Compacted, onLink: LinkHandler) {
    var open by rememberSaveable(item.key) { mutableStateOf(false) }
    val dim = MaterialTheme.colorScheme.onSurfaceVariant
    val canOpen = !item.summary.isNullOrBlank()
    Surface(
        onClick = { if (canOpen) open = !open },
        enabled = canOpen,
        shape = MaterialTheme.shapes.small,
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth().padding(vertical = 3.dp).animateContentSize(),
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 9.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Icon(Icons.Default.Refresh, null, Modifier.size(14.dp), tint = dim)
                Spacer(Modifier.width(8.dp))
                Text("Conversation compacted", style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, maxLines = 1)
                Spacer(Modifier.width(Spacing.s))
                Text(
                    compactionDetail(item),
                    style = MaterialTheme.typography.bodyMedium,
                    color = dim,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (canOpen) Text(if (open) "▾" else "▸", style = MaterialTheme.typography.labelLarge, color = dim)
            }
            if (open && canOpen) {
                compactionTokens(item)?.let { Text(it, style = MaterialTheme.typography.labelMedium, color = dim) }
                MarkdownText(item.summary.orEmpty() + if (item.truncated) "\n\n…" else "", onLink, style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
}

/** Whether the session (or work it started) runs now: open calls spin only then. */
val LocalTranscriptLive = compositionLocalOf { false }

/** Whether the session runs a turn now: a reply sent from here waits in Claude Code's queue. */
val LocalTranscriptWorking = compositionLocalOf { false }

/**
 * The small note under a prompt that did not start a turn of its own: "queued" for one Claude
 * Code handed over mid-turn; for one sent from here and not in the transcript yet, "queued" while
 * Claude works (it waits for the next step) and "sending…" otherwise.
 */
fun queuedLabel(item: Item.UserText, working: Boolean): String? = when {
    item.pending -> if (working) "queued · waiting for Claude" else "sending…"
    item.queued -> "queued"
    else -> null
}

/**
 * What the harness wrote in the user's turn, never as the user's words: a reminder is a dim chip
 * (tap for its text), a slash command shows as `/cmd args`, its output as a small code block, an
 * interrupt as a note, and another agent's message as a card.
 */
@Composable
fun NoticeRow(n: Item.Notice, onLink: LinkHandler) {
    val dim = MaterialTheme.colorScheme.onSurfaceVariant
    when (n.kind) {
        NoticeKind.Reminder -> {
            var open by rememberSaveable(n.key) { mutableStateOf(false) }
            Column(Modifier.fillMaxWidth().padding(vertical = 2.dp)) {
                Text(
                    if (open) "system reminder ▾" else "system reminder ▸",
                    style = MaterialTheme.typography.labelSmall,
                    color = dim.copy(alpha = 0.7f),
                    modifier = Modifier.clip(MaterialTheme.shapes.small).clickable { open = !open }.padding(horizontal = 6.dp, vertical = 4.dp),
                )
                if (open) LinkedText(n.text, onLink, Modifier.padding(start = 6.dp), style = MaterialTheme.typography.bodySmall, color = dim)
            }
        }
        NoticeKind.Command -> Box(Modifier.fillMaxWidth().padding(vertical = 4.dp), contentAlignment = Alignment.CenterEnd) {
            Surface(shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.6f)) {
                Text(n.text, style = Mono, color = MaterialTheme.colorScheme.onPrimaryContainer, modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp))
            }
        }
        NoticeKind.CommandOutput, NoticeKind.CommandError -> Box(Modifier.fillMaxWidth().padding(vertical = 2.dp)) {
            if (n.kind == NoticeKind.CommandError) {
                Text(n.text, style = Mono, color = MaterialTheme.colorScheme.error, maxLines = 12, softWrap = false, modifier = Modifier.horizontalScroll(rememberScrollState()))
            } else {
                CodeBlock(n.text, "output", maxLines = 12, onLink = onLink)
            }
        }
        NoticeKind.Interrupted -> Text(
            "Interrupted" + (if ("tool use" in n.text) " (while a tool ran)" else ""),
            style = MaterialTheme.typography.labelMedium,
            color = dim,
            fontStyle = FontStyle.Italic,
            modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp),
        )
        // A notification about no one task (a goal check-in): one dim line, tap for the rest.
        NoticeKind.TaskNote -> {
            var open by rememberSaveable(n.key) { mutableStateOf(false) }
            val head = n.from ?: n.text
            val more = n.text.takeIf { it.isNotBlank() && it != head }
            Column(Modifier.fillMaxWidth().padding(vertical = 2.dp)) {
                Row(
                    Modifier.clip(MaterialTheme.shapes.small).clickable(enabled = more != null) { open = !open }.padding(horizontal = 6.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(Icons.Default.Refresh, null, Modifier.size(12.dp), tint = dim.copy(alpha = 0.7f))
                    Spacer(Modifier.width(6.dp))
                    Text(
                        head + if (more == null) "" else if (open) " ▾" else " ▸",
                        style = MaterialTheme.typography.labelSmall,
                        color = dim.copy(alpha = 0.8f),
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                if (open && more != null) LinkedText(more, onLink, Modifier.padding(start = 6.dp), style = MaterialTheme.typography.bodySmall, color = dim)
            }
        }
        NoticeKind.AgentMessage -> Surface(
            shape = MaterialTheme.shapes.small,
            color = MaterialTheme.colorScheme.surfaceContainer,
            modifier = Modifier.fillMaxWidth().padding(vertical = 3.dp),
        ) {
            Column(Modifier.padding(horizontal = 12.dp, vertical = 9.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(Icons.Default.Email, null, Modifier.size(16.dp), tint = dim)
                    Spacer(Modifier.width(8.dp))
                    Text("Message from " + (n.from ?: "another agent"), style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold)
                }
                MarkdownText(n.text, onLink, style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
}

/** The icon for a kind of work. */
internal fun iconOf(kind: WorkKind): ImageVector = when (kind) {
    WorkKind.Tool -> Icons.Default.Build
    WorkKind.Subagent -> Icons.Default.Person
    WorkKind.Shell -> Icons.Default.PlayArrow
    WorkKind.Mcp -> Icons.Default.Share
    WorkKind.Monitor -> Icons.Default.Notifications
    WorkKind.Workflow -> Icons.Default.List
    WorkKind.Task -> Icons.Default.Refresh
}

internal fun kindWord(kind: WorkKind): String = when (kind) {
    WorkKind.Tool -> "Tool"
    WorkKind.Subagent -> "Subagent"
    WorkKind.Shell -> "Background shell"
    WorkKind.Mcp -> "MCP task"
    WorkKind.Monitor -> "Monitor"
    WorkKind.Workflow -> "Workflow"
    WorkKind.Task -> "Background task"
}

/** "running", "done" or "failed", and for how long; the time ticks while it runs. */
@Composable
private fun durationText(call: ToolCall, live: Boolean): String? {
    val ticking = call.active && live
    val now by produceState(nowMs(), call.id, ticking) {
        while (ticking) {
            value = nowMs()
            delay(1_000)
        }
    }
    return durationOf(call, if (ticking) now else nowMs())?.takeIf { !call.active || ticking }
}

/**
 * One of your prompts. In the session's own thread a long press offers Copy and "Rewind to here"
 * (as Claude Code's Esc Esc), or says why a rewind can't be had.
 */
@Composable
private fun UserBubble(item: Item.UserText, onLink: LinkHandler, mainThread: Boolean) {
    val actions = LocalPromptActions.current?.takeIf { mainThread && item.uuid.isNotEmpty() }
    var menu by remember { mutableStateOf(false) }
    val clipboard = LocalClipboardManager.current
    Box(Modifier.fillMaxWidth().padding(vertical = 6.dp), contentAlignment = Alignment.CenterEnd) {
        Surface(
            shape = MaterialTheme.shapes.large,
            // Not in the transcript yet: a lighter bubble with a dashed feel, until Claude takes it.
            color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = if (item.pending) 0.55f else 1f),
            modifier = Modifier.widthIn(max = 340.dp).then(
                if (item.pending) Modifier.border(1.dp, MaterialTheme.colorScheme.primary.copy(alpha = 0.35f), MaterialTheme.shapes.large) else Modifier,
            ).then(
                if (actions == null) {
                    Modifier
                } else {
                    // A long press opens the menu; no tap action. Screen readers get the actions directly.
                    val why = actions.whyNot()
                    Modifier
                        .pointerInput(actions) {
                            detectTapGestures(onLongPress = {
                                actions.onMenu()
                                menu = true
                            })
                        }
                        .semantics {
                            onLongClick("Message actions") {
                                actions.onMenu()
                                menu = true
                                true
                            }
                            customActions = listOfNotNull(
                                item.text.takeIf { it.isNotBlank() }?.let { t -> CustomAccessibilityAction("Copy") { clipboard.setText(AnnotatedString(t)); true } },
                                CustomAccessibilityAction("Rewind to here") { actions.onRewind(item.uuid); true }.takeIf { why == null },
                            )
                        }
                },
            ),
        ) {
            Column(Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) {
                if (item.text.isNotBlank()) {
                    MarkdownText(item.text, onLink, style = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onPrimaryContainer))
                }
                if (item.images > 0) {
                    Text(
                        if (item.images == 1) "1 image" else "${item.images} images",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.7f),
                    )
                }
                queuedLabel(item, LocalTranscriptWorking.current)?.let { label ->
                    Text(
                        label,
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.65f),
                        modifier = Modifier.align(Alignment.End).padding(top = 2.dp),
                    )
                }
            }
        }
        if (actions != null) {
            DropdownMenu(menu, { menu = false }) {
                if (item.text.isNotBlank()) {
                    DropdownMenuItem(text = { Text("Copy") }, onClick = {
                        clipboard.setText(AnnotatedString(item.text))
                        menu = false
                    })
                }
                val why = actions.whyNot()
                DropdownMenuItem(
                    text = {
                        Column {
                            Text("Rewind to here")
                            if (why != null) Text(why, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    },
                    enabled = why == null,
                    onClick = {
                        menu = false
                        actions.onRewind(item.uuid)
                    },
                )
            }
        }
    }
}

@Composable
private fun ThinkingRow(text: String) {
    var open by rememberSaveable(text.hashCode()) { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().animateContentSize()) {
        TextButton(onClick = { open = !open }, modifier = Modifier.padding(0.dp)) {
            Text(if (open) "Thinking ▾" else "Thinking ▸", style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant, fontStyle = FontStyle.Italic)
        }
        if (open) {
            Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, fontStyle = FontStyle.Italic, modifier = Modifier.padding(start = 12.dp, bottom = 6.dp))
        }
    }
}

private fun label(kind: ToolKind, call: ToolCall): String = if (call.name == NOTIFICATION_TOOL) kindWord(call.workKind) else when (kind) {
    ToolKind.Agent -> "Agent" + (call.str("subagent_type").takeIf { it.isNotBlank() }?.let { " · $it" } ?: "")
    ToolKind.AskUserQuestion -> "Question"
    ToolKind.ExitPlanMode -> "Plan"
    ToolKind.TodoWrite -> "Todos"
    ToolKind.Mcp -> call.name.removePrefix("mcp__").substringBefore("__") + " · " + call.shortName
    else -> call.shortName
}

/** A spinner while the call (or work it started) runs and the session is live; else a dot by outcome. */
@Composable
private fun StatusDot(call: ToolCall) {
    val c = LocalStatusColors.current
    val live = LocalTranscriptLive.current
    when {
        call.active && live -> CircularProgressIndicator(Modifier.size(12.dp).semantics { contentDescription = "running" }, strokeWidth = 1.5.dp)
        // Never finished (the session stopped meanwhile): a hollow dot.
        call.active -> Box(Modifier.size(9.dp).clip(CircleShape).border(1.5.dp, c.muted, CircleShape))
        else -> Box(Modifier.size(9.dp).clip(CircleShape).background(if (call.failed) c.failed else c.done))
    }
}

private val pretty = Json { prettyPrint = true }

@Composable
fun ToolCard(call: ToolCall, onLink: LinkHandler, subagents: Subagents, depth: Int = 0) {
    val kind = call.kind
    // Todos, questions and plans are worth reading without a tap.
    var open by rememberSaveable(call.id) { mutableStateOf(kind == ToolKind.TodoWrite || kind == ToolKind.ExitPlanMode || kind == ToolKind.AskUserQuestion) }
    Surface(
        onClick = { open = !open },
        shape = MaterialTheme.shapes.small,
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth().padding(vertical = 3.dp).animateContentSize(),
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 9.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            val live = LocalTranscriptLive.current
            Row(verticalAlignment = Alignment.CenterVertically) {
                StatusDot(call)
                Spacer(Modifier.width(8.dp))
                Icon(iconOf(call.workKind), kindWord(call.workKind), Modifier.size(14.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                Spacer(Modifier.width(6.dp))
                // Capped so a long MCP name cannot push the summary off the card.
                Text(label(kind, call), style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.widthIn(max = 200.dp))
                Spacer(Modifier.width(Spacing.s))
                Text(
                    if (call.name == NOTIFICATION_TOOL) call.task?.summary.orEmpty() else call.summary,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                durationText(call, live)?.let {
                    Spacer(Modifier.width(Spacing.xs))
                    Text(it, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
                }
            }
            if (open) {
                if (call.name != NOTIFICATION_TOOL) ToolBody(call, onLink, subagents, depth)
                call.task?.let { TaskBody(it, call.active && live, onLink) }
            }
        }
    }
}

@Composable
private fun ResultText(call: ToolCall, onLink: LinkHandler, maxLines: Int = 40, lang: String = "") {
    val r = call.result ?: return
    if (r.text.isBlank() && r.images == 0) return
    if (r.isError) {
        // Output keeps its lines whole and scrolls sideways, like a code block.
        LinkedText(r.text, onLink, Modifier.horizontalScroll(rememberScrollState()), style = Mono, color = MaterialTheme.colorScheme.error, maxLines = maxLines, softWrap = false)
    } else if (r.text.isNotBlank()) {
        ResultBlock(r.text + if (r.truncated) "\n…" else "", onLink, lang, maxLines)
    }
    if (r.images > 0) Text("${r.images} image(s) in the result", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

/** A result as a code block with tappable paths; JSON pretty-printed, folded to a few lines until "Show all". */
@Composable
internal fun ResultBlock(text: String, onLink: LinkHandler, lang: String = "", maxLines: Int = 40) {
    val json = remember(text) { prettyJson(text) }
    var all by rememberSaveable(text.hashCode()) { mutableStateOf(false) }
    val shown = json ?: text
    val cap = if (json != null && !all) JSON_FOLDED else maxLines
    CodeBlock(shown, if (json != null) "json" else lang, maxLines = cap, onLink = onLink)
    if (json != null && !all && shown.lineSequence().count() > JSON_FOLDED) {
        TextButton(onClick = { all = true }) { Text("Show all", style = MaterialTheme.typography.labelMedium) }
    }
}

private const val JSON_FOLDED = 8

/** [text] pretty-printed when it is a JSON object or array, else null. */
private fun prettyJson(text: String): String? {
    val t = text.trim()
    if (!(t.startsWith("{") && t.endsWith("}")) && !(t.startsWith("[") && t.endsWith("]"))) return null
    return runCatching { pretty.encodeToString(JsonElement.serializer(), Json.parseToJsonElement(t)) }.getOrNull()
}

/** What background work a call started reported: its state, summary and result. */
@Composable
private fun TaskBody(task: TaskInfo, running: Boolean, onLink: LinkHandler) {
    val c = LocalStatusColors.current
    val (word, color) = when {
        running -> "Running in the background" to c.working
        task.status == TaskStatus.Running -> "Started in the background (no report yet)" to c.muted
        task.status == TaskStatus.Completed -> "Finished" to c.done
        task.status == TaskStatus.Killed -> "Stopped" to c.failed
        else -> "Failed" to c.failed
    }
    Text(word, style = MaterialTheme.typography.labelMedium, color = color, fontWeight = FontWeight.SemiBold)
    task.summary?.takeIf { it.isNotBlank() }?.let { LinkedText(it, onLink, style = MaterialTheme.typography.bodyMedium) }
    task.result?.takeIf { it.isNotBlank() }?.let { TaskResult(it, task.truncated, onLink) }
    task.output?.let { TaskOutputLines(it, onLink) }
}

/**
 * What background work returned: an MCP task's JSON pretty-printed, its `tail` of output lines
 * apart as a monospace block; anything else as it came. Paths in either open as files.
 */
@Composable
internal fun TaskResult(result: String, truncated: Boolean, onLink: LinkHandler) {
    val view = remember(result) { resultView(result) }
    view.text?.let { ResultBlock(it + if (truncated) "\n…" else "", onLink) }
    view.fields?.let { ResultBlock(it, onLink) }
    if (view.tail.isNotEmpty()) CodeBlock(view.tail.joinToString("\n"), "output", maxLines = TAIL_LINES, onLink = onLink)
}

/** The last lines of output a `BashOutput` / `TaskOutput` read. */
@Composable
internal fun TaskOutputLines(output: String, onLink: LinkHandler) {
    val last = remember(output) { output.trimEnd().lines().takeLast(TAIL_LINES).joinToString("\n") }
    if (last.isNotBlank()) CodeBlock(last, "output", maxLines = TAIL_LINES, onLink = onLink)
}

private const val TAIL_LINES = 20

@Composable
private fun PathLink(path: String, onLink: LinkHandler) {
    if (path.isBlank()) return
    TextButton(onClick = { onLink.open(FILE_LINK + path) }, modifier = Modifier.padding(0.dp)) {
        Text(path, style = Mono, color = MaterialTheme.colorScheme.primary, maxLines = 2, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
private fun ToolBody(call: ToolCall, onLink: LinkHandler, subagents: Subagents, depth: Int) {
    when (call.kind) {
        ToolKind.Bash -> {
            CodeBlock(call.str("command"), "sh", onLink = onLink)
            ResultText(call, onLink)
        }
        ToolKind.Read, ToolKind.NotebookEdit -> {
            PathLink(call.str("file_path").ifBlank { call.str("notebook_path") }, onLink)
            ResultText(call, onLink, maxLines = 30, lang = call.str("file_path").substringAfterLast('.', ""))
        }
        ToolKind.Edit, ToolKind.MultiEdit, ToolKind.Write -> {
            PathLink(call.str("file_path"), onLink)
            for ((old, new) in editsOf(call)) DiffView(old, new)
            if (call.result?.isError == true) ResultText(call, onLink)
        }
        ToolKind.Grep, ToolKind.Glob -> {
            LinkedText(listOf(call.str("pattern"), call.str("path"), call.str("glob")).filter { it.isNotBlank() }.joinToString("  in  "), onLink, style = Mono)
            ResultText(call, onLink, maxLines = 30)
        }
        ToolKind.WebFetch, ToolKind.WebSearch -> {
            val target = call.str("url").ifBlank { call.str("query") }
            if (call.kind == ToolKind.WebFetch) TextButton(onClick = { onLink.open(target) }) { Text(target, maxLines = 1, overflow = TextOverflow.Ellipsis) }
            else LinkedText(target, onLink, style = MaterialTheme.typography.bodyMedium.copy(fontWeight = FontWeight.Medium))
            call.result?.let { if (it.text.isNotBlank()) MarkdownText(it.text, onLink, style = MaterialTheme.typography.bodyMedium) }
        }
        ToolKind.TodoWrite -> TodoList(call)
        ToolKind.AskUserQuestion -> {
            for (q in questionsOf(call.input)) {
                MarkdownText(q.question, onLink, style = MaterialTheme.typography.bodyLarge.copy(fontWeight = FontWeight.Medium))
                for (o in q.options) MarkdownText("• " + o.label + (o.description?.takeIf { it.isNotBlank() }?.let { " — $it" } ?: ""), onLink, style = MaterialTheme.typography.bodyMedium.copy(color = MaterialTheme.colorScheme.onSurfaceVariant))
            }
            call.result?.let { LinkedText("Answer: " + it.text, onLink, style = MaterialTheme.typography.bodyMedium.copy(fontWeight = FontWeight.SemiBold)) }
        }
        ToolKind.ExitPlanMode -> MarkdownText(call.str("plan"), onLink, style = MaterialTheme.typography.bodyMedium)
        ToolKind.Agent -> AgentBody(call, onLink, subagents, depth)
        else -> {
            if (call.input.isNotEmpty()) CodeBlock(pretty.encodeToString(JsonElement.serializer(), call.input), "json", maxLines = 30, onLink = onLink)
            ResultText(call, onLink)
        }
    }
}

@Composable
private fun AgentBody(call: ToolCall, onLink: LinkHandler, subagents: Subagents, depth: Int) {
    val prompt = call.str("prompt")
    if (prompt.isNotBlank()) LinkedText(prompt, onLink, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 6)
    val agent = subagents.agentOf(call)
    val rows = agent?.let { subagents.items[it] }.orEmpty()
    if (agent != null && rows.isEmpty()) LaunchedEffect(agent) { subagents.load(agent) }
    if (rows.isNotEmpty() && depth < 2) {
        Row(Modifier.height(IntrinsicSize.Min)) {
            Box(Modifier.width(2.dp).fillMaxHeight().background(MaterialTheme.colorScheme.outlineVariant))
            Spacer(Modifier.width(10.dp))
            Column(Modifier.weight(1f)) {
                val shown = rows.takeLast(40)
                if (rows.size > shown.size) Text("${rows.size - shown.size} earlier steps", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                for (r in groupTools(shown)) {
                    when (r) {
                        is Row.One -> ItemRow(r.item, onLink, subagents, depth + 1)
                        is Row.Group -> ToolGroupRow(r, onLink, subagents, depth + 1)
                    }
                }
            }
        }
    }
    call.result?.let { if (it.text.isNotBlank()) MarkdownText(it.text, onLink, style = MaterialTheme.typography.bodyMedium) }
}

@Composable
private fun TodoList(call: ToolCall) {
    val c = LocalStatusColors.current
    for (t in todosOf(call.input)) {
        val (mark, color) = when (t.status) {
            "completed" -> "☑" to c.done
            "in_progress" -> "◐" to c.working
            else -> "☐" to MaterialTheme.colorScheme.onSurfaceVariant
        }
        Row {
            Text(mark, color = color, maxLines = 1, softWrap = false, modifier = Modifier.widthIn(min = 22.dp).padding(end = Spacing.xs))
            Text(
                if (t.status == "in_progress") t.activeForm ?: t.content else t.content,
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = if (t.status == "in_progress") FontWeight.SemiBold else null,
                color = if (t.status == "completed") MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.onSurface,
            )
        }
    }
}

@Composable
fun DiffView(old: String, new: String) {
    val lines = remember(old, new) { lineDiff(old, new).take(300) }
    val c = LocalStatusColors.current
    Surface(shape = MaterialTheme.shapes.small, color = MaterialTheme.colorScheme.surfaceContainerHighest, modifier = Modifier.fillMaxWidth()) {
        // Added and removed lines are tinted across the whole card (or the longest line, when wider).
        BoxWithConstraints {
        val minWidth = maxWidth
        Column(Modifier.horizontalScroll(rememberScrollState()).widthIn(min = minWidth).width(IntrinsicSize.Max).padding(vertical = 6.dp)) {
            for (l in lines) {
                val (prefix, bg) = when (l.op) {
                    DiffOp.Add -> "+ " to c.done.copy(alpha = 0.16f)
                    DiffOp.Del -> "- " to c.failed.copy(alpha = 0.16f)
                    DiffOp.Same -> "  " to null
                }
                Text(
                    prefix + l.text,
                    style = Mono,
                    softWrap = false,
                    modifier = Modifier.fillMaxWidth().then(if (bg != null) Modifier.background(bg) else Modifier).padding(horizontal = 10.dp),
                )
            }
        }
        }
    }
}

/**
 * Back-to-back tool calls as one compact row (D54): a dot per call and "6 tool calls · Bash ×3, …";
 * a running call shows what it does. Tapping opens the individual cards, which keep their own
 * open state. Keyed by the group's first call, so calls streaming in keep an open group open.
 */
@Composable
fun ToolGroupRow(group: Row.Group, onLink: LinkHandler, subagents: Subagents, depth: Int = 0) {
    var open by rememberSaveable(group.key) { mutableStateOf(false) }
    val c = LocalStatusColors.current
    Surface(
        onClick = { open = !open },
        shape = MaterialTheme.shapes.small,
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth().padding(vertical = 3.dp).animateContentSize(),
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 9.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Row(horizontalArrangement = Arrangement.spacedBy(3.dp), verticalAlignment = Alignment.CenterVertically) {
                    for (call in group.calls.takeLast(10)) {
                        val color = when {
                            call.active -> c.working
                            call.failed -> c.failed
                            else -> c.done
                        }
                        Box(Modifier.size(7.dp).clip(CircleShape).background(color))
                    }
                }
                Spacer(Modifier.width(10.dp))
                Text(
                    groupSummary(group.calls),
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                Text(if (open) "▾" else "▸", style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            val running = group.running?.takeIf { LocalTranscriptLive.current }
            if (running != null && !open) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 1.5.dp)
                    Spacer(Modifier.width(8.dp))
                    Text(
                        running.shortName + (running.summary.takeIf { it.isNotBlank() }?.let { " · $it" } ?: ""),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (open) {
                Column {
                    for (m in group.members) ItemRow(m, onLink, subagents, depth)
                }
            }
        }
    }
}
