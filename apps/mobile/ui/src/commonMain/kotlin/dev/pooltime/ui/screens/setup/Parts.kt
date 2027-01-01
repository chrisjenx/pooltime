package dev.pooltime.ui.screens.setup

import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.pooltime.core.util.webLink
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.LinkedText
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlin.math.ceil

/** A button whose meaning just changed, or whose page did, takes no tap for so long. */
internal const val TOO_SOON_MS = 1_500L

/** How far what scrolls was on the screen: a yes to it needs all down to [end]. */
@Stable
internal class Reading(val scroll: ScrollState) {
    /** Where what has to be read ends, from the top of what scrolls. */
    private var end by mutableIntStateOf(0)
    private var room by mutableIntStateOf(0)

    /** All of it is, or was on the way there, as it can only be scrolled through from its top. */
    private val all: Boolean get() = end > 0 && room > 0 && scroll.value + room >= end

    private var content: LayoutCoordinates? = null

    /** On the column that scrolls. */
    val whole: Modifier = Modifier.onGloballyPositioned { content = it }

    /** On the last thing in it that has to be read. */
    val last: Modifier = Modifier.onGloballyPositioned { at -> content?.takeIf { it.isAttached }?.let { end = ceil(it.localBoundingBoxOf(at, clipBounds = false).bottom).toInt() } }

    val window: Modifier = Modifier.onSizeChanged { room = it.height }

    suspend fun untilRead() {
        snapshotFlow { all }.first { it }
    }

    /** One screen on, and less where that is the end of it: nothing is jumped over. */
    suspend fun on(overlap: Int) {
        scroll.animateScrollTo((scroll.value + (room - overlap).coerceAtLeast(room / 2)).coerceAtMost((end - room).coerceAtLeast(0)))
    }
}

/** From the top whenever [of] is another: what was scrolled past before says nothing of it. */
@Composable
internal fun rememberReading(vararg of: Any?): Reading = remember(*of) { Reading(ScrollState(0)) }

/** False for [TOO_SOON_MS] after [of] changed. */
@Composable
internal fun settled(vararg of: Any?): Boolean {
    var is_ by remember(*of) { mutableStateOf(false) }
    LaunchedEffect(*of) {
        delay(TOO_SOON_MS)
        is_ = true
    }
    return is_
}

/** What scrolls over the answers, no wider than reads well. */
@Composable
internal fun Page(reading: Reading, modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) =
    Box(modifier.fillMaxSize().then(reading.window), contentAlignment = Alignment.TopCenter) {
        Column(Modifier.widthIn(max = WIDEST).fillMaxSize().verticalScroll(reading.scroll).then(reading.whole).padding(horizontal = Spacing.edge), content = content)
    }

/** The answers at the bottom, which stay. */
@Composable
internal fun Answers(content: @Composable ColumnScope.() -> Unit) = Surface(color = MaterialTheme.colorScheme.surfaceContainerLowest) {
    Column(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom)), horizontalAlignment = Alignment.CenterHorizontally) {
        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
        Column(Modifier.widthIn(max = WIDEST).fillMaxWidth().padding(horizontal = Spacing.edge, vertical = Spacing.m), content = content)
    }
}

private val WIDEST = 640.dp

/** Something to heed, in the server's words, and the one thing to do about it. */
@Composable
internal fun Heed(says: String, todo: String?, modifier: Modifier = Modifier) {
    val color = LocalStatusColors.current.needsInput
    val uri = LocalUriHandler.current
    val links = remember(uri) { LinkHandler { t -> webLink(t)?.let { runCatching { uri.openUri(it) } } } }
    Column(modifier.fillMaxWidth().background(color.copy(alpha = 0.12f), MaterialTheme.shapes.medium).padding(Spacing.m)) {
        Text(says, style = MaterialTheme.typography.bodyMedium)
        if (todo != null) androidx.compose.foundation.text.selection.SelectionContainer {
            LinkedText(todo, links, Modifier.padding(top = Spacing.s), style = MaterialTheme.typography.bodyMedium.copy(fontWeight = FontWeight.SemiBold))
        }
    }
}

internal fun sentence(text: String): String = text.replaceFirstChar { it.uppercase() }
