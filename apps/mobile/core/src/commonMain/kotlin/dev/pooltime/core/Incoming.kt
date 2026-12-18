package dev.pooltime.core

import dev.pooltime.core.drafts.Draft
import dev.pooltime.core.drafts.DraftImage
import dev.pooltime.core.drafts.imageToken
import dev.pooltime.core.drafts.insertInline
import dev.pooltime.core.drafts.insertOnOwnLine
import dev.pooltime.core.drafts.nextAttachmentId
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Where a shortcut goes: a new session or a new chat. */
enum class NewTarget { Session, Chat }

/**
 * Text, images and other files shared into the app from another app (the share sheet), not yet
 * placed. Images travel inline with a prompt; other [files] (a video, say) are uploaded to an
 * existing session's folder.
 */
data class Shared(
    val text: String,
    val images: List<DraftImage> = emptyList(),
    val files: List<dev.pooltime.core.upload.UploadSource> = emptyList(),
) {
    val isEmpty: Boolean get() = text.isBlank() && images.isEmpty() && files.isEmpty()
}

/**
 * What arrives from outside besides join codes and session links (those are [DeepLinks]): app
 * shortcuts / quick actions (`pooltime://new/session`, `pooltime://new/chat`) and things shared
 * into the app. The UI consumes each once.
 */
object Incoming {
    private val _target = MutableStateFlow<NewTarget?>(null)
    val target: StateFlow<NewTarget?> = _target.asStateFlow()

    private val _shared = MutableStateFlow<Shared?>(null)
    val shared: StateFlow<Shared?> = _shared.asStateFlow()

    /** Handles a `pooltime://new/...` link; false when it is not one. */
    fun handle(url: String): Boolean {
        val t = parseNew(url) ?: return false
        _target.value = t
        return true
    }

    fun share(s: Shared) {
        if (!s.isEmpty) _shared.value = s.copy(text = s.text.take(MAX_SHARED_TEXT))
    }

    fun consumeTarget() {
        _target.value = null
    }

    fun consumeShared() {
        _shared.value = null
    }

    fun parseNew(url: String): NewTarget? {
        val rest = url.trim().removePrefix("pooltime://new/").takeIf { it != url.trim() } ?: return null
        return when (rest.substringBefore('?').substringBefore('#').trimEnd('/')) {
            "session" -> NewTarget.Session
            "chat" -> NewTarget.Chat
            else -> null
        }
    }

    /** Shared text is a prompt, not a document: anything longer is cut. */
    const val MAX_SHARED_TEXT = 20_000
}

/** One line from a share: the subject (a page title) above the text (often its link), without repeats. */
fun sharedText(subject: String?, text: String?): String =
    listOfNotNull(subject?.trim()?.takeIf { it.isNotEmpty() }, text?.trim()?.takeIf { it.isNotEmpty() })
        .distinct()
        .joinToString("\n")

/** Shared images are downscaled JPEGs (base64); a share holds them before it knows its composer. */
fun sharedJpeg(base64: String, n: Int) = DraftImage(n, "image/jpeg", base64)

/**
 * A share placed into a composer's draft where its cursor was left (the end when unknown): its text
 * on a line of its own; its images after the draft's, numbered on from its attachments. A session
 * prompt refers to its images as `[Image #n]` tags, in line after the text in the order shared, and
 * names them by extension; a chat keeps media types. [after]: an attachment number already taken.
 */
fun Draft.withShared(s: Shared, session: Boolean, after: Int = 0): Draft {
    var next = nextAttachmentId(images.map { it.id }, files.map { it.id }, after)
    val added = s.images.map { it.copy(id = next++, type = if (session) "jpg" else "image/jpeg") }
    val shared = s.text.trim()
    var start = if (selStart in 0..text.length) selStart else text.length
    var end = if (selEnd in start..text.length) selEnd else start
    var out = text
    if (shared.isNotEmpty()) {
        val put = insertOnOwnLine(out, start, end, shared)
        out = put.text
        start = put.cursor
        end = put.cursor
    }
    if (session) {
        for (img in added) {
            val put = insertInline(out, start, end, imageToken(img.id))
            out = put.text
            start = put.cursor
            end = put.cursor
        }
    }
    if (out == text) return copy(images = images + added)
    return copy(text = out, images = images + added, selStart = start, selEnd = end)
}

/**
 * Everything [read] yields (it fills a buffer and returns the count, or -1 at the end) when that is
 * at most [max] bytes, else null, reading no more than [max] plus one buffer. For files shared
 * into the app, whose size is whatever the other app says.
 */
fun readCapped(max: Int, read: (ByteArray) -> Int): ByteArray? {
    val chunks = ArrayList<ByteArray>()
    var total = 0L
    while (true) {
        val buf = ByteArray(64 * 1024)
        val n = read(buf)
        if (n < 0) break
        total += n
        if (total > max) return null
        chunks += if (n == buf.size) buf else buf.copyOf(n)
    }
    val out = ByteArray(total.toInt())
    var at = 0
    for (c in chunks) {
        c.copyInto(out, at)
        at += c.size
    }
    return out
}
