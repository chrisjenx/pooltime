package dev.pooltime.core.repo

import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.store.FileCache
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.MapSerializer
import kotlinx.serialization.builtins.serializer

/**
 * The newest part of each recently opened session's transcript, on the device, so opening a session
 * shows its conversation at once while the live stream connects (the stream then replaces it).
 * Small on purpose: the last [MAX_ENTRIES] entries of at most [MAX_SESSIONS] sessions, each file at
 * most about [MAX_BYTES] bytes. Stored unencrypted in the app's private cache (as the session list
 * is). Cleared with everything else when the phone leaves the fleet.
 */
class TranscriptCache(private val files: FileCache, private val clock: () -> Long) {
    @Serializable
    data class Saved(val entries: List<TranscriptEntry> = emptyList(), val before: Long? = null, val savedAt: Long = 0)

    private val indexSer = MapSerializer(String.serializer(), Long.serializer())

    /** The index is read, changed and written back: one writer at a time. */
    private val lock = Mutex()

    private fun name(sessionId: String) = PREFIX + sessionId.filter { it.isLetterOrDigit() || it == '-' }.take(64) + ".json"

    private fun index(): Map<String, Long> =
        files.read(INDEX)?.let { runCatching { FleetJson.decodeFromString(indexSer, it) }.getOrNull() }.orEmpty()

    fun load(sessionId: String): Saved? =
        files.read(name(sessionId))?.let { runCatching { FleetJson.decodeFromString(Saved.serializer(), it) }.getOrNull() }
            ?.takeIf { it.entries.isNotEmpty() }

    /** Keep the newest of [entries] (oldest first) for [sessionId]; [before] is where older history ends. */
    suspend fun save(sessionId: String, entries: List<TranscriptEntry>, before: Long?) {
        if (entries.isEmpty()) return
        var keep = entries.takeLast(MAX_ENTRIES)
        var text = encode(keep, before, cut = keep.size < entries.size)
        // Too big (long tool results): keep fewer, newest first.
        while (utf8Size(text) > MAX_BYTES && keep.size > 10) {
            keep = keep.takeLast(keep.size / 2)
            text = encode(keep, before, cut = true)
        }
        if (utf8Size(text) > MAX_BYTES) return
        lock.withLock {
            files.write(name(sessionId), text)
            val now = clock()
            val idx = index() + (sessionId to now)
            val drop = idx.entries.sortedByDescending { it.value }.drop(MAX_SESSIONS).map { it.key }
            drop.forEach { files.delete(name(it)) }
            files.write(INDEX, FleetJson.encodeToString(indexSer, idx - drop.toSet()))
        }
    }

    /** The cut copy starts after older pages: paging back resumes from its first entry. */
    private fun encode(keep: List<TranscriptEntry>, before: Long?, cut: Boolean): String {
        val b = if (cut) keep.first().offset else before
        return FleetJson.encodeToString(Saved.serializer(), Saved(keep, b, clock()))
    }

    /**
     * Every saved transcript (whether the index knows it or not), and the copies of session files
     * handed to other apps (Share, Open with): leaving the fleet leaves none of its content behind.
     */
    suspend fun clearAll() = lock.withLock {
        (index().keys.map(::name) + files.names().filter { it.startsWith(PREFIX) }).toSet().forEach(files::delete)
        files.delete(INDEX)
        files.clearShared()
    }

    companion object {
        const val MAX_ENTRIES = 150
        const val MAX_SESSIONS = 30
        const val MAX_BYTES = 1_500_000
        private const val INDEX = "transcripts.json"
        private const val PREFIX = "transcript-"

        /** [s]'s size in UTF-8, without encoding it. */
        fun utf8Size(s: String): Int {
            var n = 0
            var i = 0
            while (i < s.length) {
                val c = s[i]
                n += when {
                    c.code < 0x80 -> 1
                    c.code < 0x800 -> 2
                    c.isHighSurrogate() && i + 1 < s.length && s[i + 1].isLowSurrogate() -> { i++; 4 }
                    else -> 3
                }
                i++
            }
            return n
        }
    }
}
