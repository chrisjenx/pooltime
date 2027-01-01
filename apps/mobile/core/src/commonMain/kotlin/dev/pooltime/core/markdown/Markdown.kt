package dev.pooltime.core.markdown

/**
 * A small Markdown parser for model output: headings, paragraphs, fenced code, bullet and
 * numbered lists (one level of nesting by indent), quotes, rules and tables as plain rows; inline
 * bold, italic, struck out, code, links and bare URLs. Anything else stays text. Pure, so it is unit-tested and
 * cheap to re-run on a growing message (callers re-parse only the last block while streaming).
 */
sealed interface MdBlock {
    data class Heading(val level: Int, val text: List<Span>) : MdBlock
    data class Paragraph(val text: List<Span>) : MdBlock
    data class Code(val lang: String, val code: String, val closed: Boolean) : MdBlock
    data class ListItem(val ordered: Boolean, val number: Int, val depth: Int, val text: List<Span>, val checked: Boolean? = null) : MdBlock
    data class Quote(val text: List<Span>) : MdBlock
    data class TableRow(val cells: List<List<Span>>, val header: Boolean) : MdBlock
    data object Rule : MdBlock
}

sealed interface Span {
    data class Text(val text: String) : Span
    data class Bold(val text: String) : Span
    data class Italic(val text: String) : Span
    /** Struck out, its code and links too: what is no longer so must not read as if it were. */
    data class Struck(val of: List<Span>) : Span
    data class Code(val text: String) : Span
    data class Link(val text: String, val url: String) : Span
}

private val HEADING = Regex("^(#{1,6})\\s+(.*)$")
private val BULLET = Regex("^(\\s*)[-*+]\\s+(.*)$")
private val NUMBERED = Regex("^(\\s*)(\\d{1,9})[.)]\\s+(.*)$")
/** What follows the language (a title, line numbers) isn't shown; with a backtick in it it is code in a line. */
private val FENCE = Regex("^\\s*(`{3,}|~{3,})\\s*([\\w+#.-]*)[^`]*$")
private val RULE = Regex("^\\s*([-*_])(\\s*\\1){2,}\\s*$")
private val TABLE_SEP = Regex("^\\s*\\|?\\s*:?-{3,}:?\\s*(\\|\\s*:?-{3,}:?\\s*)*\\|?\\s*$")
private val TASK = Regex("^\\[([ xX])]\\s+(.*)$")

fun parseMarkdown(src: String): List<MdBlock> {
    val out = ArrayList<MdBlock>()
    val lines = src.replace("\r\n", "\n").split('\n')
    var i = 0
    val para = StringBuilder()
    fun flush() {
        if (para.isNotBlank()) out += MdBlock.Paragraph(parseInline(para.toString().trim()))
        para.clear()
    }
    while (i < lines.size) {
        val line = lines[i]
        val fence = FENCE.matchEntire(line)
        if (fence != null) {
            flush()
            val marker = fence.groupValues[1]
            val body = StringBuilder()
            i++
            var closed = false
            while (i < lines.size) {
                if (lines[i].trim().startsWith(marker) && lines[i].trim().trimStart(marker[0]).isBlank()) {
                    closed = true
                    i++
                    break
                }
                if (body.isNotEmpty()) body.append('\n')
                body.append(lines[i])
                i++
            }
            out += MdBlock.Code(fence.groupValues[2], body.toString(), closed)
            continue
        }
        when {
            line.isBlank() -> flush()
            RULE.matches(line) -> { flush(); out += MdBlock.Rule }
            HEADING.matchEntire(line) != null -> {
                flush()
                val m = HEADING.matchEntire(line)!!
                out += MdBlock.Heading(m.groupValues[1].length, parseInline(m.groupValues[2].trimEnd('#', ' ')))
            }
            line.trimStart().startsWith(">") -> {
                flush()
                // A quote in a quote is shown as one.
                out += MdBlock.Quote(parseInline(quoted(line)))
            }
            line.trimStart().startsWith("|") && line.trimEnd().endsWith("|") -> {
                flush()
                val header = i + 1 < lines.size && TABLE_SEP.matches(lines[i + 1])
                if (!TABLE_SEP.matches(line)) {
                    val cells = cells(line.trim().removePrefix("|").removeSuffix("|")).map { parseInline(it.trim()) }
                    out += MdBlock.TableRow(cells, header)
                }
            }
            BULLET.matchEntire(line) != null -> {
                flush()
                val m = BULLET.matchEntire(line)!!
                val task = TASK.matchEntire(m.groupValues[2])
                out += MdBlock.ListItem(
                    ordered = false, number = 0, depth = depthOf(m.groupValues[1]),
                    text = parseInline(task?.groupValues?.get(2) ?: m.groupValues[2]),
                    checked = task?.let { it.groupValues[1] != " " },
                )
            }
            NUMBERED.matchEntire(line) != null -> {
                flush()
                val m = NUMBERED.matchEntire(line)!!
                out += MdBlock.ListItem(true, m.groupValues[2].toIntOrNull() ?: 1, depthOf(m.groupValues[1]), parseInline(m.groupValues[3]))
            }
            else -> {
                if (para.isNotEmpty()) para.append('\n')
                para.append(line)
            }
        }
        i++
    }
    flush()
    return out
}

/** A quote's line without its mark and those of quotes in it; "> >50 %" is a quote of ">50 %". */
private fun quoted(line: String): String {
    var at = line.indexOf('>') + 1
    while (true) {
        val next = (at until line.length).firstOrNull { !line[it].isWhitespace() } ?: break
        if (line[next] != '>' || line.getOrNull(next + 1)?.let { it.isDigit() || it == '=' } == true) break
        at = next + 1
    }
    return line.substring(at).trim()
}

/** How many backticks stand at [at]. */
private fun ticks(s: String, at: Int): Int {
    var end = at
    while (end < s.length && s[end] == '`') end++
    return end - at
}

/** Where just [n] backticks stand from [from] on; -1 where they don't. */
private fun closing(s: String, from: Int, n: Int): Int {
    var i = s.indexOf('`', from)
    while (i >= 0) {
        val run = ticks(s, i)
        if (run == n) return i
        i = s.indexOf('`', i + run)
    }
    return -1
}

/** The cells of a table's row; `\|` is a bar in one, also in its code. */
private fun cells(row: String): List<String> = row.split(Regex("(?<!\\\\)\\|")).map { it.replace("\\|", "|") }

/** Where the address of a link that begins at [from] ends, its own pairs of brackets in it (`app/(shop)/page.tsx`); -1 without an end. With a space in it the first bracket ends it. */
private fun addressEnd(s: String, from: Int): Int {
    var open = 0
    for (i in from until s.length) when (s[i]) {
        '(' -> open++
        ')' -> if (open-- == 0) return i
        ' ', '\n' -> break
    }
    return s.indexOf(')', from)
}

private fun depthOf(indent: String): Int = (indent.replace("\t", "    ").length / 2).coerceAtMost(3)

private val URL = Regex("https?://[^\\s<>()\\[\\]`]+[^\\s<>()\\[\\]`.,;:!?'\"]")

private val ADDRESS = Regex("<(https?://[^\\s<>]+)>")
private val ENTITIES = mapOf("amp" to "&", "lt" to "<", "gt" to ">", "quot" to "\"", "#39" to "'", "apos" to "'", "nbsp" to "\u00a0")
private val ENTITY = Regex("&(${ENTITIES.keys.joinToString("|")});")

private fun unescaped(s: String): String = if ('&' in s) ENTITY.replace(s) { ENTITIES.getValue(it.groupValues[1]) } else s

/** Inline spans of one block's text. */
fun parseInline(s: String): List<Span> {
    val out = ArrayList<Span>()
    val buf = StringBuilder()
    fun text() {
        if (buf.isEmpty()) return
        // Bare URLs become links.
        val t = buf.toString()
        var last = 0
        for (m in URL.findAll(t)) {
            if (m.range.first > last) out += Span.Text(t.substring(last, m.range.first))
            out += Span.Link(m.value, m.value)
            last = m.range.last + 1
        }
        if (last < t.length) out += Span.Text(t.substring(last))
        buf.clear()
    }
    var i = 0
    while (i < s.length) {
        val c = s[i]
        when {
            c == '\\' && i + 1 < s.length && s[i + 1] in "\\`*_[]()#+-.!|~&<>" -> { buf.append(s[i + 1]); i += 2; continue }
            c == '`' -> {
                // As many as open it end it: with two, one may stand in it.
                val n = ticks(s, i)
                val end = closing(s, i + n, n)
                if (end > i) {
                    text()
                    val code = s.substring(i + n, end)
                    out += Span.Code(if (n > 1) code.trim() else code)
                    i = end + n
                    continue
                }
                repeat(n) { buf.append('`') }
                i += n
                continue
            }
            c == '<' -> {
                // An address in angle brackets is a link without them.
                val m = ADDRESS.matchAt(s, i)
                if (m != null) {
                    val url = unescaped(m.groupValues[1])
                    text(); out += Span.Link(url, url); i = m.range.last + 1; continue
                }
            }
            c == '&' -> {
                val m = ENTITY.matchAt(s, i)
                if (m != null) {
                    buf.append(ENTITIES.getValue(m.groupValues[1])); i = m.range.last + 1; continue
                }
            }
            c == '~' && s.startsWith("~~", i) && (i == 0 || !s[i - 1].isLetterOrDigit()) -> {
                val end = s.indexOf("~~", i + 2)
                if (end > i + 2 && !s[i + 2].isWhitespace() && !s[end - 1].isWhitespace()) {
                    text()
                    out += Span.Struck(parseInline(s.substring(i + 2, end)))
                    i = end + 2
                    continue
                }
            }
            (c == '*' || c == '_') && s.startsWith("$c$c", i) -> {
                val end = s.indexOf("$c$c", i + 2)
                if (end > i + 2) {
                    text()
                    // Code and links inside bold keep their own style (`**the `next` flag**`).
                    for (sp in parseInline(s.substring(i + 2, end))) {
                        out += when (sp) {
                            is Span.Text -> Span.Bold(sp.text)
                            is Span.Italic -> Span.Bold(sp.text)
                            else -> sp
                        }
                    }
                    i = end + 2
                    continue
                }
            }
            c == '*' || (c == '_' && (i == 0 || !s[i - 1].isLetterOrDigit())) -> {
                val end = s.indexOf(c, i + 1)
                if (end > i + 1 && !s[i + 1].isWhitespace() && (c == '*' || end + 1 >= s.length || !s[end + 1].isLetterOrDigit())) {
                    text(); out += Span.Italic(unescaped(s.substring(i + 1, end))); i = end + 1; continue
                }
            }
            // An image (`![alt](path)`) is shown as a link to it; the file viewer shows images.
            c == '!' && s.getOrNull(i + 1) == '[' -> {
                val close = s.indexOf("](", i + 2)
                val end = if (close > 0) addressEnd(s, close + 2) else -1
                if (close > i && end > close) {
                    val url = unescaped(s.substring(close + 2, end))
                    val alt = s.substring(i + 2, close).ifBlank { url.substringAfterLast('/') }
                    text(); out += Span.Link("Image: $alt", url); i = end + 1; continue
                }
            }
            c == '[' -> {
                val close = s.indexOf("](", i + 1)
                val end = if (close > 0) addressEnd(s, close + 2) else -1
                if (close > i && end > close) {
                    text(); out += Span.Link(unescaped(s.substring(i + 1, close)), unescaped(s.substring(close + 2, end))); i = end + 1; continue
                }
            }
        }
        buf.append(c)
        i++
    }
    text()
    return out
}

/** The plain text of [spans] (for copy and accessibility). */
fun plainText(spans: List<Span>): String = spans.joinToString("") {
    when (it) {
        is Span.Text -> it.text
        is Span.Bold -> it.text
        is Span.Italic -> it.text
        is Span.Struck -> plainText(it.of)
        is Span.Code -> it.text
        is Span.Link -> it.text
    }
}

/**
 * A reply that quotes [quoted]: its lines as a markdown quote (`> `), then a blank line, after what
 * was already typed ([draft]), with the cursor meant to go at the end.
 */
fun quoteReply(draft: String, quoted: String): String {
    val q = quoted.trim().lines().joinToString("\n") { if (it.isBlank()) ">" else "> $it" }
    val before = draft.trimEnd()
    return (if (before.isEmpty()) "" else "$before\n\n") + q + "\n\n"
}
