package dev.pooltime.ui.screens.prompt

import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.rememberScrollableState
import androidx.compose.foundation.gestures.scrollable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import kotlin.math.roundToInt

/** Where the bars over a call are, for the gesture that moves them. Written while they are laid out. */
private class Bars {
    var height = 0

    /** So much of them shows until they are moved: all of it where there is room. */
    var fit = 0
}

/**
 * [bars], and a [head] that says whose it is, over a [call] that has to be read: where they leave it
 * less than [least], more for large text, they slide out at the top as far as it needs. The head
 * stays while the call has [least] under it. A pull past the start of the call brings them back, a swipe past its end
 * takes all of them away; for another [id] they start over.
 */
@Composable
internal fun GiveWay(id: Any?, least: Dp, modifier: Modifier = Modifier, bars: @Composable () -> Unit, head: @Composable () -> Unit, call: @Composable () -> Unit) {
    val at = remember { Bars() }
    // How much of the bars shows, once moved. What comes on top of them later doesn't push the call away.
    var moved by remember(id) { mutableStateOf<Float?>(null) }
    val scroll = rememberScrollableState { by ->
        if (at.fit == at.height) return@rememberScrollableState 0f
        val from = (moved ?: at.fit.toFloat()).coerceIn(0f, at.height.toFloat())
        val to = (from + by).coerceIn(0f, at.height.toFloat())
        moved = to
        to - from
    }
    Layout(contents = listOf({ Column { bars() } }, { Column { head() } }, call), modifier.fillMaxSize().clipToBounds().scrollable(scroll, Orientation.Vertical)) { (over, line, under), c ->
        val wide = Constraints(maxWidth = c.maxWidth)
        val top = (over + line).map { it.measure(wide) }
        val keeps = top.last().height.takeIf { c.maxHeight - it >= least.roundToPx() } ?: 0
        at.height = top.sumOf { it.height }
        at.fit = (c.maxHeight - (least * fontScale).roundToPx()).coerceAtLeast(keeps).coerceAtMost(at.height)
        val shown = if (at.fit == at.height) at.height else (moved?.roundToInt() ?: at.fit).coerceIn(0, at.height)
        val room = (c.maxHeight - shown).coerceAtLeast(0)
        val text = under.map { it.measure(Constraints(maxWidth = c.maxWidth, minHeight = room, maxHeight = room)) }
        layout(c.maxWidth, c.maxHeight) {
            var y = shown - at.height
            top.forEach {
                it.place(0, y)
                y += it.height
            }
            text.forEach { it.place(0, shown) }
        }
    }
}
