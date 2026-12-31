package dev.pooltime.core.board

import dev.pooltime.core.outbox.After
import dev.pooltime.core.outbox.BoardRef

/*
 * A question that a session asked in its text: which line of its last message asks, what may answer
 * that, and the message the answer goes as. The session's machine has the last word on all of it
 * (`src/fleet/after.rs`), so in doubt nothing here fits: the answer goes through the board's session then.
 */

/** What [asker] said last, and the one line of it that asks. */
data class SaidLast(val asker: String, val id: String, val text: String, val line: String)

/**
 * The finished message that answers a session's text, as its owner has it on screen before they send
 * it. All of it is as it was when it came up: [answer] is what goes, or nothing does.
 */
data class Finished(
    val answer: BoardRef,
    /** The session's whole last message. */
    val said: String,
    /** The session has gone on since: it can't be sent any more. */
    val gone: Boolean = false,
) {
    val message: String get() = answer.after?.let { messageOf(it, answer.option ?: answer.words.orEmpty()) }.orEmpty()
}

/** The message as the session gets it; its machine puts the same together. */
fun messageOf(after: After, answer: String): String = "You asked: “${after.line}”\n\n$answer"

/** The longest line that is quoted, in characters. */
private const val MAX_LINE = 300

/** `peek::HIDDEN`. */
private const val HIDDEN = "•••"

/** The line of [said] that asks, as it is quoted; null where none or several do, or where it can't be quoted. */
fun askingLine(said: String): String? = askingLines(said)?.singleOrNull()?.takeIf { quotable(it, said.split('\n')) }

/** Whether [said] may ask something. */
fun asksAnything(said: String): Boolean = askingLines(said)?.isNotEmpty() != false

/** The lines of [said] that ask; null where that can't be told. */
private fun askingLines(said: String): List<String>? {
    val lines = said.split('\n')
    var fence: String? = null
    var quote = false
    val asking = mutableListOf<String>()
    for (line in lines) {
        val mark = FENCE.find(line)
        val open = fence
        if (open != null) {
            if (mark != null && mark.groupValues[1].startsWith(open) && mark.groupValues[2].isBlank()) fence = null
            continue
        }
        if (mark != null) {
            fence = mark.groupValues[1]
            quote = false
            continue
        }
        if (line.trimStart().startsWith('>')) {
            quote = true
            continue
        }
        if (line.isBlank()) quote = false
        if (!ASKS.containsMatchIn(own(line))) continue
        // It may go on with the quote above it: nothing tells whose words it is.
        if (quote) return null
        asking += line.trim()
    }
    return asking
}

private val FENCE = Regex("""^\s*(`{3,}|~{3,})(.*)$""")

/** A question mark that ends something: not one inside a word or an address. */
private val ASKS = Regex("""[?？؟](?!\.?[\p{L}\p{N}=&/%])|？""")
private val CODE = Regex("""(`+)(?!`).+?(?<!`)\1(?!`)""")
private val TARGET = Regex("""]\([^)\s]*\)""")
private val ADDRESS = Regex("""<?(?:[A-Za-z][A-Za-z0-9+.-]*://|www\.)\S*[^\s?!.,:;)*_>]>?""")

/** [line] with what it doesn't say itself taken out: code, addresses and what is in quotes. */
private fun own(line: String): String {
    val text = line.replace(CODE, "x").replace(TARGET, "]").replace(ADDRESS, "x")
    val out = StringBuilder()
    var i = 0
    while (i < text.length) {
        val end = closing(text, i)
        if (end != null) {
            out.append('x')
            i = end + 1
        } else out.append(text[i++])
    }
    return out.toString()
}

/** Where the quote that opens at [at] ends; null when none opens there, or it doesn't end in this line. */
private fun closing(text: String, at: Int): Int? {
    val ends = when (text[at]) {
        '"', '\'' -> text[at].toString()
        '“' -> "”"
        '„' -> "“”"
        '‘' -> "’"
        '«' -> "»"
        '»' -> "«"
        '「' -> "」"
        '『' -> "』"
        else -> return null
    }
    val word = { i: Int -> text.getOrNull(i)?.isLetterOrDigit() == true }
    if (text[at] in "\"'" && word(at - 1)) return null
    // One inside a word is an apostrophe.
    return (at + 1 until text.length).firstOrNull { text[it] in ends && !(text[it] in "'’" && word(it + 1)) }
}

/** Whether the machine would quote [line], one of [lines]. */
private fun quotable(line: String, lines: List<String>): Boolean =
    line.isNotEmpty() && lines.count { it.trim() == line } == 1 && points(line).count() <= MAX_LINE &&
        HIDDEN !in line && !quotes(line) && line.none { it.isISOControl() } && !hidesSomething(line) && !meansMore(line)

/** Whether [option] of [q] can answer [said] as it is: words of the session's own, or just Yes or No. */
fun picksFrom(said: SaidLast, q: BoardQuestion, option: BoardOption): Boolean {
    val label = option.label
    if (q.sends(option) != null || HIDDEN in label || !sayable(label) || hidesSomething(label)) return false
    return ((label == "Yes" || label == "No") && option.description.isBlank()) || label in choicesOf(said.text)
}

/** Whether [words] can go to a session as they are: Claude Code would read no more in them. */
fun sayable(words: String): Boolean = words.isNotBlank() && !COMMAND.containsMatchIn(words) && !meansMore(words)

/** `/clear`, not `/tmp/a.txt`. */
private val COMMAND = Regex("""^\s*/[A-Za-z0-9_:.-]+(\s|$)""")

/** The whole lines of [text], and its whole list items: each without its mark, and with the indented lines that go on with it. */
private fun choicesOf(text: String): Set<String> {
    val lines = text.split('\n')
    val out = lines.mapTo(HashSet()) { it.trim() }
    for ((i, line) in lines.withIndex()) {
        var item = listItem(line) ?: continue
        for (next in lines.drop(i + 1)) {
            if (!(next.startsWith(' ') || next.startsWith('\t')) || next.isBlank() || listItem(next) != null) break
            item += " " + next.trim()
        }
        out += item
    }
    return out
}

private val ITEM = Regex("""^(?:[-*+•]|\(?(?:[0-9]{1,3}|[A-Za-z])[.)])\s+(\S.*)$""")

/** What a list item says: `- `, `* `, `+ ` or `• `, or a number or letter with `.` or `)`. */
private fun listItem(line: String): String? = ITEM.find(line.trim())?.groupValues?.get(1)

/** Whether [text] has a mark that could end the quote around it, or begin one. An apostrophe inside a word is none. */
private fun quotes(text: String): Boolean = text.indices.any { i ->
    val c = text[i]
    if (c == '\'' || c == '\u2019' || c == '\u02bc') !(text.getOrNull(i - 1)?.isLetterOrDigit() == true && text.getOrNull(i + 1)?.isLetterOrDigit() == true)
    else c in QUOTES || QUOTE_RANGES.any { c in it }
} || points(text).any { it in 0x1f676..0x1f678 }

private const val QUOTES = "\"«»´\u02dd\u02ee\u05f3\u05f4\u2039\u203a\u2057\u276e\u276f\u2e1c\u2e1d\u2e20\u2e21\u2e42\uff02\uff07\uff62\uff63"
private val QUOTE_RANGES = listOf(
    '\u02b9'..'\u02bd', '\u2018'..'\u201f', '\u2032'..'\u2037', '\u275b'..'\u2760', '\u2e00'..'\u2e0d', '\u300c'..'\u300f', '\u301d'..'\u301f', '\ufe41'..'\ufe44',
)

/** Whether Claude Code may read something in [text] as more than words: a word that starts with `@`, a tag, or the mark of an image. */
private fun meansMore(text: String): Boolean = text.indices.any { i ->
    val next = text.getOrNull(i + 1)
    when (text[i]) {
        '@', '\ufe6b', '\uff20' -> text.getOrNull(i - 1)?.isLetterOrDigit() != true
        '<' -> next != null && (next.isLetter() || next in "/!?" || next.code > 0x7f)
        else -> false
    }
} || "[image" in text.lowercase()

/** Whether [text] has a character that doesn't show, or that turns or breaks the text around it. How an emoji is drawn may be said right after it. */
private fun hidesSomething(text: String): Boolean {
    var shows = false
    for (c in points(text)) {
        val style = c == 0xfe0e || c == 0xfe0f
        if (odd(c) || (style && !shows)) return true
        shows = !style && !(c <= 0xffff && c.toChar().isWhitespace())
    }
    return false
}

private fun odd(c: Int): Boolean = (c < 0x20 && c != 0x0a && c != 0x09 && c != 0x0d) || c in 0x7f..0x9f || c in ODD || ODD_RANGES.any { c in it }

private val ODD = setOf(0xad, 0x34f, 0x61c, 0x115f, 0x1160, 0x17b4, 0x17b5, 0x2028, 0x2029, 0x2800, 0x3164, 0xfeff, 0xffa0)
private val ODD_RANGES = listOf(
    0x180b..0x180f, 0x200b..0x200f, 0x202a..0x202e, 0x2060..0x206f, 0xfe00..0xfe0d, 0xfff0..0xfffb,
    0x13430..0x1343f, 0x1bca0..0x1bca3, 0x1d173..0x1d17a, 0xe0000..0xe0fff,
)

/** The characters of [text], also those that take two places in it. */
private fun points(text: String): Sequence<Int> = sequence {
    var i = 0
    while (i < text.length) {
        val c = text[i++]
        val low = text.getOrNull(i)
        if (c.isHighSurrogate() && low?.isLowSurrogate() == true) {
            i++
            yield(0x10000 + ((c.code - 0xd800) shl 10) + (low.code - 0xdc00))
        } else yield(c.code)
    }
}
