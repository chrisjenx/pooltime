package dev.pooltime.ui.platform

import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.graphics.drawable.Animatable
import android.graphics.drawable.AnimatedImageDrawable
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.Drawable
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.compose.runtime.RememberObserver
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.painter.BitmapPainter
import androidx.compose.ui.graphics.painter.Painter
import java.nio.ByteBuffer
import kotlin.math.ceil
import kotlin.math.roundToInt
import kotlin.math.sqrt

/** Above this many pixels an image is decoded smaller (a canvas refuses bitmaps past ~100 MB). */
private const val MAX_PIXELS = 16_000_000

/**
 * Android 9+: `ImageDecoder`, which animates GIFs and animated WebPs (and HEIF sequences) as an
 * [AnimatedImageDrawable]; earlier, `BitmapFactory`'s first frame.
 */
internal actual fun decodePainter(bytes: ByteArray): Painter {
    if (Build.VERSION.SDK_INT < 28) {
        val opts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts)
        val sample = sampleFor(opts.outWidth.toLong() * opts.outHeight)
        val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
            ?: error("not an image")
        return BitmapPainter(bmp.asImageBitmap())
    }
    val drawable = ImageDecoder.decodeDrawable(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) { decoder, info, _ ->
        decoder.setTargetSampleSize(sampleFor(info.size.width.toLong() * info.size.height))
    }
    return when (drawable) {
        is AnimatedImageDrawable -> AnimatedDrawablePainter(drawable)
        is BitmapDrawable -> BitmapPainter(drawable.bitmap.asImageBitmap())
        else -> AnimatedDrawablePainter(drawable)
    }
}

private fun sampleFor(pixels: Long): Int = if (pixels <= MAX_PIXELS) 1 else ceil(sqrt(pixels.toDouble() / MAX_PIXELS)).toInt()

/**
 * A drawable drawn by Compose, redrawn when it invalidates itself (each frame of an animation),
 * and running only while remembered.
 */
private class AnimatedDrawablePainter(private val drawable: Drawable) : Painter(), RememberObserver {
    private var frames by mutableIntStateOf(0)
    private val main = Handler(Looper.getMainLooper())
    private val callback = object : Drawable.Callback {
        override fun invalidateDrawable(who: Drawable) {
            frames++
        }

        override fun scheduleDrawable(who: Drawable, what: Runnable, `when`: Long) {
            main.postAtTime(what, `when`)
        }

        override fun unscheduleDrawable(who: Drawable, what: Runnable) {
            main.removeCallbacks(what)
        }
    }

    override val intrinsicSize: Size
        get() = if (drawable.intrinsicWidth > 0 && drawable.intrinsicHeight > 0) {
            Size(drawable.intrinsicWidth.toFloat(), drawable.intrinsicHeight.toFloat())
        } else {
            Size.Unspecified
        }

    override fun DrawScope.onDraw() {
        // Read so a new frame redraws.
        frames
        drawIntoCanvas { canvas ->
            drawable.setBounds(0, 0, size.width.roundToInt(), size.height.roundToInt())
            canvas.save()
            drawable.draw(canvas.nativeCanvas)
            canvas.restore()
        }
    }

    override fun onRemembered() {
        drawable.callback = callback
        drawable.setVisible(true, true)
        (drawable as? Animatable)?.start()
    }

    override fun onForgotten() {
        (drawable as? Animatable)?.stop()
        drawable.setVisible(false, false)
        drawable.callback = null
        main.removeCallbacksAndMessages(null)
    }

    override fun onAbandoned() = onForgotten()
}
