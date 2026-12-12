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
        is Item.UserText -> UserBubble(item, onLink)
        is Item.AssistantText -> MarkdownText(item.text, onLink, Modifier.fillMaxWidth().padding(vertical = 4.dp))
        is Item.Thinking -> ThinkingRow(item.text)
        is Item.Tool -> ToolCard(item.call, onLink, subagents, depth)
    }
}

@Composable
private fun UserBubble(item: Item.UserText, onLink: LinkHandler) {
    Box(Modifier.fillMaxWidth().padding(vertical = 6.dp), contentAlignment = Alignment.CenterEnd) {
        Surface(
            shape = MaterialTheme.shapes.large,
            color = MaterialTheme.colorScheme.primaryContainer,
            modifier = Modifier.widthIn(max = 340.dp),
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

private fun label(kind: ToolKind, call: ToolCall): String = when (kind) {
    ToolKind.Agent -> "Agent" + (call.str("subagent_type").takeIf { it.isNotBlank() }?.let { " · $it" } ?: "")
    ToolKind.AskUserQuestion -> "Question"
    ToolKind.ExitPlanMode -> "Plan"
    ToolKind.TodoWrite -> "Todos"
    ToolKind.Mcp -> call.name.removePrefix("mcp__").substringBefore("__") + " · " + call.shortName
    else -> call.shortName
}

@Composable
private fun StatusDot(call: ToolCall) {
    val c = LocalStatusColors.current
    when {
        call.running -> CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 1.5.dp)
        else -> Box(Modifier.size(9.dp).clip(CircleShape).background(if (call.result!!.isError) c.failed else c.done))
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
            Row(verticalAlignment = Alignment.CenterVertically) {
                StatusDot(call)
                Spacer(Modifier.width(8.dp))
                // Capped so a long MCP name cannot push the summary off the card.
                Text(label(kind, call), style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.widthIn(max = 200.dp))
                Spacer(Modifier.width(Spacing.s))
                Text(
                    call.summary,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
            }
            if (open) ToolBody(call, onLink, subagents, depth)
        }
    }
}

@Composable
private fun ResultText(call: ToolCall, maxLines: Int = 40, lang: String = "") {
    val r = call.result ?: return
    if (r.text.isBlank() && r.images == 0) return
    if (r.isError) {
        // Output keeps its lines whole and scrolls sideways, like a code block.
        Text(r.text, style = Mono, color = MaterialTheme.colorScheme.error, maxLines = maxLines, softWrap = false, modifier = Modifier.horizontalScroll(rememberScrollState()))
    } else if (r.text.isNotBlank()) {
        CodeBlock(r.text + if (r.truncated) "\n…" else "", lang, maxLines = maxLines)
    }
    if (r.images > 0) Text("${r.images} image(s) in the result", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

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
            CodeBlock(call.str("command"), "sh")
            ResultText(call)
        }
        ToolKind.Read, ToolKind.NotebookEdit -> {
            PathLink(call.str("file_path").ifBlank { call.str("notebook_path") }, onLink)
            ResultText(call, maxLines = 30, lang = call.str("file_path").substringAfterLast('.', ""))
        }
        ToolKind.Edit, ToolKind.MultiEdit, ToolKind.Write -> {
            PathLink(call.str("file_path"), onLink)
            for ((old, new) in editsOf(call)) DiffView(old, new)
            if (call.result?.isError == true) ResultText(call)
        }
        ToolKind.Grep, ToolKind.Glob -> {
            Text(listOf(call.str("pattern"), call.str("path"), call.str("glob")).filter { it.isNotBlank() }.joinToString("  in  "), style = Mono)
            ResultText(call, maxLines = 30)
        }
        ToolKind.WebFetch, ToolKind.WebSearch -> {
            val target = call.str("url").ifBlank { call.str("query") }
            if (call.kind == ToolKind.WebFetch) TextButton(onClick = { onLink.open(target) }) { Text(target, maxLines = 1, overflow = TextOverflow.Ellipsis) }
            else Text(target, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium)
            call.result?.let { if (it.text.isNotBlank()) MarkdownText(it.text, onLink, style = MaterialTheme.typography.bodyMedium) }
        }
        ToolKind.TodoWrite -> TodoList(call)
        ToolKind.AskUserQuestion -> {
            for (q in questionsOf(call.input)) {
                Text(q.question, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium)
                for (o in q.options) Text("• " + o.label, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
            call.result?.let { Text("Answer: " + it.text, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.SemiBold) }
        }
        ToolKind.ExitPlanMode -> MarkdownText(call.str("plan"), onLink, style = MaterialTheme.typography.bodyMedium)
        ToolKind.Agent -> AgentBody(call, onLink, subagents, depth)
        else -> {
            if (call.input.isNotEmpty()) CodeBlock(pretty.encodeToString(JsonElement.serializer(), call.input), "json", maxLines = 30)
            ResultText(call)
        }
    }
}

@Composable
private fun AgentBody(call: ToolCall, onLink: LinkHandler, subagents: Subagents, depth: Int) {
    val prompt = call.str("prompt")
    if (prompt.isNotBlank()) Text(prompt, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 6, overflow = TextOverflow.Ellipsis)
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
                            call.running -> c.working
                            call.result!!.isError -> c.failed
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
            val running = group.running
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
