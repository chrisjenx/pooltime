package dev.pooltime.core.drafts

import app.cash.sqldelight.db.SqlDriver
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.Json

/** An image attached to a draft: [id] is its `[Image #n]` number in a session reply. */
@Serializable
data class DraftImage(val id: Int, val type: String, val data: String)

/**
 * A file uploaded to a session's folder from its draft (`docs/mobile.md`, Files and videos): [id] is
 * its inline tag's number, `[Image #n]` when [image], else `[File #n: name]` ([fileToken]). It is
 * uploading until [path] (relative to the session's folder) or [error] is set.
 */
@Serializable
data class DraftFile(
    val id: Int,
    val name: String,
    val mime: String = "",
    val size: Long? = null,
    val image: Boolean = false,
    val path: String? = null,
    val error: String? = null,
) {
    val done: Boolean get() = path != null
    val failed: Boolean get() = path == null && error != null
    val token: String get() = fileToken(id, name, image)
}

/**
 * What a composer holds. [selStart]..[selEnd] is the cursor or selection in [text] (-1: unknown,
 * the end), kept so an image added after the photo picker goes where the cursor was. [files]: a
 * session reply's uploads, each a tag in [text].
 */
data class Draft(
    val text: String = "",
    val images: List<DraftImage> = emptyList(),
    val selStart: Int = -1,
    val selEnd: Int = -1,
    val files: List<DraftFile> = emptyList(),
) {
    val isEmpty: Boolean get() = text.isBlank() && images.isEmpty() && files.isEmpty()
}

/** Draft keys, one per composer. */
object DraftKeys {
    fun session(id: String) = "session:$id"
    fun chat(id: String) = "chat:$id"

    /** The picks on a session's open question card ([QuestionDraft]). */
    fun question(sessionId: String) = "question:$sessionId"

    /** What is written about a session's open plan ([PlanDraft]). */
    fun plan(sessionId: String) = "plan:$sessionId"

    /** What was typed and answered on the board of job [job] and is not known to have arrived. */
    fun board(job: String) = "board:$job"

    /** The words typed for a Deny of a session's permission prompt; never anything of the prompt. */
    fun prompt(sessionId: String) = "prompt:$sessionId"

    /** The ids of a session's permission prompts that an answer went out to whose end nobody knows, and which answer. */
    fun promptSent(sessionId: String) = "prompt-sent:$sessionId"

    /** What was typed, answered and said on the assistants' lists and hasn't arrived. */
    const val LISTS = "lists"

    /** What was answered to sessions from an assistant's page and isn't known to be there. */
    const val NEEDS = "needs"

    /** The levels changed and the words written on the pages of assistants that are being set up. */
    const val SET_UP = "set-up"
    const val NEW_SESSION = "new-session"
}

/**
 * What the user was typing, per composer, in SQLite (D53): it survives leaving the screen, the app
 * going to the background or being killed, rotation and folding. Writes are debounced per key
 * ([debounceMs]) so a typing burst writes once; [flush] writes what is pending now (the screen
 * leaving, the app stopping). A draft is deleted only by [clear], which the screens call when a send
 * succeeded, and an empty draft is not kept.
 */
class DraftStore(
    internal val driver: SqlDriver,
    internal val scope: CoroutineScope,
    private val debounceMs: Long = 300,
    private val clock: () -> Long = ::nowMs,
) {
    private val q = PooltimeDb(driver).draftQueries
    private val imagesSer = ListSerializer(DraftImage.serializer())
    private val filesSer = ListSerializer(DraftFile.serializer())
    private val json = Json { ignoreUnknownKeys = true }
    private val pending = HashMap<String, Draft>()
    private val jobs = HashMap<String, Job>()

    fun load(key: String): Draft {
        pending[key]?.let { return it }
        val row = q.draft(key).executeAsOneOrNull() ?: return Draft()
        val images = runCatching { json.decodeFromString(imagesSer, row.images) }.getOrDefault(emptyList())
        val files = runCatching { json.decodeFromString(filesSer, row.files) }.getOrDefault(emptyList())
        return Draft(row.text, images, row.sel_start.toInt(), row.sel_end.toInt(), files)
    }

    fun update(key: String, draft: Draft) {
        pending[key] = draft
        jobs.remove(key)?.cancel()
        jobs[key] = scope.launch {
            delay(debounceMs)
            write(key)
        }
    }

    private val _replaced = MutableSharedFlow<String>(extraBufferCapacity = 8)

    /** The keys of drafts changed from outside their composer: an open one takes the new draft over. */
    val replaced: SharedFlow<String> = _replaced

    /** As [update], from outside the draft's composer (something shared into the app). */
    fun replace(key: String, draft: Draft) {
        update(key, draft)
        _replaced.tryEmit(key)
    }

    /** Write every pending draft now; false when one couldn't be (a full disk): it stays pending. */
    fun flush(): Boolean = pending.keys.toList().map(::write).all { it }

    fun clear(key: String) {
        pending.remove(key)
        jobs.remove(key)?.cancel()
        // An empty one is written later where that fails.
        if (runCatching { q.deleteDraft(key) }.isFailure) pending[key] = Draft()
    }

    fun keys(): List<String> = q.draftKeys().executeAsList()

    /** Leaving the fleet forgets everything typed for it. */
    fun clearAll() {
        pending.clear()
        jobs.values.forEach { it.cancel() }
        jobs.clear()
        q.deleteAllDrafts()
    }

    private fun write(key: String): Boolean {
        val d = pending[key] ?: return true
        jobs.remove(key)?.cancel()
        return runCatching {
            if (d.isEmpty) q.deleteDraft(key) else q.saveDraft(key, d.text, json.encodeToString(imagesSer, d.images), clock(), d.selStart.toLong(), d.selEnd.toLong(), json.encodeToString(filesSer, d.files))
        }.onSuccess { pending.remove(key) }.isSuccess
    }
}
