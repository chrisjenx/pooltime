package dev.pooltime.core.prompt

import dev.pooltime.core.proto.PermissionPrompt
import dev.pooltime.core.proto.PromptField

/** What a piece of a call's text is, for the eye. */
enum class Mark {
    None,

    /** May only look like another character. */
    Odd,

    /** Blanks that would not be seen, or a character that shows as nothing: said in its place. */
    Blank,
}

class Piece(val text: String, val mark: Mark = Mark.None) {
    override fun toString() = "Piece"
}

/** One line of a field as it is shown. */
class PromptLine(
    /** Its number in the field, from 1. */
    val number: Int,
    val pieces: List<Piece>,
    /** It seems to delete something for good. */
    val deletes: Boolean = false,
    /** It has letters that run from right to left: it has to be laid out by force as it is stored. */
    val turned: Boolean = false,
    /** The number of the last line it stands for: several empty ones are one here. */
    val last: Int = number,
) {
    val text: String get() = pieces.joinToString("") { it.text }

    override fun toString() = "PromptLine($number)"
}

/** So many columns of blanks, or empty lines, in a row are said in words. */
private const val LONG_BLANK = 40
private const val EMPTY_LINES = 3
private const val TAB = 8

/** So far may a line be indented before its blanks are shown. */
private const val INDENT = 16

/**
 * The text of [f], line by line, with nothing in it that can't be seen: a run of spaces that could
 * pass for one, or for the end of the line, shows as dots, a long one and a lot of empty lines are
 * said in words, and so is a character that shows as nothing or melts into the one before it. Characters are counted as the server
 * does, by code point.
 */
fun linesOf(f: PromptField): List<PromptLine> {
    val odd = f.odd.mapTo(HashSet()) { it.at }
    val out = mutableListOf<PromptLine>()
    val deletes = f.deletes.toSet()
    var at = 0
    var number = 0
    // Empty lines not shown yet: they may turn out to be many.
    val empty = mutableListOf<PromptLine>()
    fun flush() {
        if (empty.size >= EMPTY_LINES) out += PromptLine(empty.first().number, listOf(Piece("⟨${empty.size} empty lines⟩", Mark.Blank)), last = empty.last().number) else out += empty
        empty.clear()
    }
    for (raw in f.text.split('\n')) {
        number++
        val points = codePoints(raw)
        val line = PromptLine(number, pieces(points, at, odd), number in deletes, points.any(::runsLeft))
        at += points.size + 1
        if (points.all { it == ' '.code || it == '\t'.code }) {
            if (points.isEmpty() || columns(points) < LONG_BLANK) empty += line else { flush(); out += line }
        } else {
            flush()
            out += line
        }
    }
    flush()
    return out
}

private fun columns(points: List<Int>) = points.sumOf { if (it == '\t'.code) TAB else 1 }

private fun pieces(points: List<Int>, start: Int, odd: Set<Int>): List<Piece> {
    val out = mutableListOf<Piece>()
    val plain = StringBuilder()
    fun add(text: String, mark: Mark) {
        if (plain.isNotEmpty()) out += Piece(plain.toString())
        plain.clear()
        out += Piece(text, mark)
    }
    var i = 0
    while (i < points.size) {
        val c = points[i]
        if (c == ' '.code || c == '\t'.code) {
            var end = i
            while (end < points.size && (points[end] == ' '.code || points[end] == '\t'.code)) end++
            val run = points.subList(i, end)
            val tabs = run.count { it == '\t'.code }
            when {
                columns(run) >= LONG_BLANK -> add(if (tabs == 0) "⟨${run.size} spaces⟩" else "⟨${run.size} blanks⟩", Mark.Blank)
                // Between words, or as the start of a line, they are what they look like.
                tabs == 0 && end < points.size && (run.size == 1 || (i == 0 && run.size <= INDENT)) -> repeat(run.size) { plain.append(' ') }
                else -> add(run.joinToString("") { if (it == '\t'.code) "⇥  " else "·" }, Mark.Blank)
            }
            i = end
            continue
        }
        val hidden = hides(c)
        if (start + i in odd) {
            // In JSON an escape stands for the character: all of it.
            val long = if (c == '\\'.code) (if (points.getOrNull(i + 1) == 'u'.code) 6 else 2) else 1
            val end = minOf(i + long, points.size)
            add(points.subList(i, end).joinToString("") { if (hides(it)) named(it) else string(it) }, Mark.Odd)
            i = end
            continue
        }
        if (hidden) add(named(c), Mark.Blank) else plain.append(string(c))
        i++
    }
    if (plain.isNotEmpty()) out += Piece(plain.toString())
    return out
}

private fun named(c: Int) = "<U+${c.toString(16).uppercase().padStart(4, '0')}>"

private fun string(c: Int): String =
    if (c < 0x10000) c.toChar().toString() else charArrayOf((0xD800 + ((c - 0x10000) shr 10)).toChar(), (0xDC00 + ((c - 0x10000) and 0x3FF)).toChar()).concatToString()

fun codePoints(s: String): List<Int> {
    val out = ArrayList<Int>(s.length)
    var i = 0
    while (i < s.length) {
        val c = s[i++]
        if (c.isHighSurrogate() && i < s.length && s[i].isLowSurrogate()) out += 0x10000 + ((c.code - 0xD800) shl 10) + (s[i++].code - 0xDC00) else out += c.code
    }
    return out
}

/** Characters without a category of their own that show as nothing, or as a blank. */
private val Nothing = setOf(0x034F, 0x115F, 0x1160, 0x17B4, 0x17B5, 0x2800, 0x3164, 0xFFA0, 0xFFFC, 0xFFFD, 0x1D159, 0x16FE4)

/** Whether [c] doesn't show as itself. The server lets none of these be allowed; here they are at least seen. */
private fun hides(c: Int): Boolean = when {
    joins(c) || c in Nothing || c in 0x180B..0x180F || c in 0xFE00..0xFE0F || c in 0x1D173..0x1D17A || c in 0xE0000..0xE0FFF || c >= 0xF0000 -> true
    c >= 0x10000 -> false
    else -> when (c.toChar().category) {
        CharCategory.CONTROL, CharCategory.FORMAT, CharCategory.PRIVATE_USE, CharCategory.UNASSIGNED, CharCategory.SURROGATE,
        CharCategory.LINE_SEPARATOR, CharCategory.PARAGRAPH_SEPARATOR, CharCategory.SPACE_SEPARATOR,
        -> true
        else -> false
    }
}

/** Letters of the scripts that run from right to left. */
private fun runsLeft(c: Int): Boolean = c in 0x0590..0x08FF || c in 0xFB1D..0xFDFF || c in 0xFE70..0xFEFF || c in 0x10800..0x10FFF || c in 0x1E800..0x1EFFF

/** [text] of a part that isn't a field (the tool, the folder), with everything in it to be seen. */
fun plainly(text: String): String = linesOf(PromptField(text = text)).joinToString(" ⏎ ") { it.text }

/** [text], shown as it is, held to the order it is stored in where letters would turn it around. */
fun straight(text: String): String = if (codePoints(text).any(::runsLeft)) "\u202D$text\u202C" else text

/** `run a command`, `change a file (Edit)`: what a session at [p] wants to do. */
fun wants(p: PermissionPrompt): String = when (p.tool) {
    "Bash" -> "run a command"
    "PowerShell" -> "run a command (PowerShell)"
    "EnterWorktree" -> "enter a worktree"
    "Edit", "MultiEdit", "Write", "NotebookEdit" -> "change a file (${p.tool})"
    "Read" -> "read a file"
    "WebFetch" -> "open a web page"
    "WebSearch" -> "search the web"
    else -> "use ${plainly(p.tool)}"
}

/** What is said of a field beside its name: only where its text alone could be taken for something else. */
fun typeNote(f: PromptField): String? = when (f.type) {
    "string" -> if (LooksTyped.matches(f.text.trim())) "text" else if (f.text.isEmpty()) "empty text" else null
    "" -> null
    else -> f.type
}

private val LooksTyped = Regex("""-?\d+(\.\d+)?([eE][+-]?\d+)?|true|false|null|[\[{"][\s\S]*""")

/** How the lines that delete are counted: `2 lines delete: 23 and 31`; null when none is marked. */
fun deletesLine(p: PermissionPrompt): String? {
    val lines = deleteLines(p)
    if (lines.isEmpty()) return null
    val shown = lines.take(4)
    val named = if (lines.size > shown.size) shown.joinToString(", ") + " and ${lines.size - shown.size} more" else listOf(shown.dropLast(1).joinToString(", "), shown.last().toString()).filter { it.isNotEmpty() }.joinToString(" and ")
    return if (lines.size == 1) "1 line deletes: $named" else "${lines.size} lines delete: $named"
}

fun deleteLines(p: PermissionPrompt): List<Int> = p.input.flatMap { it.deletes }.distinct().sorted()

/** What Allow says: it names what it lets through. */
fun allowLabel(p: PermissionPrompt): String = when (val n = deleteLines(p).size) {
    0 -> "Hold to allow once"
    1 -> "Hold to allow once, with the delete"
    else -> "Hold to allow once, with the $n deletes"
}

/** The fields that say what a call is about, the first that it has. */
private val Main = listOf("command", "file_path", "notebook_path", "path", "url", "query", "pattern")

/** The field of [p] that says what it is about: the one whose lines are meant when no field is named. */
fun mainField(p: PermissionPrompt): PromptField? =
    Main.firstNotNullOfOrNull { n -> p.input.firstOrNull { it.name == n && it.type == "string" && it.text.isNotEmpty() && !it.oddName } }

/** What the session says a command is for: shown after it, in words. */
fun saysField(p: PermissionPrompt): PromptField? =
    p.input.firstOrNull { it.name == "description" && it.type == "string" && it.text.isNotBlank() && !it.oddName }.takeIf { p.input.any { it.name == "command" } }

/** The start of what [p] is about, in one line. */
fun startOf(p: PermissionPrompt, most: Int = 120): String {
    val f = mainField(p) ?: p.input.maxByOrNull { it.text.length } ?: return ""
    val points = codePoints(f.text.trim())
    return plainly(points.take(most).joinToString("", transform = ::string)) + if (points.size > most) "…" else ""
}

/** What Allow lets through, for one who hears it: the tool, what deletes, what is easily overlooked, and the start of the call. */
fun spoken(p: PermissionPrompt): String =
    (listOfNotNull(plainly(p.tool), deletesLine(p)) + hintLines(p).map { it.removeSuffix(".") } + startOf(p)).filter { it.isNotBlank() }.joinToString(". ")

/** A name for line [line] of the field at [field] in a call, among all that is shown of it. */
fun lineId(field: Int, line: Int): Long = ((field + 1L) shl 32) or line.toLong()

/** How much of a call was on screen, in words; [gap]: something after what wasn't, was. */
data class ReadSoFar(val text: String, val gap: Boolean = false)

/**
 * How much of [p] was on screen: [lines] are those of each of its fields, [seen] says which ([lineId])
 * were. The main field's are meant where no field is named. Null where there is no need to say it.
 */
fun readSoFar(p: PermissionPrompt, lines: List<List<PromptLine>>, all: Boolean, seen: (Long) -> Boolean): ReadSoFar? {
    val main = mainField(p)
    val says = saysField(p)
    val fields = p.input.indices.filter { p.input[it] !== says }.sortedBy { p.input[it] !== main }
    fun count(i: Int) = lines[i].last().last
    fun of(i: Int, text: String) = if (p.input[i] === main || p.input.size == 1) text else "${straight(plainly(p.input[i].name))}: ${text.replaceFirstChar { it.lowercase() }}"
    if (all) {
        val i = fields.firstOrNull { p.input[it] === main && count(it) > LONG_TEXT } ?: fields.maxByOrNull(::count)?.takeIf { count(it) > LONG_TEXT } ?: return null
        return ReadSoFar(of(i, "All ${count(i)} lines seen"))
    }
    for (i in fields) {
        val n = count(i)
        val from = lines[i].indexOfFirst { !seen(lineId(i, it.number)) }
        if (n == 1 || from < 0) continue
        val next = (from until lines[i].size).firstOrNull { seen(lineId(i, lines[i][it].number)) }
        val a = lines[i][from].number
        if (next != null) {
            val b = lines[i][next].number - 1
            return ReadSoFar(of(i, if (a == b) "Line $a of $n not seen yet" else "Lines $a–$b of $n not seen yet"), gap = true)
        }
        return ReadSoFar(of(i, if (a == 1) "$n lines not seen yet" else "Lines 1–${a - 1} of $n seen"))
    }
    return ReadSoFar("There is more to read")
}

/** So many lines are worth a word when all of them were seen. */
private const val LONG_TEXT = 12

/** What is easily overlooked in [p], one sentence each. Never that nothing is. */
fun hintLines(p: PermissionPrompt): List<String> {
    // One that is spelled out looks like no other.
    val (spelled, odd) = p.input.flatMap { it.odd }.partition { o -> codePoints(o.char).firstOrNull()?.let(::hides) == true }
    val marked = p.oddIn.isNotEmpty() || odd.isNotEmpty() || p.input.any { it.oddName }
    val more = p.input.any { it.oddMore }
    val out = mutableListOf<String>()
    if (("odd_characters" in p.hints && spelled.isEmpty()) || marked || more) {
        out += "Some characters may only look like others: " + when {
            marked && more -> "marked, and more, not marked."
            marked -> "marked."
            else -> "not marked."
        }
    }
    if (spelled.isNotEmpty()) out += if (spelled.size == 1) "Spelled out: 1 character that would be drawn on another." else "Spelled out: ${spelled.size} characters that would be drawn on others."
    for (h in p.hints.distinct()) when (h) {
        "odd_characters" -> {}
        "blank_run" -> out += "It has long blanks. Read on after them."
        else -> out += "Look closely: ${plainly(h.replace('_', ' '))}."
    }
    return out
}

/** Why [p] can't be allowed from here; null when it can. */
fun gapLine(p: PermissionPrompt): String? = if (p.allowable) null else when (p.gap) {
    "cut" -> "Too long to show whole here"
    "hidden" -> "Something in it looks like a password or key and is hidden here"
    "unseen" -> "It has characters that don’t show, or not as what they are"
    else -> "Not all of it can be shown here"
} + ", so it can’t be allowed from here. Allow it at a terminal, in the session."

/** `3rd time in 10 min, the same as you allowed 4 min ago.`; null for the first time. */
fun beforeLine(p: PermissionPrompt, now: Long): String? {
    val b = p.askedBefore?.takeIf { it.times > 0 } ?: return null
    val n = b.times + 1
    val nth = "$n" + if (n % 100 in 11..13) "th" else when (n % 10) { 1 -> "st"; 2 -> "nd"; 3 -> "rd"; else -> "th" }
    val allowed = b.allowedAt?.let { ((now - it) / 60_000).coerceAtLeast(0) }
    return "$nth time in 10 min" + when {
        allowed == null -> ", the same every time."
        allowed < 1 -> ", the same as you allowed just now."
        else -> ", the same as you allowed $allowed min ago."
    }
}
