package dev.pooltime.ui.components

import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Snackbar
import androidx.compose.material3.SnackbarData
import androidx.compose.material3.SnackbarDefaults
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarVisuals
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.ButtonDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.unit.toSize
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInWindow
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.pooltime.core.notify.NewsAlert
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.SessionNews
import dev.pooltime.core.repo.NewsReader
import dev.pooltime.core.sessions.NewsLine
import dev.pooltime.core.sessions.age
import dev.pooltime.core.util.nowMs
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.delay

/** Test tags: a row's news, and the strip on its session's own screen. */
const val NEWS_TEXT = "news-text"
const val NEWS_STRIP = "news-strip"

private val FADE = 32.dp

/** What [scroll] scrolls fades out into [ground], the colour behind it, where there is more to scroll to. Before the scrolling. */
fun Modifier.fadesOut(scroll: ScrollState, ground: Color): Modifier = drawWithContent {
    drawContent()
    val from = size.height - minOf(FADE.toPx(), size.height / 2)
    if (scroll.canScrollForward) drawRect(Brush.verticalGradient(listOf(Color.Transparent, ground), startY = from, endY = size.height), Offset(0f, from))
}

/** Who is told what news is on screen; null where nobody reads (previews). */
val LocalNewsReader = staticCompositionLocalOf<NewsReader?> { null }

/** Tells [reader] of every touch under this, without taking any. */
fun Modifier.readsNews(reader: NewsReader): Modifier = pointerInput(reader) {
    awaitEachGesture {
        awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
        reader.touched()
    }
}

/** While [whole], all of the news [session] told at [at] is on screen here. */
@Composable
fun NewsOnScreen(session: String, at: Long, whole: Boolean) {
    val reader = LocalNewsReader.current ?: return
    val place = remember { Any() }
    DisposableEffect(reader, session, at, whole) {
        if (whole) reader.shows(place, session, at)
        onDispose { reader.hides(place) }
    }
}

/**
 * The news on a session's row. Unseen it is bright, after a grey lead, on up to two lines; seen, grey on
 * one. It counts as on screen only whole: neither cut nor scrolled partly away, and above [clear], the
 * end (in the window) of the part of the list that nothing floats over.
 */
@Composable
fun NewsText(s: FleetSession, line: NewsLine, clear: () -> Float, modifier: Modifier = Modifier) {
    val scheme = MaterialTheme.colorScheme
    var cut by remember(line) { mutableStateOf(true) }
    var inView by remember { mutableStateOf(false) }
    Text(
        buildAnnotatedString {
            withStyle(SpanStyle(color = scheme.onSurfaceVariant)) { append(line.lead) }
            append(line.text)
        },
        modifier.testTag(NEWS_TEXT).onGloballyPositioned {
            val r = it.boundsInWindow()
            // Less a pixel for rounding.
            inView = r.height >= it.size.height - 1 && r.width >= it.size.width - 1 && r.bottom <= clear()
        },
        style = MaterialTheme.typography.bodyMedium,
        color = if (line.unseen) scheme.onSurface else scheme.onSurfaceVariant,
        maxLines = if (line.unseen) 2 else 1,
        overflow = TextOverflow.Ellipsis,
        onTextLayout = { cut = it.hasVisualOverflow },
    )
    val news = s.news
    if (line.unseen && news != null) NewsOnScreen(s.sessionId, news.at, whole = inView && !cut)
}

/**
 * News of the session on screen, under its bar: all of it, and how long ago it was told. Long news
 * scrolls, and soon where a permission prompt ([overPrompt]) needs the room: that one waits, and must not cover it.
 * It counts as on screen only above [clear], the end (in the window) of what no panel covers, and with nothing over it.
 */
@Composable
fun NewsStrip(session: String, news: SessionNews, modifier: Modifier = Modifier, overPrompt: Boolean = false, clear: Float = Float.POSITIVE_INFINITY) {
    val style = MaterialTheme.typography.bodyMedium
    val most = if (overPrompt) windowShare(0.06f, max = Dp.Infinity, min = with(LocalDensity.current) { style.lineHeight.toDp() }) else windowShare(0.3f, max = Dp.Infinity)
    var now by remember { mutableStateOf(nowMs()) }
    LaunchedEffect(news.at) {
        while (true) {
            now = nowMs()
            delay(15_000)
        }
    }
    val scroll = rememberScrollState()
    var at by remember { mutableStateOf(Rect.Zero) }
    // It may be scrolled partly away. Less a pixel for rounding.
    var uncut by remember { mutableStateOf(false) }
    val guard = LocalPromptGuard.current
    Column(modifier.fillMaxWidth().testTag(NEWS_STRIP).onGloballyPositioned {
        at = Rect(it.positionInWindow(), it.size.toSize())
        uncut = it.boundsInWindow().height >= it.size.height - 1
    }) {
        Row(Modifier.padding(horizontal = Spacing.edge, vertical = if (overPrompt) Spacing.s else Spacing.m)) {
            Box(Modifier.weight(1f).alignByBaseline().fadesOut(scroll, MaterialTheme.colorScheme.background).heightIn(max = most).verticalScroll(scroll)) {
                Text(news.text, style = style, color = MaterialTheme.colorScheme.onSurface)
            }
            Text(
                age(now, news.at / 1000),
                Modifier.alignByBaseline().padding(start = Spacing.m),
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
        }
        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
    }
    NewsOnScreen(session, news.at, whole = scroll.value >= scroll.maxValue && uncut && !at.isEmpty && at.bottom <= clear && !guard.covers(at))
}

/** The banner of another session's news. */
class NewsVisuals(val news: NewsAlert) : SnackbarVisuals {
    override val message get() = "${news.name}: ${news.text}"
    override val actionLabel get() = "Open"
    override val withDismissAction get() = true
    override val duration get() = SnackbarDuration.Short
}

/** The banner of another session that has just started waiting. */
class CueVisuals(override val message: String) : SnackbarVisuals {
    override val actionLabel get() = "Open"
    override val withDismissAction get() = true
    override val duration get() = SnackbarDuration.Short
}

/** A banner over the screen: as every snackbar, but for news the session's name over what it told. */
@Composable
fun Cue(data: SnackbarData) {
    val news = (data.visuals as? NewsVisuals)?.news ?: return Snackbar(data)
    Snackbar(
        Modifier.padding(Spacing.m),
        // Large text needs the width.
        actionOnNewLine = LocalDensity.current.fontScale > 1.3f,
        action = {
            TextButton(data::performAction, colors = ButtonDefaults.textButtonColors(contentColor = SnackbarDefaults.actionColor)) { Text("Open") }
        },
        dismissAction = {
            IconButton(data::dismiss) { Icon(Icons.Default.Close, "Dismiss", tint = SnackbarDefaults.dismissActionContentColor) }
        },
    ) {
        Column {
            Text(news.name, fontWeight = FontWeight.Bold, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(news.text, maxLines = 4, overflow = TextOverflow.Ellipsis)
        }
    }
}
