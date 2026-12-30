package dev.pooltime.core.board

import dev.pooltime.core.media.TooLarge
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.transcript.sensitivePath
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit

sealed interface PictureState {
    data object Loading : PictureState
    class Loaded(val bytes: ByteArray) : PictureState
    /** [why] in plain words, when more than "not now" can be said. */
    data class Failed(val why: String? = null) : PictureState
}

/** Which file of which [board], for which question ([stamp]): the same path may hold another picture for a later one. */
data class PictureKey(val board: String, val path: String, val stamp: String)

/** Where a board's session runs now: its pictures are fetched from there. */
data class PictureSource(val machine: String, val session: String)

/**
 * The pictures of boards' questions, fetched from their machine when first shown and kept in memory
 * up to [maxBytes], so the strip, the viewer and a second look share one fetch. One thread, as
 * [BoardAnswers].
 */
class BoardPictures(
    private val connection: ConnectionRepository,
    private val scope: CoroutineScope,
    private val maxBytes: Long = 64L shl 20,
) {
    /** Least recently asked for first. */
    private val kept = LinkedHashMap<PictureKey, MutableStateFlow<PictureState>>()
    private val turns = Semaphore(3)

    fun of(key: PictureKey, from: PictureSource): StateFlow<PictureState> {
        val state = kept.remove(key)
        if (state != null) {
            kept[key] = state
            return state.asStateFlow()
        }
        return MutableStateFlow<PictureState>(PictureState.Loading).also {
            kept[key] = it
            load(key, from, it)
        }.asStateFlow()
    }

    /** Fetch those that failed again (the connection is back, the session moved, or someone asked). */
    fun retry(from: PictureSource, which: (PictureKey) -> Boolean) {
        for ((k, s) in kept.entries.toList()) if (s.value is PictureState.Failed && which(k)) {
            s.value = PictureState.Loading
            load(k, from, s)
        }
    }

    private fun load(key: PictureKey, from: PictureSource, into: MutableStateFlow<PictureState>) {
        // The agent refuses these anyway.
        if (sensitivePath(key.path)) {
            into.value = PictureState.Failed()
            return
        }
        scope.launch {
            into.value = try {
                turns.withPermit { PictureState.Loaded((connection.api() ?: error("not joined")).file(from.machine, key.path, from.session)) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                PictureState.Failed(TooLarge.parse(e.message)?.message)
            }
            trim(key)
        }
    }

    private fun trim(latest: PictureKey) {
        var total = kept.values.sumOf { s -> (s.value as? PictureState.Loaded)?.bytes?.size?.toLong() ?: 0L }
        for ((k, s) in kept.entries.toList()) {
            if (total <= maxBytes) return
            val size = (s.value as? PictureState.Loaded)?.bytes?.size ?: continue
            if (k == latest) continue
            kept.remove(k)
            total -= size
        }
    }

    fun clear() = kept.clear()
}
