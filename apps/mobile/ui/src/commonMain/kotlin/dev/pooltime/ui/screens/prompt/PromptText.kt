package dev.pooltime.ui.screens.prompt

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListLayoutInfo
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import dev.pooltime.core.prompt.Mark
import dev.pooltime.core.prompt.Piece
import dev.pooltime.core.prompt.PromptLine
import dev.pooltime.core.prompt.beforeLine
import dev.pooltime.core.prompt.deleteLines
import dev.pooltime.core.prompt.deletesLine
import dev.pooltime.core.prompt.hintLines
import dev.pooltime.core.prompt.lineId
import dev.pooltime.core.prompt.linesOf
import dev.pooltime.core.prompt.plainly
import dev.pooltime.core.prompt.saysField
import dev.pooltime.core.prompt.startOf
import dev.pooltime.core.prompt.straight
import dev.pooltime.core.prompt.typeNote
import dev.pooltime.core.prompt.wants
import dev.pooltime.core.proto.PermissionPrompt
import dev.pooltime.core.sessions.tilde
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Mono
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.launch

/** Test tag of what a prompt asks. */
const val PROMPT_TEXT = "prompt-text"

/** A row of what a prompt asks. [id] is the same on every screen that shows it: a line's is its [lineId]. */
private sealed class Part(val id: Long) {
    class Title(val text: String, val odd: Boolean) : Part(-1)

    /** What is easily overlooked. */
    class Hint(n: Int, val text: String) : Part(-100L - n)
    class Deletes(val text: String, val first: Int) : Part(-2)

    /** The name of the field under it. */
    class Name(field: Int, val text: String, val odd: Boolean, val note: String?) : Part(-1_000L - field)

    /** One line of a field. [digits]: of the longest line number, 0 to show none. */
    class Code(field: Int, val line: PromptLine, val digits: Int, val first: Boolean, val last: Boolean) : Part(lineId(field, line.number))
    class Says(val lines: List<PromptLine>) : Part(-3)
    class Dim(id: Long, val text: String, val odd: Boolean) : Part(id)
}

/** Fields whose name goes without saying when they are all there is. */
private val Plain = setOf("command", "path", "file_path", "name")

private fun partsOf(p: PermissionPrompt, title: Boolean, now: Long): List<Part> = buildList {
    if (title) add(Part.Title("Stands still: wants to ${wants(p)}", "tool" in p.oddIn))
    hintLines(p).forEachIndexed { i, it -> add(Part.Hint(i, it)) }
    deletesLine(p)?.let { add(Part.Deletes(it, deleteLines(p).first())) }
    // What a session says a command is for comes after it, in words.
    val says = saysField(p)
    val several = p.input.count { it !== says } > 1
    p.input.forEachIndexed { field, f ->
        if (f === says) return@forEachIndexed
        val note = typeNote(f)
        if (several || f.name !in Plain || f.oddName || note != null) add(Part.Name(field, plainly(f.name), f.oddName, note))
        val lines = linesOf(f)
        val digits = if (lines.size > 1) lines.last().number.toString().length else 0
        lines.forEachIndexed { i, l -> add(Part.Code(field, l, digits, i == 0, i == lines.lastIndex)) }
    }
    if (says != null) add(Part.Says(linesOf(says)))
    p.agent?.let { add(Part.Dim(-4, "Asked by its subagent ${plainly(it)}", "agent" in p.oddIn)) }
    if (p.cwd.isNotBlank()) add(Part.Dim(-5, "In ${plainly(tilde(p.cwd))}", "cwd" in p.oddIn))
    beforeLine(p, now)?.let { add(Part.Dim(-6, it, false)) }
}

/**
 * All that [p] asks, with everything in it that is easily overlooked marked. It scrolls; [onSeen]
 * says which parts of it were on screen to their end, and which there are. What a jump to a line
 * passes over was not.
 */
@Composable
internal fun PromptText(p: PermissionPrompt, title: Boolean, now: Long, dimmed: Boolean, onSeen: (parts: List<Long>, all: List<Long>) -> Unit, modifier: Modifier = Modifier, padding: PaddingValues = PaddingValues()) {
    // The age in it counts minutes.
    val parts = remember(p, title, now / 60_000) { partsOf(p, title, now) }
    val list = rememberLazyListState()
    val seen by rememberUpdatedState(onSeen)
    var jumping by remember { mutableStateOf(false) }
    val sight = remember { Sight() }
    LaunchedEffect(list, parts) {
        val all = parts.map { it.id }
        snapshotFlow { if (jumping) null else list.layoutInfo }.collect { info ->
            // Laid out for what was there before.
            if (info == null || info.totalItemsCount != all.size) return@collect
            sight.look(info).ifEmpty { null }?.let { rows -> seen(rows.map(all::get), all) }
        }
    }
    val scope = rememberCoroutineScope()
    val go = {
        val at = parts.indexOfFirst { it is Part.Code && it.line.deletes }
        if (at >= 0) scope.launch {
            jumping = true
            try { list.animateScrollToItem((at - 2).coerceAtLeast(0)) } finally { jumping = false }
        }
        Unit
    }
    LazyColumn(modifier.fillMaxWidth().testTag(PROMPT_TEXT).alpha(if (dimmed) 0.55f else 1f), state = list, contentPadding = padding) {
        itemsIndexed(parts) { i, part -> PartRow(part, after = parts.getOrNull(i - 1), go) }
    }
}

/** Which rows of a list were on screen, each in all its height: a tall one may be seen piece by piece. */
private class Sight {
    /** By row: its height, and how much of it was on screen from its top and from its bottom. */
    private val parts = HashMap<Int, IntArray>()

    /** The rows that are now known to have been on screen whole. */
    fun look(info: LazyListLayoutInfo): List<Int> {
        val bottom = info.viewportEndOffset - info.afterContentPadding
        return info.visibleItemsInfo.mapNotNull { row ->
            val from = (info.viewportStartOffset - row.offset).coerceAtLeast(0)
            val to = (bottom - row.offset).coerceAtMost(row.size)
            if (to <= from) return@mapNotNull null
            val p = parts[row.index]?.takeIf { it[0] == row.size } ?: intArrayOf(row.size, 0, 0).also { parts[row.index] = it }
            if (from <= p[1]) p[1] = maxOf(p[1], to)
            if (to >= row.size - p[2]) p[2] = maxOf(p[2], row.size - from)
            row.index.takeIf { p[1] + p[2] >= row.size }
        }
    }
}

@Composable
private fun PartRow(part: Part, after: Part?, onGo: () -> Unit) {
    val c = MaterialTheme.colorScheme
    val t = MaterialTheme.typography
    when (part) {
        is Part.Title -> Text(marked(part.text, part.odd), style = t.bodyLarge.copy(fontSize = t.bodyLarge.fontSize * 1.06f, textDirection = TextDirection.Ltr), fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(bottom = Spacing.s))
        is Part.Hint -> Text(part.text, style = t.bodyMedium, color = LocalStatusColors.current.needsInput, modifier = Modifier.padding(horizontal = Spacing.xxs).padding(bottom = Spacing.s))
        is Part.Deletes -> FlowRow(Modifier.fillMaxWidth().padding(horizontal = Spacing.xxs), horizontalArrangement = Arrangement.SpaceBetween, itemVerticalAlignment = Alignment.CenterVertically) {
            Text(part.text, style = t.labelLarge, fontWeight = FontWeight.SemiBold, color = c.error, modifier = Modifier.padding(vertical = Spacing.xs))
            Text("Go to ${part.first} ›", style = t.labelLarge, color = c.primary, modifier = Modifier.clip(MaterialTheme.shapes.extraSmall).clickable(onClick = onGo).heightIn(min = 40.dp).padding(horizontal = Spacing.xs, vertical = Spacing.s))
        }
        is Part.Name -> Text(
            buildAnnotatedString {
                append(marked(part.text, part.odd))
                part.note?.let { append(" · $it") }
            },
            style = t.labelMedium.copy(textDirection = TextDirection.Ltr), color = c.onSurfaceVariant, modifier = Modifier.padding(start = Spacing.xxs, top = if (after is Part.Code) Spacing.s else 0.dp, bottom = Spacing.xs),
        )
        is Part.Code -> CodeLine(part)
        is Part.Says -> Text(
            buildAnnotatedString {
                withStyle(SpanStyle(color = c.onSurface, fontWeight = FontWeight.Medium)) { append("It says: ") }
                part.lines.forEachIndexed { i, l ->
                    if (i > 0) append("\n")
                    append(shown(l))
                }
            },
            style = t.bodyMedium.copy(textDirection = TextDirection.Ltr), color = c.onSurfaceVariant, modifier = Modifier.padding(start = Spacing.xxs, end = Spacing.xxs, top = Spacing.s),
        )
        is Part.Dim -> Text(marked(part.text, part.odd), style = t.bodyMedium.copy(textDirection = TextDirection.Ltr), color = c.onSurfaceVariant, modifier = Modifier.padding(start = Spacing.xxs, end = Spacing.xxs, top = if (after is Part.Code) Spacing.s else Spacing.xxs))
    }
}

@Composable
private fun CodeLine(part: Part.Code) {
    val c = MaterialTheme.colorScheme
    val r = 12.dp
    val shape = RoundedCornerShape(if (part.first) r else 0.dp, if (part.first) r else 0.dp, if (part.last) r else 0.dp, if (part.last) r else 0.dp)
    val deletes = part.line.deletes
    val rule = c.error
    Column(Modifier.fillMaxWidth().clip(shape).background(c.surfaceContainerHigh).padding(top = if (part.first) 10.dp else 0.dp, bottom = if (part.last) 10.dp else 0.dp)) {
        Row(
            Modifier.fillMaxWidth()
                .then(if (deletes) Modifier.background(c.errorContainer).drawBehind { drawRect(rule, size = Size(3.dp.toPx(), size.height)) } else Modifier)
                .padding(horizontal = Spacing.m),
        ) {
            if (part.digits > 0) {
                val measurer = rememberTextMeasurer()
                val width = with(LocalDensity.current) { remember(part.digits, this) { measurer.measure("0".repeat(part.digits), Mono).size.width.toDp() } }
                Text("${part.line.number}", style = Mono, color = if (deletes) c.error else c.onSurfaceVariant.copy(alpha = 0.7f), textAlign = TextAlign.End, softWrap = false, modifier = Modifier.width(width + 1.dp))
                androidx.compose.foundation.layout.Spacer(Modifier.width(Spacing.m))
            }
            Text(shown(part.line), style = Mono.copy(textDirection = TextDirection.Ltr), color = if (deletes) c.error else c.onSurface, modifier = Modifier.weight(1f))
        }
    }
}

/** [line] with its marks. Where letters would turn it around, it is held to the order it is stored in. */
@Composable
private fun shown(line: PromptLine): AnnotatedString {
    val odd = oddStyle()
    val blank = SpanStyle(color = LocalStatusColors.current.needsInput)
    return buildAnnotatedString {
        if (line.turned) append('\u202D')
        for (p: Piece in line.pieces) when (p.mark) {
            Mark.None -> append(p.text)
            Mark.Odd -> withStyle(odd) { append(p.text) }
            Mark.Blank -> withStyle(blank) { append(p.text) }
        }
        if (line.turned) append('\u202C')
    }
}

/** [text], left to right, marked as a whole when a character in it may only look like another. */
@Composable
private fun marked(text: String, odd: Boolean): AnnotatedString {
    val style = oddStyle()
    return buildAnnotatedString { if (odd) withStyle(style) { append(straight(text)) } else append(straight(text)) }
}

@Composable
private fun oddStyle(): SpanStyle {
    val amber = LocalStatusColors.current.needsInput
    return SpanStyle(background = amber.copy(alpha = 0.28f), color = MaterialTheme.colorScheme.onSurface, fontWeight = FontWeight.Bold, textDecoration = TextDecoration.Underline)
}

/** The tool and the start of what [p] is about, on one line: for a list, where nothing is allowed. */
internal fun lineOf(p: PermissionPrompt): String = straight(listOf(plainly(p.tool), startOf(p, 400)).filter { it.isNotEmpty() }.joinToString(" · "))
