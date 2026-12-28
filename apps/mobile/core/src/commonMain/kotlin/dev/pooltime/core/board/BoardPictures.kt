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

/** Which file, for which question ([stamp]): the same path may hold another picture for a later one. */
data class PictureKey(val machine: String, val session: String, val path: String, val stamp: String)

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

    fun of(key: PictureKey): StateFlow<PictureState> {
        val state = kept.remove(key)
        if (state != null) {
            kept[key] = state
            return state.asStateFlow()
        }
        return MutableStateFlow<PictureState>(PictureState.Loading).also {
            kept[key] = it
            load(key, it)
        }.asStateFlow()
    }

    /** Fetch those that failed again (the connection is back, or someone asked). */
    fun retry(which: (PictureKey) -> Boolean = { true }) {
        for ((k, s) in kept.entries.toList()) if (s.value is PictureState.Failed && which(k)) {
            s.value = PictureState.Loading
            load(k, s)
        }
    }

    private fun load(key: PictureKey, into: MutableStateFlow<PictureState>) {
        // The agent refuses these anyway.
        if (sensitivePath(key.path)) {
            into.value = PictureState.Failed()
            return
        }
        scope.launch {
            into.value = try {
                turns.withPermit { PictureState.Loaded((connection.api() ?: error("not joined")).file(key.machine, key.path, key.session)) }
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
