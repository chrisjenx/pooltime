package dev.pooltime.ui.screens.board

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowBack
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.layout.layout
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.board.BoardPicture
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.PictureState
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.ZoomableImage
import dev.pooltime.ui.platform.rememberDecodedImage
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.flow.StateFlow

/** Test tags of the strip of small pictures and of the viewer. */
const val PICTURE_STRIP = "board-pictures"
const val PICTURE_VIEWER = "board-viewer"

/** A small picture is decoded at about its size on screen: ten full screenshots would fill the memory. */
private const val SMALL_PIXELS = 600_000

/** Wider by [side] at both ends than the place it is given: what scrolls runs to the edge of the screen. */
private fun Modifier.pastSides(side: Dp): Modifier = layout { m, c ->
    val more = (side * 2).roundToPx()
    val p = m.measure(c.copy(maxWidth = c.maxWidth + more, minWidth = c.minWidth))
    layout(p.width - more, p.height) { p.place(-more / 2, 0) }
}

/** A question's pictures side by side, their tops showing; a tap opens the one tapped. [side]: the margins it runs over. */
@Composable
fun PictureStrip(q: BoardQuestion, picture: (BoardQuestion, BoardPicture) -> StateFlow<PictureState>, onOpen: (Int) -> Unit, modifier: Modifier = Modifier, side: Dp = 0.dp) {
    LazyRow(modifier.pastSides(side).fillMaxWidth().testTag(PICTURE_STRIP), contentPadding = PaddingValues(horizontal = side), horizontalArrangement = Arrangement.spacedBy(Spacing.xs)) {
        itemsIndexed(q.pictures) { i, p ->
            val state by remember(q.id, q.at, p.path) { picture(q, p) }.collectAsStateWithLifecycle()
            Box(
                Modifier.size(width = 77.dp, height = 150.dp).clip(MaterialTheme.shapes.extraSmall)
                    .background(MaterialTheme.colorScheme.surfaceContainerHighest)
                    .border(1.dp, MaterialTheme.colorScheme.outlineVariant, MaterialTheme.shapes.extraSmall)
                    .clickable(onClickLabel = "Open picture ${i + 1}") { onOpen(i) },
            ) {
                when (val s = state) {
                    PictureState.Loading -> CircularProgressIndicator(Modifier.size(20.dp).align(Alignment.Center), strokeWidth = 2.dp)
                    is PictureState.Failed -> SmallText(listOf(p.caption, "Can’t be opened now").filter { it.isNotBlank() }.joinToString("\n"))
                    is PictureState.Loaded -> {
                        val decoded = rememberDecodedImage(s.bytes, SMALL_PIXELS)
                        val painter = decoded?.getOrNull()
                        if (painter != null) {
                            Image(painter, p.caption.ifBlank { "Picture ${i + 1}" }, Modifier.fillMaxSize(), alignment = Alignment.TopCenter, contentScale = ContentScale.Crop)
                        } else if (decoded != null) {
                            SmallText(p.caption.ifBlank { "Can't be shown" })
                        }
                    }
                }
                Text(
                    "${i + 1}",
                    Modifier.align(Alignment.BottomStart).padding(Spacing.xs).background(Color.Black.copy(alpha = 0.62f), CircleShape).padding(horizontal = 6.dp),
                    color = Color.White,
                    style = MaterialTheme.typography.labelSmall,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }
}

@Composable
private fun SmallText(text: String) = Text(
    text,
    Modifier.padding(Spacing.xs),
    style = MaterialTheme.typography.labelSmall,
    color = MaterialTheme.colorScheme.onSurfaceVariant,
    maxLines = 8,
    overflow = TextOverflow.Ellipsis,
)

/**
 * A question's pictures one at a time, at full size: swipe for the next, pinch or double-tap to
 * zoom. [answers] stand under them where the question isn't beside them. [onOpenSession]: null when
 * the session that asks can't be opened.
 */
@Composable
fun PictureViewer(
    q: BoardQuestion,
    start: Int,
    picture: (BoardQuestion, BoardPicture) -> StateFlow<PictureState>,
    onRetry: (BoardQuestion, BoardPicture) -> Unit,
    onPage: (Int) -> Unit,
    onOpenFile: (String) -> Unit,
    onOpenSession: ((String) -> Unit)?,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
    answers: (@Composable () -> Unit)? = null,
) {
    val pager = rememberPagerState(start.coerceIn(0, q.pictures.lastIndex)) { q.pictures.size }
    // Another one tapped in the strip beside it.
    LaunchedEffect(start) { if (pager.currentPage != start) pager.scrollToPage(start.coerceIn(0, q.pictures.lastIndex)) }
    LaunchedEffect(pager) { snapshotFlow { pager.settledPage }.collect(onPage) }
    val shown = q.pictures[pager.currentPage.coerceIn(0, q.pictures.lastIndex)]
    var menu by remember { mutableStateOf(false) }
    Surface(modifier.fillMaxSize().testTag(PICTURE_VIEWER), color = MaterialTheme.colorScheme.background) { Column {
        // Not the app bar: a caption shows whole, on as many lines as it takes.
        Row(
            Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Top)).heightIn(min = 64.dp).padding(horizontal = Spacing.xs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(onClick = onBack) { Icon(Icons.Default.ArrowBack, "Back to the question") }
            Column(Modifier.weight(1f).padding(vertical = Spacing.xs)) {
                val place = "${pager.currentPage + 1} of ${q.pictures.size}"
                Text(if (shown.caption.isBlank()) place else "$place · ${shown.caption}", style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold, maxLines = 4, overflow = TextOverflow.Ellipsis)
                // One that can't be opened names it where it says so.
                val state by remember(q.id, q.at, shown.path) { picture(q, shown) }.collectAsStateWithLifecycle()
                q.from?.name?.takeIf { it.isNotBlank() && state !is PictureState.Failed }?.let {
                    Text("from $it", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
            Box {
                IconButton(onClick = { menu = true }) { Icon(Icons.Default.MoreVert, "More") }
                DropdownMenu(menu, { menu = false }) {
                    DropdownMenuItem(text = { Text("Open the file") }, onClick = {
                        menu = false
                        onOpenFile(shown.path)
                    })
                    q.page?.takeIf { it.isNotBlank() }?.let {
                        DropdownMenuItem(text = { Text("Open the page") }, onClick = {
                            menu = false
                            onOpenFile(it)
                        })
                    }
                }
            }
        }
        HorizontalPager(pager, Modifier.weight(1f).fillMaxWidth(), key = { "$it:${q.pictures[it].path}" }) { i ->
            val p = q.pictures[i]
            val state by remember(q.id, q.at, p.path) { picture(q, p) }.collectAsStateWithLifecycle()
            when (val s = state) {
                PictureState.Loading -> CenteredMessage("Loading…", null, loading = true)
                is PictureState.Failed -> {
                    val from = q.from?.takeIf { it.name.isNotBlank() }
                    val open = if (from != null && onOpenSession != null) ({ onOpenSession(from.session) }) else null
                    val retry = { onRetry(q, p) }
                    CenteredMessage(
                        "This picture can’t be opened now",
                        s.why ?: from?.takeIf { open == null }?.let { "It comes from ${it.name}." },
                        if (open != null) "Open ${from!!.name}" else "Try again", open ?: retry,
                        other = "Try again".takeIf { open != null }, onOther = retry,
                    )
                }
                is PictureState.Loaded -> when (val b = rememberDecodedImage(s.bytes)) {
                    null -> CenteredMessage("Loading…", null, loading = true)
                    else -> b.getOrNull()?.let {
                        ZoomableImage(it, p.caption.ifBlank { "Picture ${i + 1}" }, key = p.path, modifier = Modifier.fillMaxSize().padding(horizontal = Spacing.s))
                    } ?: CenteredMessage("Not an image this device can show", null, "Open the file", onAction = { onOpenFile(p.path) })
                }
            }
        }
        if (shown.said.isNotBlank()) {
            Column(Modifier.fillMaxWidth().heightIn(max = 120.dp).verticalScroll(rememberScrollState()).padding(horizontal = Spacing.edge, vertical = Spacing.xs)) {
                Label("What you said")
                Quote(shown.said, Modifier.padding(top = Spacing.xs))
            }
        }
        if (q.pictures.size in 2..DOTS) {
            Row(Modifier.fillMaxWidth().padding(vertical = Spacing.s), horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally)) {
                repeat(q.pictures.size) { i ->
                    val on = i == pager.currentPage
                    Box(Modifier.size(width = if (on) 16.dp else 6.dp, height = 6.dp).background(if (on) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.outline, CircleShape))
                }
            }
        }
        if (answers != null) answers()
    } }
}

/** More pictures than this have no dots: the title counts them. */
private const val DOTS = 16
