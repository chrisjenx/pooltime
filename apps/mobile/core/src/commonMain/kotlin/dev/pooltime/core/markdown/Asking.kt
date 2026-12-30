package dev.pooltime.core.markdown

/** The sentence of a question that asks: in which of its blocks, and where in that one's [plainText]. */
data class Asks(val block: Int, val range: IntRange)

/**
 * The sentence of [blocks] that asks: the last that ends in a question mark of its own (not one in
 * quotes or code), one of a list only where no other does. A question of a single sentence is that
 * one, whatever it ends in; null when nothing can tell. The server reads long questions much the
 * same way (`src/fleet/asking.rs`).
 */
fun asking(blocks: List<MdBlock>): Asks? {
    val said = ArrayList<Asks>()
    val prose = ArrayList<Asks>()
    val listed = ArrayList<Asks>()
    blocks.forEachIndexed { i, b ->
        val spans = when (b) {
            is MdBlock.Paragraph -> b.text
            is MdBlock.Heading -> b.text
            is MdBlock.ListItem -> b.text
            else -> return@forEachIndexed
        }
        // Code says nothing here, whatever marks it has; the places stay those of the plain text.
        val text = spans.joinToString("") { if (it is Span.Code) "X".repeat(it.text.length) else plainText(listOf(it)) }
        for (r in sentences(text)) {
            val at = Asks(i, r)
            said += at
            if (asks(text, r)) (if (b is MdBlock.ListItem) listed else prose) += at
        }
    }
    return prose.lastOrNull() ?: listed.lastOrNull() ?: said.singleOrNull()?.takeIf { blocks.size == 1 }
}

/** [text]'s markdown as it reads without its marks, for places that show no more than words: a link is its name. */
fun withoutMarks(text: String): String = parseMarkdown(text).joinToString("\n") { b ->
    when (b) {
        is MdBlock.Heading -> plainText(b.text)
        is MdBlock.Paragraph -> plainText(b.text)
        is MdBlock.Quote -> plainText(b.text)
        is MdBlock.ListItem -> (if (b.ordered) "${b.number}. " else "• ") + plainText(b.text)
        is MdBlock.TableRow -> b.cells.joinToString(" · ", transform = ::plainText)
        is MdBlock.Code -> b.code
        MdBlock.Rule -> ""
    }
}.trim()

/** Words that end in a full stop and end no sentence. */
private val SHORT = setOf("e.g.", "i.e.", "etc.", "vs.", "cf.", "no.", "nr.", "ca.", "approx.", "incl.", "mr.", "mrs.", "dr.", "st.")

private const val QUESTION = "?？؟"

/** These end a sentence with no space after them. */
private const val WIDE_END = "。！？"
private const val END = ".!?…؟$WIDE_END"

/** Marks that may stand after the end of a sentence and belong to it. */
private const val CLOSERS = ")]\"'”’“»」』）"

/** Where the sentences of [text] are, without the space around them. */
private fun sentences(text: String): List<IntRange> {
    val out = ArrayList<IntRange>()
    val end = text.trimEnd().length
    var start = text.indexOfFirst { !it.isWhitespace() }
    if (start < 0) return out
    var i = start
    while (i < end) {
        val c = text[i++]
        if (c !in END) continue
        while (i < end && (text[i] in END || text[i] in CLOSERS)) i++
        val bare = text[i - 1] in QUESTION
        var next = i
        while (next < end && text[next].isWhitespace()) next++
        // The next begins with a space, and with no small letter but after a question mark ("Is it? iOS is").
        val ends = c in WIDE_END || i == end || (next > i && (bare || !text[next].isLowerCase()))
        val word = text.substring(start, i).takeLastWhile { !it.isWhitespace() }.trimStart('(', '"', '\'')
        if (!ends || (c == '.' && i < end && word.lowercase() in SHORT)) continue
        out += start until i
        start = next
        i = next
    }
    if (start < end) out += start until end
    return out
}

/** Whether the sentence [r] of [text] ends in a question mark that is its own, not that of something quoted. */
private fun asks(text: String, r: IntRange): Boolean {
    val body = text.substring(0, r.last + 1).trimEnd { it in CLOSERS }
    if (body.length <= r.first || body.last() !in QUESTION) return false
    val open = ArrayDeque<Char>()
    var before = ' '
    body.forEachIndexed { i, c ->
        // One in or after a word opens no quote (`5" wide`).
        val inWord = c == '\'' && body.getOrNull(i + 1)?.isLetterOrDigit() == true
        when {
            open.lastOrNull() == c && !inWord -> open.removeLast()
            (c == '"' || c == '\'') && !before.isLetterOrDigit() -> open.addLast(c)
            c == '„' -> open.addLast('“')
            c == '“' -> open.addLast('”')
            c == '‘' -> open.addLast('’')
            c == '«' -> open.addLast('»')
            c == '「' -> open.addLast('」')
            c == '『' -> open.addLast('』')
        }
        before = c
    }
    return open.isEmpty()
}
