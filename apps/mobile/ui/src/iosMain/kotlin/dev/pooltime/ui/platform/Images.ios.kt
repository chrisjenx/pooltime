package dev.pooltime.ui.platform

import androidx.compose.runtime.RememberObserver
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.painter.BitmapPainter
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.graphics.toComposeImageBitmap
import androidx.compose.ui.unit.IntSize
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.jetbrains.skia.AnimationDisposalMode
import org.jetbrains.skia.Bitmap
import org.jetbrains.skia.Codec
import org.jetbrains.skia.Data
import org.jetbrains.skia.Image
import org.jetbrains.skia.ImageInfo
import org.jetbrains.skia.SamplingMode
import kotlin.math.roundToInt
import kotlin.math.sqrt
import kotlin.time.TimeSource

/**
 * Skia's codecs: several frames (GIF, animated WebP) animate frame by frame, one decoded ahead of
 * the one shown; one frame is a still image.
 */
internal actual fun decodePainter(bytes: ByteArray, maxPixels: Int): Painter {
    val codec = Codec.makeFromData(Data.makeFromBytes(bytes))
    if (codec.frameCount > 1) return SkiaAnimatedPainter(codec)
    val image = Image.makeFromEncoded(bytes)
    val pixels = image.width.toDouble() * image.height
    if (pixels <= maxPixels) return BitmapPainter(image.toComposeImageBitmap())
    val scale = sqrt(maxPixels / pixels)
    val small = Bitmap().apply {
        allocPixels(ImageInfo.makeN32Premul((image.width * scale).roundToInt().coerceAtLeast(1), (image.height * scale).roundToInt().coerceAtLeast(1)))
    }
    val done = small.peekPixels()?.let { image.scalePixels(it, SamplingMode.MITCHELL, false) } == true
    return BitmapPainter((if (done) Image.makeFromBitmap(small) else image).toComposeImageBitmap())
}

/** Frames of [codec], each for its own duration, looping; decoded while remembered. */
private class SkiaAnimatedPainter(private val codec: Codec) : Painter(), RememberObserver {
    private val info = ImageInfo.makeN32Premul(codec.width, codec.height)
    private val frames = codec.framesInfo
    private val canvas = Bitmap().apply { allocPixels(info) }
    private var shown by mutableStateOf<ImageBitmap?>(null)
    private var scope: CoroutineScope? = null

    /** The frame last decoded into [canvas] (-1: none). */
    private var last = -1

    init {
        shown = decode(0)
    }

    override val intrinsicSize: Size = Size(codec.width.toFloat(), codec.height.toFloat())

    override fun DrawScope.onDraw() {
        val img = shown ?: return
        drawImage(img, dstSize = IntSize(size.width.roundToInt(), size.height.roundToInt()))
    }

    /** Frame [i] composited over what it builds on, as an image of its own. */
    private fun decode(i: Int): ImageBitmap {
        // The previous frame can be built on when the codec needs it (or something before it) and
        // it does not ask to be undone; otherwise the codec decodes what frame [i] needs itself.
        val prior = if (last >= 0 && i == last + 1 && last >= frames[i].requiredFrame &&
            frames[last].disposalMethod != AnimationDisposalMode.RESTORE_PREVIOUS
        ) last else -1
        codec.readPixels(canvas, i, prior)
        last = i
        return Image.makeFromBitmap(canvas).toComposeImageBitmap()
    }

    override fun onRemembered() {
        val s = CoroutineScope(SupervisorJob() + Dispatchers.Main)
        scope = s
        s.launch {
            var i = 0
            while (true) {
                val start = TimeSource.Monotonic.markNow()
                val next = (i + 1) % frames.size
                val img = withContext(Dispatchers.Default) { decode(next) }
                // Browsers treat a GIF's tiny delays (0 or 10 ms) as 100 ms; so does this.
                val duration = frames[i].duration.let { if (it <= 10) 100 else it }.toLong()
                delay((duration - start.elapsedNow().inWholeMilliseconds).coerceAtLeast(0))
                shown = img
                i = next
            }
        }
    }

    override fun onForgotten() {
        scope?.cancel()
        scope = null
    }

    override fun onAbandoned() = onForgotten()
}
