package dev.pooltime.ui.platform

import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.graphics.painter.Painter
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * [bytes] as a painter, decoded on a background thread: animated when the platform's decoder reads
 * several frames (GIF and animated WebP on both platforms; APNG where the decoder supports it),
 * still otherwise. An animated painter runs while it is remembered (it starts and stops with
 * the composition). Throws when the bytes are not an image this device can show. One of more than
 * [maxPixels] is decoded smaller (iOS keeps an animated one as it is).
 */
internal expect fun decodePainter(bytes: ByteArray, maxPixels: Int): Painter

/** Above this many pixels an image is decoded smaller (an Android canvas refuses bitmaps past ~100 MB). */
internal const val MAX_PIXELS = 16_000_000

/** [bytes] decoded off the main thread: null while decoding, then the painter or the failure. */
@Composable
fun rememberDecodedImage(bytes: ByteArray, maxPixels: Int = MAX_PIXELS): Result<Painter>? {
    val decoded by produceState<Result<Painter>?>(null, bytes, maxPixels) {
        value = withContext(Dispatchers.Default) { runCatching { decodePainter(bytes, maxPixels) } }
    }
    // Remembered so an animated painter learns when it is shown and when it is gone.
    val painter = decoded?.getOrNull()
    remember(painter) { painter }
    return decoded
}
