package dev.pooltime.core.prompt

import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.PermissionPrompt
import dev.pooltime.core.proto.PromptField
import dev.pooltime.core.sessions.homeOf
import dev.pooltime.core.sessions.tilde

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
fun wants(p: PermissionPrompt): String = wantsTo(p.tool)

/** The same of a prompt that only its [tool] is known of. */
fun wantsTo(tool: String): String = when (tool) {
    "Bash" -> "run a command"
    "PowerShell" -> "run a command (PowerShell)"
    "EnterWorktree" -> "enter a worktree"
    "Edit", "MultiEdit", "Write", "NotebookEdit" -> "change a file ($tool)"
    "Read" -> "read a file"
    "WebFetch" -> "open a web page"
    "WebSearch" -> "search the web"
    else -> "use ${plainly(tool)}"
}

/** What is said of a field beside its name: only where its text alone could be taken for something else. */
fun typeNote(f: PromptField): String? = when (f.type) {
    "string" -> if (LooksTyped.matches(f.text.trim())) "text" else if (f.text.isEmpty()) "empty text" else null
    "" -> null
    "array", "object" -> f.type
    // A text that looks like one is called a text.
    else -> null
}

private val LooksTyped = Regex("""-?\d+(\.\d+)?([eE][+-]?\d+)?|true|false|null|[\[{"][\s\S]*""")

/** How the lines that delete are counted: `2 lines delete: 23 and 31`, at least so many where only a part was checked; null when none is marked. */
fun deletesLine(p: PermissionPrompt): String? {
    val lines = deleteLines(p)
    if (lines.isEmpty()) return null
    val shown = lines.take(4)
    val named = if (lines.size > shown.size) shown.joinToString(", ") + " and ${lines.size - shown.size} more" else listOf(shown.dropLast(1).joinToString(", "), shown.last().toString()).filter { it.isNotEmpty() }.joinToString(" and ")
    return (if (cut(p)) "At least " else "") + if (lines.size == 1) "1 line deletes: $named" else "${lines.size} lines delete: $named"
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

/**
 * What Allow lets through, for one who hears it: the tool, what deletes, what is easily overlooked,
 * the start of the call, and who asks and where when that is said ([folder]: [folderLine]).
 */
fun spoken(p: PermissionPrompt, folder: String?): String =
    listOfNotNull(plainly(p.tool), deletesLine(p), hintLine(p)?.removeSuffix("."), startOf(p), agentLine(p), folder).filter { it.isNotBlank() }.joinToString(". ")

/** `Asked by its subagent general-purpose`; null when the session itself asks. */
fun agentLine(p: PermissionPrompt): String? = p.agent?.let { "Asked by its subagent ${plainly(it)}" }

/**
 * `In ~/git/shop`: where the call of [p] is made. Null only in the usual case: in the folder that
 * the screen's [bar] names, and that its session [s] is in now.
 */
fun folderLine(p: PermissionPrompt, s: FleetSession, bar: String): String? = when {
    p.cwd.isBlank() -> null
    p.cwd == bar && p.cwd == s.cwd && "cwd" !in p.oddIn -> null
    else -> "In ${plainly(tilde(p.cwd, homeOf(s)))}"
}

/** Which lines [shown] are of [all] that a field of [p] has: `Lines 1–8 of 60`; null when that is all of them. */
fun linesLine(p: PermissionPrompt, shown: List<PromptLine>, all: List<PromptLine>): String? {
    if (shown.isEmpty() || shown.size >= all.size) return null
    return "Lines ${shown.first().number}–${shown.last().last} of ${if (cut(p)) "at least " else ""}${all.last().last}"
}

/**
 * Whether only a part of [p] may have come, and only that part was looked through for what deletes.
 * Of one with something hidden in it an older agent doesn't say so: its size does.
 */
private fun cut(p: PermissionPrompt): Boolean =
    !p.allowable && (p.gap == "cut" || p.input.sumOf { it.text.encodeToByteArray().size } > CUT_FROM)

/** The server cuts a call at 32 KB, names and all. */
private const val CUT_FROM = 30_000

/** `Also: content, timeout and 3 more`: the fields of [p] besides [f]; null when there are none. */
fun othersLine(p: PermissionPrompt, f: PromptField?): String? {
    val others = p.input.filter { it !== f }
    if (others.isEmpty()) return null
    // One that found no room has no name either.
    val named = others.filter { it.name.isNotBlank() }.take(4)
    val names = named.map { o ->
        val points = codePoints(o.name)
        plainly(points.take(30).joinToString("", transform = ::string)) + if (points.size > 30) "…" else ""
    }
    val more = others.size - named.size
    return "Also: " + if (more == 0) names.joinToString(", ") else (if (names.isEmpty()) "" else names.joinToString(", ") + " and ") + "$more more"
}

/** A name for line [line] of the field at [field] in a call, among all that is shown of it. */
fun lineId(field: Int, line: Int): Long = ((field + 1L) shl 32) or line.toLong()

/**
 * What Allow waits for: the end, or lines before it that were not on screen though later ones were.
 * [lines] are those of each field of [p], [seen] says which ([lineId]) were.
 */
fun readLabel(p: PermissionPrompt, lines: List<List<PromptLine>>, seen: (Long) -> Boolean): String {
    val main = mainField(p)
    val says = saysField(p)
    val fields = p.input.indices.filter { p.input[it] !== says }
    for ((n, i) in fields.withIndex()) {
        val all = lines[i]
        val from = all.indexOfFirst { !seen(lineId(i, it.number)) }
        if (from < 0) continue
        val next = (from until all.size).firstOrNull { seen(lineId(i, all[it].number)) }
        // Nothing after it was on screen: there is only on to read.
        if (next == null && fields.drop(n + 1).none { k -> lines[k].any { seen(lineId(k, it.number)) } }) break
        val a = all[from].number
        val b = if (next == null) all.last().last else all[next].number - 1
        return (if (a == b) "Read line $a" else "Read lines $a–$b") + (if (p.input[i] === main) "" else " of ${straight(plainly(p.input[i].name))}") + " to allow"
    }
    return "Read to the end to allow"
}

/** What is easily overlooked in [p], in a line; null when nothing is known to be, which says nothing. */
fun hintLine(p: PermissionPrompt): String? {
    // One that is spelled out looks like no other.
    val (spelled, odd) = p.input.flatMap { it.odd }.partition { o -> codePoints(o.char).firstOrNull()?.let(::hides) == true }
    val marked = p.oddIn.isNotEmpty() || odd.isNotEmpty() || p.input.any { it.oddName }
    val more = p.input.any { it.oddMore }
    val out = mutableListOf<String>()
    if (marked || more || ("odd_characters" in p.hints && spelled.isEmpty())) {
        out += "possible look-alike letters, " + if (marked && more) "marked, and more, not marked" else if (marked) "marked" else "not marked"
    }
    for (h in p.hints.distinct()) when (h) {
        "odd_characters" -> {}
        "blank_run" -> out += "long blanks, more comes after"
        else -> out += plainly(h.replace('_', ' '))
    }
    return if (out.isEmpty()) null else "Look closely: ${out.joinToString("; ")}."
}

/** Whether the server's mask for a password stands in [p]: of one that is cut, too, it doesn't say so otherwise. */
private fun masked(p: PermissionPrompt): Boolean =
    MASK in p.tool || MASK in p.cwd || MASK in p.agent.orEmpty() || p.input.any { MASK in it.name || MASK in it.text }

private const val MASK = "•••"

/** Why [p] can't be allowed from here; null when it can. */
fun gapLine(p: PermissionPrompt): String? = if (p.allowable) null else when (p.gap) {
    // The server looks for what deletes only in what it sends, and of this one it doesn't send all.
    "cut" -> "Too long to show or check whole" + if (masked(p)) ", and something like a password may be hidden" else ""
    "hidden" -> "Something like a password in it is hidden"
    "unseen" -> "It has characters that don’t show"
    else -> "Not all of it can be shown"
} + ": allow it at a terminal."

/**
 * `Same as you allowed 4m ago`; null when it wasn't allowed lately. Asked for more often than once,
 * it may have been denied since: the server doesn't say, so nothing is said here.
 */
fun beforeLine(p: PermissionPrompt, now: Long): String? {
    val at = p.askedBefore?.takeIf { it.times == 1 }?.allowedAt ?: return null
    val min = ((now - at) / 60_000).coerceAtLeast(0)
    return "Same as you allowed " + if (min < 1) "just now" else "${min}m ago"
}
