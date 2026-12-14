package dev.pooltime.ui.components

import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.key
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.geometry.isUnspecified
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.testTag
import me.saket.telephoto.zoomable.DoubleClickToZoomListener
import me.saket.telephoto.zoomable.ZoomSpec
import me.saket.telephoto.zoomable.ZoomableContentLocation
import me.saket.telephoto.zoomable.ZoomableState
import me.saket.telephoto.zoomable.rememberZoomableState
import me.saket.telephoto.zoomable.zoomable
import kotlin.math.max
import kotlin.math.min

/**
 * An image fitted to the space, that pinches to zoom, pans when zoomed (never off-screen) and
 * double-taps between fitted and filling the space (the width of a tall screenshot), at least
 * twice the size. A new [key] (another file) starts fitted again. [onState] sees the zoom (tests).
 */
@Composable
fun ZoomableImage(
    painter: Painter,
    contentDescription: String?,
    key: Any,
    modifier: Modifier = Modifier,
    contentPadding: PaddingValues = PaddingValues(),
    onState: ((ZoomableState) -> Unit)? = null,
) {
    BoxWithConstraints(modifier.testTag(ZOOMABLE_IMAGE)) {
        val fill = fillFactor(painter.intrinsicSize, Size(constraints.maxWidth.toFloat(), constraints.maxHeight.toFloat()))
        key(key) {
            // Room to zoom past filling the space, for a very tall or wide image too (the limit is of
            // the image's own size, or of its fitted size when fitting scales it up).
            val zoom = rememberZoomableState(ZoomSpec(maxZoomFactor = max(MAX_ZOOM, fill * 2f)))
            onState?.invoke(zoom)
            zoom.setContentLocation(ZoomableContentLocation.scaledInsideAndCenterAligned(painter.intrinsicSize))
            zoom.contentPadding = contentPadding
            Image(
                painter,
                contentDescription,
                Modifier.fillMaxSize().zoomable(
                    zoom,
                    onDoubleClick = DoubleClickToZoomListener { s, centroid ->
                        // zoomTo takes the scale of the image's own size; fitted, it is the base scale.
                        if ((s.zoomFraction ?: 0f) > 0.01f) s.resetZoom() else s.zoomTo(s.contentTransformation.scale.scaleX * max(2f, fill), centroid)
                    },
                ),
                alignment = Alignment.Center,
                // Telephoto scales the image up to fit (its content scale); drawn no larger than it is.
                contentScale = ContentScale.Inside,
            )
        }
    }
}

/**
 * How much more than fitted an image of [image] size has to be to fill a [space]: 1 for an image of
 * the same shape, more for a taller or wider one.
 */
fun fillFactor(image: Size, space: Size): Float {
    if (image.isUnspecifiedOrEmpty() || space.width <= 0f || space.height <= 0f) return 1f
    val sx = space.width / image.width
    val sy = space.height / image.height
    return max(sx, sy) / min(sx, sy)
}

private fun Size.isUnspecifiedOrEmpty() = isUnspecified || width <= 0f || height <= 0f

private const val MAX_ZOOM = 5f

/** The zoomable image in the file viewer. */
const val ZOOMABLE_IMAGE = "zoomable-image"
