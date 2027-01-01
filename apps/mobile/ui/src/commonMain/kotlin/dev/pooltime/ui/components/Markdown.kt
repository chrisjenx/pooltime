package dev.pooltime.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.widthIn
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.unit.Constraints
import dev.pooltime.ui.theme.Spacing
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Done
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import dev.pooltime.core.markdown.MdBlock
import dev.pooltime.core.markdown.Span
import dev.pooltime.core.markdown.Tok
import dev.pooltime.core.markdown.asking
import dev.pooltime.core.markdown.highlight
import dev.pooltime.core.markdown.parseMarkdown
import dev.pooltime.core.transcript.codeSpanPath
import dev.pooltime.core.transcript.fileLinks
import dev.pooltime.core.transcript.linkTargetPath
import androidx.compose.runtime.compositionLocalOf
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Mono

/** Where a tapped link goes: a URL to the browser, a file path to the file viewer. */
@Immutable
fun interface LinkHandler {
    fun open(target: String)
}

/**
 * `file:` + a file reference for links to files on the session's machine: absolute, `~/…` or
 * relative to the session's folder (the screen resolves it, see `resolveFilePath`).
 */
const val FILE_LINK = "file:"

/** Messages already parsed off the main thread (by text), from the transcript's view model. */
val LocalParsedMarkdown = compositionLocalOf<Map<String, List<MdBlock>>> { emptyMap() }

@Composable
fun MarkdownText(text: String, onLink: LinkHandler, modifier: Modifier = Modifier, style: TextStyle = MaterialTheme.typography.bodyLarge) = MarkdownText(text, onLink, modifier, style, asks = false)

/** A question's text: as any markdown, with the sentence that asks in bold. */
@Composable
fun QuestionText(text: String, onLink: LinkHandler, modifier: Modifier = Modifier, style: TextStyle = MaterialTheme.typography.bodyLarge) = MarkdownText(text, onLink, modifier, style, asks = true)

@Composable
private fun MarkdownText(text: String, onLink: LinkHandler, modifier: Modifier, style: TextStyle, asks: Boolean) {
    val pre = LocalParsedMarkdown.current[text]
    val (parts, ask) = remember(text, pre, asks) {
        val blocks = pre ?: parseMarkdown(text)
        groupTables(blocks) to if (asks) asking(blocks)?.let { blocks[it.block] to it.range } else null
    }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(Spacing.s)) {
        for (p in parts) {
            when (p) {
                is MdPart.One -> Block(p.block, onLink, style, bold = ask?.takeIf { it.first === p.block }?.second)
                is MdPart.Table -> Table(p.rows, onLink)
            }
        }
    }
}

/** A run of table rows renders as one table (shared column widths, one sideways scroll). */
private sealed interface MdPart {
    data class One(val block: MdBlock) : MdPart
    data class Table(val rows: List<MdBlock.TableRow>) : MdPart
}

private fun groupTables(blocks: List<MdBlock>): List<MdPart> {
    val out = mutableListOf<MdPart>()
    val run = mutableListOf<MdBlock.TableRow>()
    fun flush() {
        if (run.isNotEmpty()) out += MdPart.Table(run.toList())
        run.clear()
    }
    for (b in blocks) {
        if (b is MdBlock.TableRow) run += b else {
            flush()
            out += MdPart.One(b)
        }
    }
    flush()
    return out
}

private val TABLE_MAX_COLUMN = 280.dp
private val TABLE_MIN_COLUMN = 72.dp

/**
 * A markdown table: columns as wide as their content (each at most [TABLE_MAX_COLUMN]); a table
 * narrower than the screen stretches to fill it, a wider one first narrows its columns down to their
 * longest word (at least [TABLE_MIN_COLUMN]) and then scrolls sideways instead of squeezing every
 * cell into a column of single letters.
 */
@Composable
private fun Table(rows: List<MdBlock.TableRow>, onLink: LinkHandler) {
    val cols = rows.maxOf { it.cells.size }.coerceAtLeast(1)
    val linkColor = MaterialTheme.colorScheme.primary
    val codeBg = MaterialTheme.colorScheme.surfaceContainerHighest
    val line = MaterialTheme.colorScheme.outlineVariant
    val headerRule = remember { HeaderRule() }
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val avail = constraints.maxWidth
        Box(Modifier.horizontalScroll(rememberScrollState())) {
            Layout(
                content = {
                    for (r in rows) {
                        for (c in 0 until cols) {
                            Text(
                                r.cells.getOrNull(c)?.let { inline(it, onLink, linkColor, codeBg) } ?: AnnotatedString(""),
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = if (r.header) FontWeight.SemiBold else null,
                            )
                        }
                    }
                },
                modifier = Modifier.drawBehind {
                    // A rule under the header row (the first row's height is stashed below).
                    val y = headerRule.value
                    if (y > 0f) drawLine(line, Offset(0f, y), Offset(size.width, y), 1.dp.toPx())
                },
            ) { measurables, _ ->
                val gap = Spacing.m.roundToPx()
                val rowGap = Spacing.s.roundToPx()
                val maxCol = TABLE_MAX_COLUMN.roundToPx()
                val minCol = TABLE_MIN_COLUMN.roundToPx()
                val natural = IntArray(cols)
                val least = IntArray(cols)
                measurables.forEachIndexed { i, m ->
                    val c = i % cols
                    natural[c] = maxOf(natural[c], m.maxIntrinsicWidth(Int.MAX_VALUE).coerceAtMost(maxCol))
                    least[c] = maxOf(least[c], m.minIntrinsicWidth(Int.MAX_VALUE).coerceIn(minCol, maxCol))
                }
                for (c in 0 until cols) least[c] = least[c].coerceAtMost(natural[c].coerceAtLeast(1))
                val gaps = gap * (cols - 1)
                val target = if (avail == Constraints.Infinity) Int.MAX_VALUE else avail - gaps
                val widths = when {
                    natural.sum() <= target -> {
                        // Stretch to the full width, in proportion to the content.
                        val sum = natural.sum().coerceAtLeast(1)
                        if (target == Int.MAX_VALUE) natural else IntArray(cols) { natural[it] + (target - sum) * natural[it] / sum }
                    }
                    least.sum() >= target -> least
                    else -> {
                        val slack = (natural.sum() - least.sum()).coerceAtLeast(1)
                        val room = target - least.sum()
                        IntArray(cols) { least[it] + (natural[it] - least[it]) * room / slack }
                    }
                }
                val placeables = measurables.mapIndexed { i, m -> m.measure(Constraints.fixedWidth(widths[i % cols].coerceAtLeast(0))) }
                val rowHeights = rows.indices.map { r -> (0 until cols).maxOf { placeables[r * cols + it].height } }
                val width = widths.sum() + gaps
                val height = rowHeights.sum() + rowGap * (rows.size - 1).coerceAtLeast(0)
                headerRule.value = if (rows.firstOrNull()?.header == true && rows.size > 1) rowHeights[0] + rowGap / 2f else 0f
                layout(width, height) {
                    var y = 0
                    rows.indices.forEach { r ->
                        var x = 0
                        for (c in 0 until cols) {
                            placeables[r * cols + c].place(x, y)
                            x += widths[c] + gap
                        }
                        y += rowHeights[r] + rowGap
                    }
                }
            }
        }
    }
}

/** Where a table's header rule goes: written by its measure pass, read when it draws (after layout). */
private class HeaderRule {
    var value: Float = 0f
}

@Composable
private fun Block(b: MdBlock, onLink: LinkHandler, style: TextStyle, bold: IntRange? = null) {
    val linkColor = MaterialTheme.colorScheme.primary
    val codeBg = MaterialTheme.colorScheme.surfaceContainerHighest
    when (b) {
        is MdBlock.Heading -> Text(
            inline(b.text, onLink, linkColor, codeBg),
            style = when (b.level) {
                1 -> MaterialTheme.typography.titleLarge
                2 -> MaterialTheme.typography.titleMedium
                else -> MaterialTheme.typography.titleSmall
            },
            fontWeight = FontWeight.SemiBold,
        )
        is MdBlock.Paragraph -> Text(remember(b, onLink, linkColor, codeBg, bold) { emboldened(inline(b.text, onLink, linkColor, codeBg), bold) }, style = style)
        is MdBlock.Quote -> Row(Modifier.height(IntrinsicSize.Min)) {
            // The bar runs the quote's full height.
            Box(Modifier.width(3.dp).fillMaxHeight().padding(vertical = Spacing.xxs).background(MaterialTheme.colorScheme.outlineVariant))
            Spacer(Modifier.width(10.dp))
            Text(inline(b.text, onLink, linkColor, codeBg), style = style, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        is MdBlock.ListItem -> Row(Modifier.padding(start = (b.depth * 16).dp)) {
            val bullet = when {
                b.checked == true -> "☑"
                b.checked == false -> "☐"
                b.ordered -> "${b.number}."
                else -> "•"
            }
            // A minimum, not a fixed width: "10." at a large font scale must not wrap.
            Text(bullet, style = style, maxLines = 1, softWrap = false, modifier = Modifier.widthIn(min = if (b.ordered) 26.dp else 18.dp).padding(end = Spacing.xs))
            Text(remember(b, onLink, linkColor, codeBg, bold) { emboldened(inline(b.text, onLink, linkColor, codeBg), bold) }, style = style)
        }
        is MdBlock.TableRow -> Table(listOf(b), onLink) // runs are grouped by MarkdownText
        is MdBlock.Code -> CodeBlock(b.code, b.lang)
        MdBlock.Rule -> HorizontalDivider()
    }
}

/** [text] with [range] of it in bold. */
private fun emboldened(text: AnnotatedString, range: IntRange?): AnnotatedString =
    if (range == null) text else buildAnnotatedString {
        append(text)
        addStyle(SpanStyle(fontWeight = FontWeight.SemiBold), range.first, range.last + 1)
    }

/** Inline spans as styled text; links and absolute file paths are tappable. */
fun inline(spans: List<Span>, onLink: LinkHandler, linkColor: Color, codeBg: Color): AnnotatedString = buildAnnotatedString {
    val linkStyle = TextLinkStyles(SpanStyle(color = linkColor, textDecoration = TextDecoration.Underline))
    val struckLink = TextLinkStyles(SpanStyle(color = linkColor, textDecoration = TextDecoration.combine(listOf(TextDecoration.Underline, TextDecoration.LineThrough))))
    var struck = false
    fun link(text: String, target: String) {
        withLink(LinkAnnotation.Clickable(target, if (struck) struckLink else linkStyle) { onLink.open(target) }) { append(text) }
    }
    fun plain(t: String) {
        var last = 0
        for ((range, path) in fileLinks(t)) {
            append(t.substring(last, range.first))
            link(t.substring(range), FILE_LINK + path)
            last = range.last + 1
        }
        append(t.substring(last))
    }
    fun put(spans: List<Span>): Unit = spans.forEach { s -> when (s) {
        is Span.Text -> plain(s.text)
        is Span.Bold -> withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { plain(s.text) }
        is Span.Italic -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { plain(s.text) }
        is Span.Struck -> {
            struck = true
            withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { put(s.of) }
            struck = false
        }
        is Span.Code -> {
            val path = codeSpanPath(s.text)
            withStyle(SpanStyle(fontFamily = FontFamily.Monospace, background = codeBg)) {
                if (path != null) link(s.text, FILE_LINK + path) else append(s.text)
            }
        }
        is Span.Link -> link(s.text, linkTargetPath(s.url)?.let { FILE_LINK + it } ?: s.url)
    } }
    put(spans)
}

private val URL_RE = Regex("""https?://[^\s<>"'`)\]]+[^\s<>"'`)\].,;:!?]""")

/**
 * [text] with its web links and file references tappable (plain text: command output, tool
 * results, prompts). Built off the composition by the caller's `remember`.
 */
fun linkified(text: String, onLink: LinkHandler, linkColor: Color, base: AnnotatedString? = null): AnnotatedString = buildAnnotatedString {
    if (base != null) append(base) else append(text)
    val style = TextLinkStyles(SpanStyle(color = linkColor, textDecoration = TextDecoration.Underline))
    val taken = ArrayList<IntRange>()
    for (m in URL_RE.findAll(text)) {
        taken += m.range
        addLink(LinkAnnotation.Clickable(m.value, style) { onLink.open(m.value) }, m.range.first, m.range.last + 1)
    }
    for ((range, path) in fileLinks(text)) {
        if (taken.any { range.first <= it.last && it.first <= range.last }) continue
        addLink(LinkAnnotation.Clickable(FILE_LINK + path, style) { onLink.open(FILE_LINK + path) }, range.first, range.last + 1)
    }
}

/** Plain text with tappable links and file references (see [linkified]). */
@Composable
fun LinkedText(
    text: String,
    onLink: LinkHandler,
    modifier: Modifier = Modifier,
    style: TextStyle = MaterialTheme.typography.bodyMedium,
    color: Color = Color.Unspecified,
    maxLines: Int = Int.MAX_VALUE,
    softWrap: Boolean = true,
) {
    val linkColor = MaterialTheme.colorScheme.primary
    val annotated = remember(text, onLink, linkColor) { linkified(text, onLink, linkColor) }
    Text(annotated, modifier, style = style, color = color, maxLines = maxLines, softWrap = softWrap, overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis)
}

/**
 * Highlighted code with a copy button. Lines never wrap: each stays whole in the monospace font and
 * the block scrolls sideways (only sideways, so the conversation's vertical scroll and a pane drag
 * are left alone).
 */
@Composable
fun CodeBlock(code: String, lang: String = "", maxLines: Int = Int.MAX_VALUE, onLink: LinkHandler? = null) {
    val clipboard = LocalClipboardManager.current
    val colors = LocalStatusColors.current
    val keyword = MaterialTheme.colorScheme.primary
    // Highlighted (and linked) off the main thread: a long block shows plain for a frame first, so
    // opening a conversation full of code is not held up by it.
    val text by produceState(AnnotatedString(code), code, lang, keyword, onLink) {
        value = withContext(Dispatchers.Default) {
        val highlighted = buildAnnotatedString {
            for (t in highlight(code, lang)) {
                when (t.kind) {
                    Tok.Plain -> append(t.text)
                    Tok.Keyword -> withStyle(SpanStyle(color = keyword, fontWeight = FontWeight.Medium)) { append(t.text) }
                    Tok.Str -> withStyle(SpanStyle(color = colors.done)) { append(t.text) }
                    Tok.Comment -> withStyle(SpanStyle(color = colors.muted, fontStyle = FontStyle.Italic)) { append(t.text) }
                    Tok.Number -> withStyle(SpanStyle(color = colors.needsInput)) { append(t.text) }
                }
            }
        }
        // Paths and URLs in commands and output open like any link.
        if (onLink != null) linkified(code, onLink, keyword, highlighted) else highlighted
        }
    }
    Surface(shape = MaterialTheme.shapes.small, color = MaterialTheme.colorScheme.surfaceContainerHighest, modifier = Modifier.fillMaxWidth()) {
        Column {
            Row(Modifier.fillMaxWidth().padding(start = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(lang.ifEmpty { "code" }, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.weight(1f))
                TextButton(onClick = { clipboard.setText(AnnotatedString(code)) }) { Text("Copy", style = MaterialTheme.typography.labelSmall) }
            }
            SelectionContainer {
                Text(
                    text,
                    style = Mono,
                    maxLines = maxLines,
                    softWrap = false,
                    modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(start = 12.dp, end = 12.dp, bottom = 10.dp).testTag(CODE_TEXT),
                )
            }
        }
    }
}

/** Test tag of a code block's text. */
const val CODE_TEXT = "code-text"
