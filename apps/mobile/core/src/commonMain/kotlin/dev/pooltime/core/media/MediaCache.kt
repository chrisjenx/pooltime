package dev.pooltime.core.media

import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** The app-private folder played copies live in (`cacheDir/media` on Android, `Caches/media` on iOS). */
interface MediaFiles {
    /** Writes [bytes] to [name] in the folder and returns the copy's absolute path. */
    fun write(name: String, bytes: ByteArray): String

    fun delete(name: String)

    /** Removes every file in the folder. */
    fun clear()
}

/** A copy being played: [path] for the player, [name] to give it back with. */
data class MediaFile(val name: String, val path: String, val size: Long)

/**
 * Copies of videos and audio for the platform players, which play files and not bytes: the fleet
 * API hands the viewer a file's bytes (behind the device's token), not a URL a player can fetch.
 *
 * A copy lives while a player shows it: [acquire] writes it when the player appears and [release]
 * deletes it when the player goes (the viewer still holds the bytes, so coming back writes it
 * again). Copies not playing are evicted, oldest first, to keep the folder under [maxBytes];
 * copies playing are never deleted under a player, so two players side by side may go over it.
 * The folder is emptied when the cache is made, once per process: copies a killed app left behind.
 */
class MediaCache(
    private val files: MediaFiles,
    private val maxBytes: Long = MAX_BYTES,
    private val io: CoroutineDispatcher = Dispatchers.Default,
) {
    private val lock = Mutex()

    /** Every copy written and not yet deleted, oldest first, and whether a player holds it. */
    private val kept = LinkedHashMap<String, Pair<MediaFile, Boolean>>()
    private var seq = 0

    init {
        runCatching { files.clear() }
    }

    /** Writes [bytes] as a copy with extension [ext] (players pick the format by it) and holds it. */
    suspend fun acquire(ext: String, bytes: ByteArray): MediaFile = lock.withLock {
        // Room first: copies no player holds go, oldest first.
        var total = kept.values.sumOf { it.first.size }
        val it = kept.entries.iterator()
        while (total + bytes.size > maxBytes && it.hasNext()) {
            val (name, entry) = it.next()
            if (entry.second) continue
            withContext(io) { runCatching { files.delete(name) } }
            total -= entry.first.size
            it.remove()
        }
        val name = "m${seq++}." + ext.filter { c -> c.isLetterOrDigit() }.ifEmpty { "bin" }
        val path = withContext(io) { files.write(name, bytes) }
        MediaFile(name, path, bytes.size.toLong()).also { kept[name] = it to true }
    }

    /** The player is gone: the copy is deleted. */
    suspend fun release(file: MediaFile) = lock.withLock {
        kept.remove(file.name)
        withContext(io) { runCatching { files.delete(file.name) } }
        Unit
    }

    /** The names of the copies kept, oldest first (for tests). */
    suspend fun names(): List<String> = lock.withLock { kept.keys.toList() }

    companion object {
        /** A few files at the fleet agent's 25 MiB cap. */
        const val MAX_BYTES: Long = 80L shl 20
    }
}

/**
 * The fleet agent's refusal of a file over its cap: "`<path>` is 30 MiB; the limit is 25 MiB".
 * [sizeMb] is whole MiB, rounded down by the agent.
 */
data class TooLarge(val sizeMb: Int, val limitMb: Int) {
    /** "Too large to open on the phone (30 MB, limit 25 MB)". */
    val message: String
        get() {
            val size = if (sizeMb > limitMb) "$sizeMb MB" else "over $limitMb MB"
            return "Too large to open on the phone ($size, limit $limitMb MB)"
        }

    companion object {
        private val RE = Regex("""\bis (\d+(?:\.\d+)?) MiB; the limit is (\d+) MiB""")

        /** The size and limit in an agent's error [message], or null when it is another error. */
        fun parse(message: String?): TooLarge? {
            val m = RE.find(message ?: return null) ?: return null
            val size = m.groupValues[1].substringBefore('.').toIntOrNull() ?: return null
            val limit = m.groupValues[2].toIntOrNull() ?: return null
            return TooLarge(size, limit)
        }
    }
}
