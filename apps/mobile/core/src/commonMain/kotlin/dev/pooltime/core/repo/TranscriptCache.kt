package dev.pooltime.core.repo

import dev.pooltime.core.proto.FleetJson
import dev.pooltime.core.proto.TranscriptEntry
import dev.pooltime.core.store.FileCache
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.MapSerializer
import kotlinx.serialization.builtins.serializer

/**
 * The newest part of each recently opened session's transcript, on the device, so opening a session
 * shows its conversation at once while the live stream connects (the stream then replaces it).
 * Small on purpose: the last [MAX_ENTRIES] entries of at most [MAX_SESSIONS] sessions, each file at
 * most about [MAX_BYTES]. Cleared with everything else when the phone leaves the fleet.
 */
class TranscriptCache(private val files: FileCache, private val clock: () -> Long) {
    @Serializable
    data class Saved(val entries: List<TranscriptEntry> = emptyList(), val before: Long? = null, val savedAt: Long = 0)

    private val indexSer = MapSerializer(String.serializer(), Long.serializer())

    private fun name(sessionId: String) = "transcript-" + sessionId.filter { it.isLetterOrDigit() || it == '-' }.take(64) + ".json"

    private fun index(): Map<String, Long> =
        files.read(INDEX)?.let { runCatching { FleetJson.decodeFromString(indexSer, it) }.getOrNull() }.orEmpty()

    fun load(sessionId: String): Saved? =
        files.read(name(sessionId))?.let { runCatching { FleetJson.decodeFromString(Saved.serializer(), it) }.getOrNull() }
            ?.takeIf { it.entries.isNotEmpty() }

    /** Keep the newest of [entries] (oldest first) for [sessionId]; [before] is where older history ends. */
    fun save(sessionId: String, entries: List<TranscriptEntry>, before: Long?) {
        if (entries.isEmpty()) return
        var keep = entries.takeLast(MAX_ENTRIES)
        var text = encode(keep, before, cut = keep.size < entries.size)
        // Too big (long tool results): keep fewer, newest first.
        while (text.length > MAX_BYTES && keep.size > 10) {
            keep = keep.takeLast(keep.size / 2)
            text = encode(keep, before, cut = true)
        }
        if (text.length > MAX_BYTES) return
        files.write(name(sessionId), text)
        val now = clock()
        val idx = index() + (sessionId to now)
        val drop = idx.entries.sortedByDescending { it.value }.drop(MAX_SESSIONS).map { it.key }
        drop.forEach { files.delete(name(it)) }
        files.write(INDEX, FleetJson.encodeToString(indexSer, idx - drop.toSet()))
    }

    /** The cut copy starts after older pages: paging back resumes from its first entry. */
    private fun encode(keep: List<TranscriptEntry>, before: Long?, cut: Boolean): String {
        val b = if (cut) keep.first().offset else before
        return FleetJson.encodeToString(Saved.serializer(), Saved(keep, b, clock()))
    }

    fun clearAll() {
        index().keys.forEach { files.delete(name(it)) }
        files.delete(INDEX)
    }

    companion object {
        const val MAX_ENTRIES = 150
        const val MAX_SESSIONS = 30
        const val MAX_BYTES = 1_500_000
        private const val INDEX = "transcripts.json"
    }
}
