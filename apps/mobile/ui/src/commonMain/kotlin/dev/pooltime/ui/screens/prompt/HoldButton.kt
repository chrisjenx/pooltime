package dev.pooltime.ui.screens.prompt

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.waitForUpOrCancellation
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.disabled
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import dev.pooltime.ui.platform.rememberScreenReader
import kotlinx.coroutines.delay
import kotlin.time.TimeSource

/** How long Allow is held. */
internal const val HOLD_MS = 500L

/** So long after a screen reader's first step the second one counts. */
internal const val ASKED_MS = 20_000L

internal val ButtonShape = RoundedCornerShape(26.dp)

/**
 * A button that does something only once it was held for [HOLD_MS]: a bar fills it meanwhile. A tap,
 * a finger that slides off, or one that was down before the button was [enabled] does nothing but
 * [onShort]. With a screen reader it takes two steps instead, whether by a double tap or by holding:
 * the first says [spoken] and that a second one allows, within [ASKED_MS].
 */
@Composable
internal fun HoldButton(label: String, spoken: String, enabled: Boolean, danger: Boolean, onHeld: () -> Unit, onShort: () -> Unit, modifier: Modifier = Modifier) {
    val c = MaterialTheme.colorScheme
    var holding by remember { mutableStateOf(false) }
    var filled by remember { mutableFloatStateOf(0f) }
    // By the frames' own time: the bar tells the truth also where animations are turned off.
    LaunchedEffect(holding) {
        filled = 0f
        if (!holding) return@LaunchedEffect
        val start = withFrameNanos { it }
        while (filled < 1f) withFrameNanos { filled = ((it - start) / (HOLD_MS * 1_000_000f)).coerceIn(0f, 1f) }
    }
    val held by rememberUpdatedState(onHeld)
    val short by rememberUpdatedState(onShort)
    // Since when the first of a screen reader's two steps was taken; null: not yet.
    var asked by remember { mutableStateOf<TimeSource.Monotonic.ValueTimeMark?>(null) }
    LaunchedEffect(asked, enabled) {
        if (!enabled) asked = null
        if (asked == null) return@LaunchedEffect
        delay(ASKED_MS)
        asked = null
    }
    val reader = rememberScreenReader()
    fun step() {
        val since = asked
        if (since == null) asked = TimeSource.Monotonic.markNow()
        else if (since.elapsedNow().inWholeMilliseconds >= HOLD_MS) {
            asked = null
            held()
        }
    }
    val fill = if (danger) c.error.copy(alpha = 0.3f) else c.onPrimary.copy(alpha = 0.3f)
    Surface(
        shape = ButtonShape,
        color = if (!enabled) c.surfaceContainerHighest else if (danger) Color.Transparent else c.primary,
        contentColor = if (!enabled) c.onSurfaceVariant else if (danger) c.error else c.onPrimary,
        border = if (enabled && danger) BorderStroke(2.dp, c.error) else null,
        modifier = modifier.heightIn(min = 52.dp)
            // Its own words, not those that flash by while it is held.
            .clearAndSetSemantics {
                role = Role.Button
                contentDescription = if (!enabled) label else "Allow once, $spoken" + if (asked != null) ". Activate again to allow" else ""
                if (asked != null) liveRegion = LiveRegionMode.Assertive
                if (enabled) {
                    onClick(if (asked == null) "hear what it allows" else "allow it once") { step(); true }
                    onLongClick(null) { step(); true }
                } else disabled()
            }
            .pointerInput(enabled) {
                if (!enabled) return@pointerInput
                awaitEachGesture {
                    awaitFirstDown().consume()
                    holding = true
                    try {
                        var up = false
                        val early = withTimeoutOrNull(HOLD_MS) { waitForUpOrCancellation().also { up = true } }
                        if (up || early != null) short() else if (reader()) step() else held()
                    } finally {
                        holding = false
                    }
                }
            },
    ) {
        Box(
            Modifier.drawBehind {
                val w = size.width * filled
                if (w > 0f) drawRect(fill, topLeft = Offset(if (layoutDirection == LayoutDirection.Rtl) size.width - w else 0f, 0f), size = Size(w, size.height))
            }.padding(horizontal = 14.dp, vertical = 10.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(if (holding) "Keep holding…" else label, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center)
        }
    }
}
