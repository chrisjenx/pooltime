package dev.pooltime.ui.components

import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.DragInteraction
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.material3.VerticalDragHandle
import androidx.compose.material3.adaptive.ExperimentalMaterial3AdaptiveApi
import androidx.compose.material3.adaptive.currentWindowAdaptiveInfo
import androidx.compose.material3.adaptive.layout.PaneExpansionState
import androidx.compose.material3.adaptive.layout.ThreePaneScaffoldScope
import androidx.compose.material3.adaptive.layout.calculatePaneScaffoldDirective
import androidx.compose.material3.adaptive.layout.rememberPaneExpansionState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.layout.positionInParent
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import dev.pooltime.core.repo.PaneSplit
import dev.pooltime.core.repo.PaneWidthStore
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.koin.compose.koinInject

/** The minimum touch target of the handle between the list and the detail pane. */
val PaneHandleTouchTarget = 48.dp

const val PANE_HANDLE_TAG = "paneHandle"

/** What a list-detail scene needs for a draggable split: its state and the handle between the panes. */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
class ResizableSplit(
    val state: PaneExpansionState,
    val handle: @Composable ThreePaneScaffoldScope.(PaneExpansionState) -> Unit,
)

/**
 * A list-detail split the user can drag: the list stays between [PaneSplit]'s limits while dragging,
 * a double tap on the handle goes back to the default, and where it was left is saved per window
 * size and posture ([PaneSplit.bucket]), so an unfolded foldable and a tablet each keep their own.
 * The handle only shows while two panes are side by side (the scaffold places it then).
 */
@OptIn(ExperimentalMaterial3AdaptiveApi::class)
@Composable
fun rememberResizableSplit(store: PaneWidthStore = koinInject()): ResizableSplit {
    val density = LocalDensity.current
    val info = currentWindowAdaptiveInfo()
    val window = LocalWindowInfo.current.containerSize
    val bucket = with(density) {
        PaneSplit.bucket(window.width.toDp().value, window.height.toDp().value, info.windowPosture.isTabletop)
    }
    val gapDp = calculatePaneScaffoldDirective(info).horizontalPartitionSpacerSize.value

    // The handle's centre and the scaffold's width as last placed (px): what a drag starts from.
    val split = remember { SplitTracker() }
    val state = rememberPaneExpansionState(
        consumeDragDelta = { delta -> split.consume(delta, density.density, gapDp) },
    )
    val currentBucket by rememberUpdatedState(bucket)

    // A saved width for this size and posture, else the default split.
    LaunchedEffect(state, bucket) {
        val saved = store.get(bucket)
        split.saved = saved != null
        if (saved != null) state.setFirstPaneWidth(with(density) { saved.dp.roundToPx() }) else state.clear()
    }

    val handle: @Composable ThreePaneScaffoldScope.(PaneExpansionState) -> Unit = { s ->
        val interactions = remember { MutableInteractionSource() }
        val scope = rememberCoroutineScope()
        var saving by remember { mutableStateOf<Job?>(null) }
        fun reset() {
            saving?.cancel()
            split.saved = false
            store.clear(currentBucket)
            s.clear()
        }
        LaunchedEffect(interactions) {
            interactions.interactions.collect { i ->
                when (i) {
                    is DragInteraction.Start -> {
                        saving?.cancel()
                        split.dragging = true
                    }
                    is DragInteraction.Stop, is DragInteraction.Cancel -> {
                        split.dragging = false
                        // After a fling settles: save where the handle ended up.
                        saving = scope.launch {
                            delay(400)
                            split.listWidthDp(density.density, gapDp)?.let {
                                store.set(currentBucket, it)
                                split.saved = true
                            }
                        }
                    }
                }
            }
        }
        VerticalDragHandle(
            modifier = Modifier
                .paneExpansionDraggable(s, PaneHandleTouchTarget, interactions)
                .pointerInput(s) { detectTapGestures(onDoubleTap = { reset() }) }
                .semantics {
                    customActions = listOf(CustomAccessibilityAction("Reset pane widths") { reset(); true })
                }
                .onPlaced { c ->
                    val parent = c.parentLayoutCoordinates ?: return@onPlaced
                    split.centerPx = c.positionInParent().x + c.size.width / 2f
                    split.totalPx = parent.size.width.toFloat()
                    // A saved width the window no longer has room for (or a resized window) is
                    // brought back within the limits.
                    if (!split.dragging && split.saved) {
                        val list = split.listWidthDp(density.density, gapDp) ?: return@onPlaced
                        val clamped = PaneSplit.clampListWidth(list, split.totalPx / density.density, gapDp)
                        if (kotlin.math.abs(clamped - list) > 1f) s.setFirstPaneWidth((clamped * density.density).toInt())
                    }
                }
                .testTag(PANE_HANDLE_TAG),
            interactionSource = interactions,
        )
    }
    return remember(state, handle) { ResizableSplit(state, handle) }
}

/** Where the handle is, so a drag can be held to [PaneSplit]'s limits. Pixels. */
internal class SplitTracker {
    var centerPx by mutableFloatStateOf(Float.NaN)
    var totalPx by mutableFloatStateOf(Float.NaN)
    var dragging = false
    var saved = false

    fun listWidthDp(density: Float, gapDp: Float): Float? =
        if (centerPx.isNaN()) null else centerPx / density - gapDp / 2

    /** The part of [delta] the split may move by; the handle's centre moves with it. */
    fun consume(delta: Float, density: Float, gapDp: Float): Float {
        if (centerPx.isNaN() || totalPx.isNaN()) return delta
        val list = centerPx / density - gapDp / 2
        val clamped = PaneSplit.clampListWidth(list + delta / density, totalPx / density, gapDp)
        val next = (clamped + gapDp / 2) * density
        val allowed = next - centerPx
        centerPx = next
        return allowed
    }
}
