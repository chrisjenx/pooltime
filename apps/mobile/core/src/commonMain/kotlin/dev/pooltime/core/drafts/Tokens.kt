package dev.pooltime.core.drafts

import dev.pooltime.core.upload.DEFAULT_MIME
import dev.pooltime.core.upload.sizeLabel
import kotlin.math.abs

/*
 * An attachment shows once, as a tag in line with the reply's text, the way Claude Code shows a
 * pasted image: `[Image #1]` for an image, `[File #2: notes.pdf]` for another file. The tag is text
 * (so it is kept, moved and sent with the rest) that the composer draws as one chip: the cursor
 * never lands inside it and one backspace removes all of it ([guardEdit]). On sending, an uploaded
 * file's tag becomes its path on the session's machine ([expandTokens]).
 */

/** An image's tag. */
fun imageToken(id: Int): String = "[Image #$id]"

/** An uploaded file's tag: an image's ([imageToken]) or `[File #n: name]`. */
fun fileToken(id: Int, name: String, image: Boolean): String =
    if (image) imageToken(id) else "[File #$id: ${tokenName(name)}]"

/** Characters that reorder text around them (bidi controls): a name could make a tag read as something else. */
private fun isBidiControl(c: Char) = c == '\u061C' || c == '\u200E' || c == '\u200F' || c in '\u202A'..'\u202E' || c in '\u2066'..'\u2069'

/**
 * A file name fit for a tag: on one line, without brackets or bidi controls, and at most [max]
 * characters (the extension kept, never cutting a surrogate pair).
 */
fun tokenName(name: String, max: Int = 32): String {
    val clean = name.filterNot(::isBidiControl)
        .map { if (it == '[' || it == ']' || it == '\n' || it == '\r') ' ' else it }.joinToString("").trim().ifEmpty { "file" }
    if (clean.length <= max) return clean
    val dot = clean.lastIndexOf('.')
    val ext = if (dot > 0 && clean.length - dot <= 8) clean.substring(dot) else ""
    var cut = max - ext.length - 1
    if (cut > 0 && clean[cut - 1].isHighSurrogate()) cut--
    return clean.substring(0, cut).trimEnd() + "…" + ext
}

/** A tag in a text: attachment [id] at [start]..[end] (exclusive). */
data class Token(val id: Int, val start: Int, val end: Int)

private val TOKEN = Regex("""\[(?:Image|File) #(\d+)(?:: [^\]\n]*)?]""")

/**
 * The tags in [text] of the attachments [expected] knows (by id, its exact tag), in order. Only an
 * attachment's first tag counts: a pasted copy of it stays plain text.
 */
fun tokensIn(text: String, expected: Map<Int, String>): List<Token> {
    if (expected.isEmpty()) return emptyList()
    val seen = HashSet<Int>()
    return TOKEN.findAll(text).mapNotNull { m ->
        val id = m.groupValues[1].toIntOrNull() ?: return@mapNotNull null
        if (expected[id] == m.value && seen.add(id)) Token(id, m.range.first, m.range.last + 1) else null
    }.toList()
}

/** The number the next attachment of a draft gets: one more than any it has (or [after], a number already taken). */
fun nextAttachmentId(images: List<Int>, files: List<Int>, after: Int = 0): Int =
    maxOf(images.maxOrNull() ?: 0, files.maxOrNull() ?: 0, after) + 1

/**
 * [insert] (a tag) in place of [text]'s selection [start]..[end] (the cursor when equal; the end
 * when out of range), in line with the words around it: a space goes before it unless it starts the
 * text or follows white space, and one after it unless white space follows already (at the end too,
 * so typing carries on after it). The cursor lands after that space.
 */
fun insertInline(text: String, start: Int, end: Int, insert: String): Inserted {
    val s = if (start < 0 || start > text.length) text.length else start
    val e = if (end < s || end > text.length) s else end
    val before = text.substring(0, s)
    val after = text.substring(e)
    val pre = if (before.isEmpty() || before.last().isWhitespace()) "" else " "
    val head = before + pre + insert
    return if (after.firstOrNull()?.isWhitespace() == true) Inserted(head + after, head.length + 1) else Inserted("$head $after", head.length + 1)
}

/** [text] without the tag at [t] and one space beside it; the cursor [cursor] moves with the text before it. */
fun removeToken(text: String, t: Token, cursor: Int): Inserted {
    var from = t.start
    var to = t.end
    if (to < text.length && text[to] == ' ') to++ else if (from > 0 && text[from - 1] == ' ') from--
    val out = text.removeRange(from, to)
    val c = when {
        cursor <= from -> cursor
        cursor >= to -> cursor - (to - from)
        else -> from
    }
    return Inserted(out, c.coerceIn(0, out.length))
}

/** A composer edit after [guardEdit]: the text and selection to keep, and the tag tapped, if one was. */
data class Guarded(val text: String, val selStart: Int, val selEnd: Int, val tapped: Int? = null)

/**
 * The composer's edit from [old] (with its selection [oldStart]..[oldEnd]) to [new] (with
 * [newStart]..[newEnd]), with the tags of [expected] kept whole:
 * - an edit that takes away part of a tag (a backspace at its end, say) takes all of it;
 * - text typed inside a tag goes after it;
 * - a cursor moved into a tag goes to its far edge, and a tap that put it there (a jump of more
 *   than one character, with [pointer] input) is reported as [Guarded.tapped];
 * - a selection that ends inside a tag grows to take the whole tag.
 */
fun guardEdit(
    old: String,
    oldStart: Int,
    oldEnd: Int,
    new: String,
    newStart: Int,
    newEnd: Int,
    expected: Map<Int, String>,
    pointer: Boolean = true,
): Guarded {
    val tokens = tokensIn(old, expected)
    if (tokens.isEmpty()) return Guarded(new, newStart, newEnd)
    fun inside(t: Token, at: Int) = at > t.start && at < t.end
    if (new == old) {
        if (newStart == newEnd) {
            val t = tokens.firstOrNull { inside(it, newStart) } ?: return Guarded(new, newStart, newEnd)
            val jump = oldStart != oldEnd || abs(newStart - oldEnd) > 1
            val tap = jump && pointer
            // Not a tap (Ctrl+arrow, a screen reader): on to the edge it was moving towards.
            val to = if (tap || newStart > oldEnd) t.end else t.start
            return Guarded(new, to, to, if (tap) t.id else null)
        }
        val lo = minOf(newStart, newEnd)
        val hi = maxOf(newStart, newEnd)
        val s = tokens.firstOrNull { inside(it, lo) }?.start ?: lo
        val e = tokens.firstOrNull { inside(it, hi) }?.end ?: hi
        return if (newStart <= newEnd) Guarded(new, s, e) else Guarded(new, e, s)
    }
    // The one place the text changed: the common start (no further than the cursor after the edit,
    // which sits at the edit's end, nor than the selection before it, where the edit began: typing
    // "[" just before a tag must not be read as an edit inside it) and the common end.
    var p = 0
    val shortest = minOf(old.length, new.length)
    while (p < shortest && old[p] == new[p]) p++
    if (newStart == newEnd && newStart in 0..p) p = newStart
    val before = minOf(oldStart, oldEnd)
    if (before in 0 until p) p = before
    var sfx = 0
    while (sfx < shortest - p && old[old.length - 1 - sfx] == new[new.length - 1 - sfx]) sfx++
    val oldFrom = p
    val oldTo = old.length - sfx
    val inserted = new.substring(p, new.length - sfx)
    if (oldFrom == oldTo) {
        // Nothing taken away: typing inside a tag goes after it.
        val t = tokens.firstOrNull { inside(it, oldFrom) } ?: return Guarded(new, newStart, newEnd)
        val text = old.substring(0, t.end) + inserted + old.substring(t.end)
        val c = t.end + inserted.length
        return Guarded(text, c, c)
    }
    val hit = tokens.filter { it.start < oldTo && it.end > oldFrom }
    if (hit.all { oldFrom <= it.start && oldTo >= it.end }) return Guarded(new, newStart, newEnd)
    val from = minOf(oldFrom, hit.minOf { it.start })
    val to = maxOf(oldTo, hit.maxOf { it.end })
    val text = old.substring(0, from) + inserted + old.substring(to)
    val c = from + inserted.length
    return Guarded(text, c, c)
}

/**
 * [text] as sent to the session: each uploaded file's tag names the file where it is on the
 * session's machine, `[Image #1: .pooltime-uploads/clip.png]` or
 * `[File #2: .pooltime-uploads/notes.pdf (application/pdf, 1.2 MB)]`, so Claude can read it with
 * its tools. Pasted images' tags stay as they are (the agent adds Claude Code's source line).
 */
fun expandTokens(text: String, files: List<DraftFile>): String {
    val done = files.filter { it.done }
    if (done.isEmpty()) return text
    val byId = done.associateBy { it.id }
    var out = text
    for (t in tokensIn(text, done.associate { it.id to it.token }).asReversed()) {
        val f = byId.getValue(t.id)
        val tag = if (f.image) "[Image #${f.id}: ${f.path}]" else "[File #${f.id}: ${f.path} (${f.mime.ifBlank { DEFAULT_MIME }}${f.size?.let { ", " + sizeLabel(it) } ?: ""})]"
        out = out.replaceRange(t.start, t.end, tag)
    }
    return out
}

/** Whether [mime] (or failing that, [name]'s extension) is an image's, which gets an `[Image #n]` tag. */
fun isImage(mime: String, name: String): Boolean =
    mime.startsWith("image/") ||
        ((mime.isBlank() || mime == DEFAULT_MIME) && name.substringAfterLast('.', "").lowercase() in setOf("png", "jpg", "jpeg", "gif", "webp", "heic"))

/** [this] with a tag for an upload of [name] put in at its cursor: the draft and the upload's id. */
fun Draft.withUpload(name: String, mime: String, size: Long?, after: Int = 0): Pair<Draft, Int> {
    val id = nextAttachmentId(images.map { it.id }, files.map { it.id }, after)
    val f = DraftFile(id, name, mime, size, image = isImage(mime, name))
    val put = insertInline(text, selStart, selEnd, f.token)
    return copy(text = put.text, selStart = put.cursor, selEnd = put.cursor, files = files + f) to id
}

/** [this] with upload [id] done: the file is at [path] on the session's machine. */
fun Draft.withUploadDone(id: Int, path: String, size: Long): Draft =
    copy(files = files.map { if (it.id == id) it.copy(path = path, size = size, error = null) else it })

/** [this] with upload [id] failed for [error]. */
fun Draft.withUploadFailed(id: Int, error: String): Draft =
    copy(files = files.map { if (it.id == id && it.path == null) it.copy(error = error) else it })

/** What an attachment's tag shows. */
enum class AttachmentState { Ready, Uploading, Failed }

/**
 * An attachment of a session reply, as its tag in the composer shows it: a pasted image ([data],
 * base64, sent with the reply) or a file uploaded to the session's folder ([path] once done).
 */
data class AttachmentUi(
    val id: Int,
    /** Its tag in the text. */
    val token: String,
    val name: String,
    val image: Boolean,
    val state: AttachmentState,
    val phase: dev.pooltime.core.upload.UploadPhase? = null,
    val fraction: Float? = null,
    val error: String? = null,
    val path: String? = null,
    val data: String? = null,
    /** A failed upload whose file is still at hand: it can go again. */
    val canRetry: Boolean = false,
)

/** The reply's attachments, by id, with how their uploads are doing ([live]). */
fun attachmentsOf(
    images: List<dev.pooltime.core.proto.PastedImage>,
    files: List<DraftFile>,
    live: Map<Int, dev.pooltime.core.upload.UploadUi>,
    canRetry: (Int) -> Boolean = { false },
): List<AttachmentUi> {
    val pasted = images.map { AttachmentUi(it.id, imageToken(it.id), "Image #${it.id}", image = true, state = AttachmentState.Ready, data = it.data) }
    val uploaded = files.map { f ->
        val l = live[f.id]
        val state = when {
            f.done -> AttachmentState.Ready
            l?.phase == dev.pooltime.core.upload.UploadPhase.Failed || (l == null && f.failed) -> AttachmentState.Failed
            else -> AttachmentState.Uploading
        }
        AttachmentUi(
            f.id, f.token, f.name, f.image, state,
            phase = l?.phase, fraction = l?.fraction,
            error = if (state == AttachmentState.Failed) l?.error ?: f.error else null,
            path = f.path,
            canRetry = state == AttachmentState.Failed && canRetry(f.id),
        )
    }
    return (pasted + uploaded).sortedBy { it.id }
}

/** Why a reply with [attachments] can't go yet, or null when it can. */
fun sendBlockedBy(attachments: List<AttachmentUi>): String? = when {
    attachments.any { it.state == AttachmentState.Failed } -> "An upload failed: tap its tag to retry or remove it"
    attachments.any { it.state == AttachmentState.Uploading } -> "Waiting for the upload to finish…"
    else -> null
}

/** What a stale upload says: the app stopped while it went, and its file is no longer at hand. */
const val UPLOAD_INTERRUPTED = "The upload stopped when the app closed: remove it and pick the file again."
