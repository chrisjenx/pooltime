package dev.pooltime.ui.screens.prompt

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListItemInfo
import androidx.compose.foundation.lazy.LazyListLayoutInfo
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.unit.toSize
import dev.pooltime.ui.components.LocalPromptGuard
import dev.pooltime.ui.components.SaysPrompt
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
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import dev.pooltime.core.prompt.Mark
import dev.pooltime.core.prompt.Piece
import dev.pooltime.core.prompt.PromptLine
import dev.pooltime.core.prompt.agentLine
import dev.pooltime.core.prompt.beforeLine
import dev.pooltime.core.prompt.deletesLine
import dev.pooltime.core.prompt.hintLine
import dev.pooltime.core.prompt.lineId
import dev.pooltime.core.prompt.linesLine
import dev.pooltime.core.prompt.linesOf
import dev.pooltime.core.prompt.mainField
import dev.pooltime.core.prompt.othersLine
import dev.pooltime.core.prompt.plainly
import dev.pooltime.core.prompt.saysField
import dev.pooltime.core.prompt.startOf
import dev.pooltime.core.prompt.straight
import dev.pooltime.core.prompt.typeNote
import dev.pooltime.core.prompt.wants
import dev.pooltime.core.proto.PermissionPrompt
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Mono
import dev.pooltime.ui.theme.Spacing

/** Test tag of what a prompt asks. */
const val PROMPT_TEXT = "prompt-text"

/** A row of what a prompt asks. [id] is the same on every screen that shows it: a line's is its [lineId]. */
private sealed class Part(val id: Long) {
    class Title(val text: String, val odd: Boolean) : Part(-1)

    /** What is easily overlooked. */
    class Hint(val text: String) : Part(-7)
    class Deletes(val text: String) : Part(-2)

    /** The name of the field under it. */
    class Name(field: Int, val text: String, val odd: Boolean, val note: String?) : Part(-1_000L - field)

    /** One line of a field. [digits]: of the longest line number, 0 to show none. */
    class Code(field: Int, val line: PromptLine, val digits: Int, val first: Boolean, val last: Boolean) : Part(lineId(field, line.number))
    class Says(val lines: List<PromptLine>) : Part(-3)

    /** [id]: -4 the subagent, -5 the folder, -6 the same before, -8 which lines these are, -9 the other fields, -10 that there is nothing. */
    class Dim(id: Long, val text: String, val odd: Boolean) : Part(id)
}

/** Fields whose name goes without saying when they are all there is. */
private val Plain = setOf("command", "path", "file_path", "name")

/** So long a text doesn't show at once: where in it something is deleted is said before. */
private const val LONG = 12

/** So much is shown of a call that can't be allowed from here. */
private const val FIRST_LINES = 8

/** The folder, among what there is to see of a call. */
internal const val FOLDER_PART = -5L

/** [folder]: what is said of where it is made ([folderLine]). Never empty: what has no row can't be read. */
private fun partsOf(p: PermissionPrompt, title: Boolean, folder: String?, now: Long): List<Part> =
    rowsOf(p, title, folder, now).ifEmpty { listOf(Part.Dim(-10, "No input", false)) }

private fun rowsOf(p: PermissionPrompt, title: Boolean, folder: String?, now: Long): List<Part> = buildList {
    if (title) add(Part.Title("Wants to ${wants(p)}", "tool" in p.oddIn))
    fun whoAndWhere() {
        agentLine(p)?.let { add(Part.Dim(-4, it, "agent" in p.oddIn)) }
        folder?.let { add(Part.Dim(FOLDER_PART, it, "cwd" in p.oddIn)) }
    }
    if (!p.allowable) {
        // The start of what it is about, and what there is besides: never as if that were all.
        val f = mainField(p) ?: p.input.maxByOrNull { it.text.length }
        val all = f?.let(::linesOf).orEmpty()
        val lines = all.take(FIRST_LINES)
        if (lines.size < all.size || p.input.any { it !== f && it.deletes.isNotEmpty() }) deletesLine(p)?.let { add(Part.Deletes(it)) }
        if (f != null && (f.name !in Plain || f.oddName)) add(Part.Name(0, plainly(f.name), f.oddName, typeNote(f)))
        val digits = if (all.size > 1) lines.last().number.toString().length else 0
        lines.forEachIndexed { i, l -> add(Part.Code(0, l, digits, i == 0, i == lines.lastIndex)) }
        linesLine(p, lines, all)?.let { add(Part.Dim(-8, it, false)) }
        othersLine(p, f)?.let { add(Part.Dim(-9, it, p.input.any { o -> o !== f && o.oddName })) }
        whoAndWhere()
        return@buildList
    }
    hintLine(p)?.let { add(Part.Hint(it)) }
    if (p.input.any { f -> f.deletes.isNotEmpty() && f.text.count { it == '\n' } >= LONG }) deletesLine(p)?.let { add(Part.Deletes(it)) }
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
    whoAndWhere()
    beforeLine(p, now)?.let { add(Part.Dim(-6, it, false)) }
}

/**
 * All that [p] asks, with everything in it that is easily overlooked marked. It scrolls; [onSeen]
 * says which parts of it were on screen to their end, and which there are. Of one that can't
 * be allowed only the first lines show, and what there is besides.
 */
@Composable
internal fun PromptText(p: PermissionPrompt, title: Boolean, folder: String?, now: Long, onSeen: (parts: List<Long>, all: List<Long>) -> Unit, modifier: Modifier = Modifier, padding: PaddingValues = PaddingValues()) {
    // The age in it counts minutes.
    val parts = remember(p, title, folder, now / 60_000) { partsOf(p, title, folder, now) }
    val list = rememberLazyListState()
    val seen by rememberUpdatedState(onSeen)
    val sight = remember { Sight() }
    // Where the list is in the window: a banner may stand over some of it.
    val guard = LocalPromptGuard.current
    var at by remember { mutableStateOf<Rect?>(null) }
    // As far down as there is text in it.
    var text by remember { mutableStateOf(Rect.Zero) }
    SaysPrompt(text)
    LaunchedEffect(list, parts, guard) {
        val all = parts.map { it.id }
        snapshotFlow { Triple(list.layoutInfo, at, guard.floats()) }.collect { (info, at, floats) ->
            // Laid out for what was there before.
            if (info.totalItemsCount != all.size || at == null) return@collect
            fun hidden(row: LazyListItemInfo): Boolean {
                val top = at.top + row.offset - info.viewportStartOffset
                return floats.any { it.overlaps(Rect(at.left, top, at.right, top + row.size)) }
            }
            info.visibleItemsInfo.lastOrNull()?.let { text = at.copy(bottom = minOf(at.bottom, at.top + it.offset + it.size - info.viewportStartOffset)) }
            sight.look(info, ::hidden).ifEmpty { null }?.let { rows -> seen(rows.map(all::get), all) }
        }
    }
    LazyColumn(modifier.fillMaxWidth().testTag(PROMPT_TEXT).onGloballyPositioned { at = Rect(it.positionInWindow(), it.size.toSize()) }, state = list, contentPadding = padding) {
        itemsIndexed(parts) { i, part -> PartRow(part, after = parts.getOrNull(i - 1), whole = p.allowable) }
    }
}

/** Which rows of a list were on screen, each in all its height: a tall one may be seen piece by piece. */
private class Sight {
    /** By row: its height, and how much of it was on screen from its top and from its bottom. */
    private val parts = HashMap<Int, IntArray>()

    /** The rows that are now known to have been on screen whole, but for those [hidden] by something now. */
    fun look(info: LazyListLayoutInfo, hidden: (LazyListItemInfo) -> Boolean): List<Int> {
        val bottom = info.viewportEndOffset - info.afterContentPadding
        return info.visibleItemsInfo.filterNot(hidden).mapNotNull { row ->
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
private fun PartRow(part: Part, after: Part?, whole: Boolean) {
    val c = MaterialTheme.colorScheme
    val t = MaterialTheme.typography
    when (part) {
        is Part.Title -> Text(marked(part.text, part.odd), style = t.bodyLarge.copy(fontSize = t.bodyLarge.fontSize * 1.06f, textDirection = TextDirection.Ltr), fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(bottom = Spacing.s))
        is Part.Hint -> Text(part.text, style = t.bodyMedium, color = LocalStatusColors.current.needsInput, modifier = Modifier.padding(horizontal = Spacing.xxs).padding(bottom = Spacing.s))
        is Part.Deletes -> Text(part.text, style = t.labelLarge, fontWeight = FontWeight.SemiBold, color = c.error, modifier = Modifier.padding(horizontal = Spacing.xxs).padding(bottom = Spacing.s))
        is Part.Name -> Text(
            buildAnnotatedString {
                append(marked(part.text, part.odd))
                part.note?.let { append(" · $it") }
            },
            style = t.labelMedium.copy(textDirection = TextDirection.Ltr), color = c.onSurfaceVariant, modifier = Modifier.padding(start = Spacing.xxs, top = if (after is Part.Code) Spacing.s else 0.dp, bottom = Spacing.xs),
        )
        is Part.Code -> CodeLine(part, if (whole) Int.MAX_VALUE else 2)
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
private fun CodeLine(part: Part.Code, most: Int) {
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
            Text(shown(part.line), style = Mono.copy(textDirection = TextDirection.Ltr), color = if (deletes) c.error else c.onSurface, maxLines = most, overflow = if (most == Int.MAX_VALUE) TextOverflow.Clip else TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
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

/** The start of what [p] is about, on one line: for a list, where nothing is allowed. */
internal fun lineOf(p: PermissionPrompt): String = straight(startOf(p, 400))
