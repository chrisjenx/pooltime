package dev.pooltime.core.board

import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.store.FileCache
import kotlinx.serialization.Serializable

/**
 * The last board fetched from each session, on the device: shown at launch until the server answers
 * and while there is no connection. Unencrypted in the app's private cache, as the session list is.
 */
class BoardCache(private val files: FileCache) {
    /** The file as it came ([text]), the version the session's row had then, and when (Unix ms). */
    @Serializable
    data class Saved(val text: String = "", val version: String = "", val at: Long = 0)

    private fun name(sessionId: String) = PREFIX + sessionId.filter { it.isLetterOrDigit() || it == '-' }.take(64) + ".json"

    fun load(sessionId: String): Saved? =
        files.read(name(sessionId))?.let { runCatching { FleetJson.decodeFromString(Saved.serializer(), it) }.getOrNull() }
            ?.takeIf { it.text.isNotEmpty() }

    /** Keep [saved] for [sessionId], and drop the boards of sessions the fleet no longer lists ([listed]). */
    fun save(sessionId: String, saved: Saved, listed: Collection<String>) {
        val keep = (listed + sessionId).mapTo(HashSet(), ::name)
        files.names().filter { it.startsWith(PREFIX) && it !in keep }.forEach(files::delete)
        files.write(name(sessionId), FleetJson.encodeToString(Saved.serializer(), saved))
    }

    /** Leaving the fleet leaves none of its content behind. */
    fun clearAll() = files.names().filter { it.startsWith(PREFIX) }.forEach(files::delete)

    private companion object {
        const val PREFIX = "board-"
    }
}
