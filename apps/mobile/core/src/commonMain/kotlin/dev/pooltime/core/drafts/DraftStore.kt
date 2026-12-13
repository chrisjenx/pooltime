package dev.pooltime.core.drafts

import app.cash.sqldelight.db.SqlDriver
import dev.pooltime.core.db.PooltimeDb
import dev.pooltime.core.util.nowMs
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.json.Json

/** An image attached to a draft: [id] is its `[Image #n]` number in a session reply. */
@Serializable
data class DraftImage(val id: Int, val type: String, val data: String)

/**
 * What a composer holds. [selStart]..[selEnd] is the cursor or selection in [text] (-1: unknown,
 * the end), kept so an image added after the photo picker goes where the cursor was.
 */
data class Draft(val text: String = "", val images: List<DraftImage> = emptyList(), val selStart: Int = -1, val selEnd: Int = -1) {
    val isEmpty: Boolean get() = text.isBlank() && images.isEmpty()
}

/** Draft keys, one per composer. */
object DraftKeys {
    fun session(id: String) = "session:$id"
    fun chat(id: String) = "chat:$id"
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
    driver: SqlDriver,
    private val scope: CoroutineScope,
    private val debounceMs: Long = 300,
    private val clock: () -> Long = ::nowMs,
) {
    private val q = PooltimeDb(driver).draftQueries
    private val imagesSer = ListSerializer(DraftImage.serializer())
    private val json = Json { ignoreUnknownKeys = true }
    private val pending = HashMap<String, Draft>()
    private val jobs = HashMap<String, Job>()

    fun load(key: String): Draft {
        pending[key]?.let { return it }
        val row = q.draft(key).executeAsOneOrNull() ?: return Draft()
        val images = runCatching { json.decodeFromString(imagesSer, row.images) }.getOrDefault(emptyList())
        return Draft(row.text, images, row.sel_start.toInt(), row.sel_end.toInt())
    }

    fun update(key: String, draft: Draft) {
        pending[key] = draft
        jobs.remove(key)?.cancel()
        jobs[key] = scope.launch {
            delay(debounceMs)
            write(key)
        }
    }

    /** Write every pending draft now. */
    fun flush() {
        for (key in pending.keys.toList()) write(key)
    }

    fun clear(key: String) {
        pending.remove(key)
        jobs.remove(key)?.cancel()
        q.deleteDraft(key)
    }

    fun keys(): List<String> = q.draftKeys().executeAsList()

    /** Leaving the fleet forgets everything typed for it. */
    fun clearAll() {
        pending.clear()
        jobs.values.forEach { it.cancel() }
        jobs.clear()
        q.deleteAllDrafts()
    }

    private fun write(key: String) {
        val d = pending.remove(key) ?: return
        jobs.remove(key)?.cancel()
        if (d.isEmpty) q.deleteDraft(key) else q.saveDraft(key, d.text, json.encodeToString(imagesSer, d.images), clock(), d.selStart.toLong(), d.selEnd.toLong())
    }
}
