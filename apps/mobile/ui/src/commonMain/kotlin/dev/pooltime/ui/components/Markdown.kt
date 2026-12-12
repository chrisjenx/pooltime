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
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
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
import dev.pooltime.core.markdown.highlight
import dev.pooltime.core.markdown.parseMarkdown
import dev.pooltime.core.transcript.fileLinks
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Mono

/** Where a tapped link goes: a URL to the browser, a file path to the file viewer. */
@Immutable
fun interface LinkHandler {
    fun open(target: String)
}

/** `file:` + path for links to files on the session's machine. */
const val FILE_LINK = "file:"

@Composable
fun MarkdownText(text: String, onLink: LinkHandler, modifier: Modifier = Modifier, style: TextStyle = MaterialTheme.typography.bodyLarge) {
    val blocks = remember(text) { parseMarkdown(text) }
    Column(modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (b in blocks) Block(b, onLink, style)
    }
}

@Composable
private fun Block(b: MdBlock, onLink: LinkHandler, style: TextStyle) {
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
        is MdBlock.Paragraph -> Text(inline(b.text, onLink, linkColor, codeBg), style = style)
        is MdBlock.Quote -> Row {
            Box(Modifier.width(3.dp).padding(vertical = 2.dp).background(MaterialTheme.colorScheme.outlineVariant).size(3.dp, 20.dp))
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
            Text(bullet, style = style, modifier = Modifier.width(if (b.ordered) 26.dp else 18.dp))
            Text(inline(b.text, onLink, linkColor, codeBg), style = style)
        }
        is MdBlock.TableRow -> Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            for (c in b.cells) {
                Text(
                    inline(c, onLink, linkColor, codeBg),
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = if (b.header) FontWeight.SemiBold else null,
                    modifier = Modifier.weight(1f),
                )
            }
        }
        is MdBlock.Code -> CodeBlock(b.code, b.lang)
        MdBlock.Rule -> HorizontalDivider()
    }
}

/** Inline spans as styled text; links and absolute file paths are tappable. */
fun inline(spans: List<Span>, onLink: LinkHandler, linkColor: Color, codeBg: Color): AnnotatedString = buildAnnotatedString {
    val linkStyle = TextLinkStyles(SpanStyle(color = linkColor, textDecoration = TextDecoration.Underline))
    fun link(text: String, target: String) {
        withLink(LinkAnnotation.Clickable(target, linkStyle) { onLink.open(target) }) { append(text) }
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
    for (s in spans) when (s) {
        is Span.Text -> plain(s.text)
        is Span.Bold -> withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { plain(s.text) }
        is Span.Italic -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { plain(s.text) }
        is Span.Code -> {
            val path = fileLinks(s.text).singleOrNull()?.takeIf { it.first == s.text.indices }?.second
            withStyle(SpanStyle(fontFamily = FontFamily.Monospace, background = codeBg)) {
                if (path != null) link(s.text, FILE_LINK + path) else append(s.text)
            }
        }
        is Span.Link -> link(s.text, if (s.url.startsWith("/") || s.url.startsWith("file://")) FILE_LINK + s.url.removePrefix("file://") else s.url)
    }
}

/** Highlighted code with a copy button; long lines scroll sideways. */
@Composable
fun CodeBlock(code: String, lang: String = "", maxLines: Int = Int.MAX_VALUE) {
    val clipboard = LocalClipboardManager.current
    val colors = LocalStatusColors.current
    val keyword = MaterialTheme.colorScheme.primary
    val text = remember(code, lang, keyword) {
        buildAnnotatedString {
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
                    modifier = Modifier.horizontalScroll(rememberScrollState()).padding(start = 12.dp, end = 12.dp, bottom = 10.dp),
                )
            }
        }
    }
}
