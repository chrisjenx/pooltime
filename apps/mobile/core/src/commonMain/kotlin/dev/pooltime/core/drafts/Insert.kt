package dev.pooltime.core.drafts

/** Text after an insert and where the cursor goes. */
data class Inserted(val text: String, val cursor: Int)

/**
 * [insert] (an `[Image #n]` tag, say) in place of [text]'s selection [start]..[end] (the cursor
 * when they are equal; the end when either is out of range or negative), on a line of its own: a
 * line break goes before it unless it starts the text or a line, and after it unless it ends the
 * text or a line. Spaces left at the edge of the neighbouring lines go. The cursor lands after the
 * insert (and its line break), so typing carries on below it and a second image goes under the
 * first.
 */
fun insertOnOwnLine(text: String, start: Int, end: Int, insert: String): Inserted {
    val s = if (start < 0 || start > text.length) text.length else start
    val e = if (end < s || end > text.length) s else end
    val before = text.substring(0, s).trimEnd(' ', '\t')
    val after = text.substring(e).trimStart(' ', '\t')
    val pre = if (before.isEmpty() || before.endsWith('\n')) "" else "\n"
    val post = if (after.isEmpty() || after.startsWith('\n')) "" else "\n"
    val head = before + pre + insert + post
    return Inserted(head + after, head.length)
}

/**
 * [text] without [tag] and the line break that put it on a line of its own; the cursor [cursor]
 * moves with the text before it.
 */
fun removeOwnLine(text: String, tag: String, cursor: Int): Inserted {
    val at = text.indexOf(tag)
    if (at < 0) return Inserted(text, cursor.coerceIn(0, text.length))
    var from = at
    var to = at + tag.length
    val lineStart = from == 0 || text[from - 1] == '\n'
    val lineEnd = to == text.length || text[to] == '\n'
    if (lineStart && lineEnd) {
        // Take one line break with it: the one after, else the one before.
        if (to < text.length) to++ else if (from > 0) from--
    } else {
        // Inline (an older draft): take one space with it.
        if (to < text.length && text[to] == ' ') to++ else if (from > 0 && text[from - 1] == ' ') from--
    }
    val out = text.removeRange(from, to)
    val c = when {
        cursor <= from -> cursor
        cursor >= to -> cursor - (to - from)
        else -> from
    }
    return Inserted(out, c.coerceIn(0, out.length))
}
