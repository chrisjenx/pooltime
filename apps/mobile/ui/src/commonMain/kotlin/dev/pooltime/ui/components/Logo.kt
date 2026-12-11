package dev.pooltime.ui.components

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** The pooltime mark: a ring (the pool) holding two waves. Drawn, so it scales and themes. */
@Composable
fun PoolMark(size: Dp = 64.dp, ring: Color, wave: Color, modifier: Modifier = Modifier) {
    Canvas(modifier.size(size)) {
        val w = this.size.width
        val stroke = w * 0.085f
        drawCircle(ring, radius = w / 2 - stroke / 2, style = Stroke(stroke))
        fun waveAt(y: Float, amp: Float) = Path().apply {
            val left = w * 0.24f
            val right = w * 0.76f
            val seg = (right - left) / 4
            moveTo(left, y)
            for (i in 0 until 4) {
                val x0 = left + seg * i
                val dir = if (i % 2 == 0) -1 else 1
                quadraticTo(x0 + seg / 2, y + amp * dir, x0 + seg, y)
            }
        }
        drawPath(waveAt(w * 0.44f, w * 0.09f), wave, style = Stroke(stroke * 0.85f, cap = StrokeCap.Round))
        drawPath(waveAt(w * 0.62f, w * 0.09f), wave.copy(alpha = 0.55f), style = Stroke(stroke * 0.85f, cap = StrokeCap.Round))
        drawCircle(wave, radius = stroke * 0.45f, center = Offset(w * 0.66f, w * 0.27f))
    }
}
