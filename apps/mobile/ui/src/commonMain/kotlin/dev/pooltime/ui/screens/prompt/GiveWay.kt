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
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.semantics.ScrollAxisRange
import androidx.compose.ui.semantics.scrollBy
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.verticalScrollAxisRange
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
 * stays while the call has [least] under it. A finger that pulls past the start of the call brings them
 * back, and a swipe up takes them away again before the call moves; for another [id] they start over.
 */
@Composable
internal fun GiveWay(id: Any?, least: Dp, modifier: Modifier = Modifier, bars: @Composable () -> Unit, head: @Composable () -> Unit, call: @Composable () -> Unit) {
    val at = remember { Bars() }
    // How much of the bars shows, once moved. What comes on top of them later doesn't push the call away.
    var moved by remember(id) { mutableStateOf<Float?>(null) }
    /** Shows [by] more of them, or less. How much that was. */
    fun move(by: Float): Float {
        val from = (moved ?: at.fit.toFloat()).coerceIn(at.fit.toFloat(), at.height.toFloat())
        val to = (from + by).coerceIn(at.fit.toFloat(), at.height.toFloat())
        if (to != from) moved = to
        return to - from
    }
    val hand = remember(id) {
        object : NestedScrollConnection {
            override fun onPreScroll(available: Offset, source: NestedScrollSource) = if (available.y < 0) Offset(0f, move(available.y)) else Offset.Zero

            // Not by a fling to the start: that is on the way to read it.
            override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource) =
                if (available.y > 0 && source == NestedScrollSource.UserInput) Offset(0f, move(available.y)) else Offset.Zero
        }
    }
    // For a screen reader: what slid away is a scroll up.
    val reach = Modifier.semantics {
        verticalScrollAxisRange = ScrollAxisRange({ at.height - (moved ?: at.fit.toFloat()).coerceIn(at.fit.toFloat(), at.height.toFloat()) }, { (at.height - at.fit).toFloat() })
        scrollBy { _, y -> move(-y) != 0f }
    }
    // A finger on the bars themselves moves them too, by way of [hand].
    val touch = rememberScrollableState { 0f }
    Layout(contents = listOf({ Column { bars() } }, { Column { head() } }, call), modifier.fillMaxSize().clipToBounds().then(reach).nestedScroll(hand).scrollable(touch, Orientation.Vertical)) { (over, line, under), c ->
        val wide = Constraints(maxWidth = c.maxWidth)
        val top = (over + line).map { it.measure(wide) }
        val keeps = top.last().height.takeIf { c.maxHeight - it >= least.roundToPx() } ?: 0
        at.height = top.sumOf { it.height }
        at.fit = (c.maxHeight - (least * fontScale).roundToPx()).coerceAtLeast(keeps).coerceAtMost(at.height)
        val shown = (moved?.roundToInt() ?: at.fit).coerceIn(at.fit, at.height)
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
