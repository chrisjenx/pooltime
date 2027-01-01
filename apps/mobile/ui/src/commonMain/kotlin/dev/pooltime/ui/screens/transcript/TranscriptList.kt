package dev.pooltime.ui.screens.transcript

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.interaction.collectIsDraggedAsState
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.proto.SessionNews
import dev.pooltime.core.repo.saysNews
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.OlderCheck
import dev.pooltime.core.transcript.PREFETCH_ROWS
import dev.pooltime.core.transcript.wantsOlder
import androidx.compose.material3.Surface
import androidx.compose.material3.TextButton
import androidx.compose.runtime.derivedStateOf
import dev.pooltime.core.transcript.Row
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.ToolKind
import dev.pooltime.core.util.debugLog
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.LocalParsedMarkdown
import dev.pooltime.ui.platform.reduceMotion
import dev.pooltime.ui.theme.LocalStatusColors
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.launch

/**
 * The conversation, oldest at the top. It sticks to the newest message while the user is at the
 * bottom; scrolled up, new messages only raise a "new" pill. Near the top, older pages load (see
 * [wantsOlder]): asked for from where the reader is, as a state, and looked at again after each page,
 * so resting at the top keeps loading. Older rows go in above the row being read, which stays put:
 * the list keeps its first visible item by key, so the top of the list is always a row (the loading
 * and retry line floats over it), never a fixed header that would become the anchor.
 */
@Composable
fun TranscriptList(
    ui: TranscriptUi,
    onLink: LinkHandler,
    onLoadOlder: () -> Unit,
    onLoadSubagent: (String) -> Unit,
    modifier: Modifier = Modifier,
    onRetryOlder: () -> Unit = onLoadOlder,
    onRetry: () -> Unit = {},
    /** News of the session: [onNewsInView] hears whether what is on screen of the conversation says it. */
    news: SessionNews? = null,
    onNewsInView: (Boolean) -> Unit = {},
) {
    if (!ui.loaded) {
        // Never a spinner for ever: a first page that failed or is late says why, with Retry.
        val error = ui.loadError
        KeptMessages(ui.items, onLink, modifier) {
            if (error != null) CenteredMessage("Couldn't load the conversation", error, "Retry", onRetry)
            else CenteredMessage("Loading the conversation…", null, loading = true)
        }
        return
    }
    if (ui.items.isEmpty()) {
        Box(modifier) { CenteredMessage("Nothing here yet", "Messages appear as the session writes them.") }
        return
    }
    val list = rememberLazyListState(initialFirstVisibleItemIndex = endIndex(ui))
    val scope = rememberCoroutineScope()
    // Kept with the list's position: turning the phone or a file opened over the session doesn't take
    // the reader from the row being read. That row is known by its key, as its index moves with what is
    // loaded before it (after the app was killed, only the newest rows).
    var stick by rememberSaveable { mutableStateOf(true) }
    var reading by rememberSaveable { mutableStateOf<String?>(null) }
    var generation by rememberSaveable { mutableIntStateOf(ui.generation) }
    var unread by rememberSaveable { mutableIntStateOf(0) }
    // The newest item seen: only items after it are new (older pages prepend and are not news).
    var lastKey by rememberSaveable { mutableStateOf(ui.items.lastOrNull()?.key) }
    val canOlder by rememberUpdatedState(ui.canLoadOlder)
    val loadingOlder by rememberUpdatedState(ui.loadingOlder)
    val olderFailed by rememberUpdatedState(ui.olderError != null)
    val olderLoads by rememberUpdatedState(ui.olderLoads)
    val end by rememberUpdatedState(endIndex(ui))
    val loadOlder by rememberUpdatedState(onLoadOlder)
    val said by rememberUpdatedState(onNewsInView)
    val rows by rememberUpdatedState(ui.rows)
    LaunchedEffect(list, news) {
        if (news == null) return@LaunchedEffect
        snapshotFlow {
            val on = list.layoutInfo
            if (on.visibleItemsInfo.isEmpty()) return@snapshotFlow null
            // Whole messages only.
            val keys = on.visibleItemsInfo.filter { it.offset >= on.viewportStartOffset && it.offset + it.size <= on.viewportEndOffset }.mapTo(HashSet()) { it.key }
            saysNews(rows.mapNotNull { r -> ((r as? Row.One)?.item as? Item.AssistantText)?.text?.takeIf { r.key in keys } }, news.text)
        }.distinctUntilChanged().collect { if (it != null) said(it) }
    }
    val subagents = remember { Subagents(onLoadSubagent) }
    LaunchedEffect(ui.subagents, ui.items) {
        subagents.items = ui.subagents
        subagents.agentOf = agentResolver(ui)
    }

    // Only the user dragging up unsticks (not our own scrolls); reaching the bottom again sticks.
    val dragged by list.interactionSource.collectIsDraggedAsState()
    LaunchedEffect(list) {
        if (!stick) {
            val at = rowIndex(ui, reading)
            if (at == null) stick = true
            else if (at != list.firstVisibleItemIndex) list.scrollToItem(at, list.firstVisibleItemScrollOffset)
        }
        launch { snapshotFlow { list.layoutInfo.visibleItemsInfo.firstOrNull { it.index == list.firstVisibleItemIndex }?.key as? String }.collect { if (it != null) reading = it } }
        // Before its first layout a list can't scroll either.
        snapshotFlow { list.canScrollForward || list.layoutInfo.totalItemsCount == 0 }.collect { more ->
            if (!more) {
                stick = true
                unread = 0
            }
        }
    }
    LaunchedEffect(dragged) {
        if (dragged && list.canScrollForward) stick = false
    }
    // The keyboard opening shrinks the list: stay on the newest message.
    LaunchedEffect(list) {
        snapshotFlow { list.layoutInfo.viewportSize.height }.distinctUntilChanged().collect {
            if (stick) list.scrollToItem(end)
        }
    }
    // Older pages: wanted while the reader is near the oldest row; looked at again whenever a page
    // request ends, even if nothing on screen moved (a page landing above keeps the reader in place).
    // One request per round: the screen's copy of "loading" lags the request by a frame, so
    // scrolling meanwhile must not ask again; the round ends when the request does.
    var askedIn by remember { mutableIntStateOf(-1) }
    LaunchedEffect(list) {
        snapshotFlow { OlderCheck(wantsOlder(list.firstVisibleItemIndex, canOlder, loadingOlder, olderFailed), olderLoads) }
            .distinctUntilChanged()
            .filter { it.wanted && it.pagesEnded != askedIn }
            .collect {
                askedIn = it.pagesEnded
                loadOlder()
            }
    }
    LaunchedEffect(ui.items.size) {
        val at = ui.items.indexOfLast { it.key == lastKey }
        val added = if (lastKey == null) ui.items.size else if (at < 0) 0 else ui.items.size - 1 - at
        lastKey = ui.items.lastOrNull()?.key
        if (added <= 0) return@LaunchedEffect
        // What was just sent from here is what its owner looks for.
        if ((ui.items.lastOrNull() as? Item.UserText)?.kept?.delivery == Delivery.Sending) stick = true
        if (stick) list.animateScrollToItem(end) else unread += added
    }
    // The server's history replaced the rows (a rewind's reset, a reconnect from scratch): the old
    // position means nothing now, so go to the newest message.
    LaunchedEffect(ui.generation) {
        if (ui.generation == generation) return@LaunchedEffect
        generation = ui.generation
        if (ui.generation <= 1) return@LaunchedEffect
        stick = true
        unread = 0
        lastKey = ui.items.lastOrNull()?.key
        list.scrollToItem(end)
    }
    // The server's copy replaced the device's: stay on the newest message.
    LaunchedEffect(ui.cached) {
        if (!ui.cached && stick) list.scrollToItem(end)
    }
    if (ui.receivedAt > 0) {
        // Measures push-to-frame latency on a device (debug log only).
        SideEffect { debugLog("transcript composed ${nowMs() - ui.receivedAt} ms after the batch arrived") }
    }
    // The first frame with rows (debug log only): with the open-time lines from the repository,
    // where opening a session spends its time.
    LaunchedEffect(Unit) { debugLog("transcript first frame: ${ui.rows.size} rows" + if (ui.cached) " (cached copy)" else "") }
    CompositionLocalProvider(LocalParsedMarkdown provides ui.markdown, LocalTranscriptLive provides ui.live) {
    Box(modifier) {
        LazyColumn(state = list, contentPadding = PaddingValues(horizontal = 16.dp, vertical = 8.dp), modifier = Modifier.fillMaxWidth()) {
            // Only once nothing older is left: a header at the top while pages can still come would
            // be the item the list keeps in place, and the rows being read would jump down.
            if (!ui.canLoadOlder) {
                item(key = "start", contentType = "start") {
                    Box(Modifier.fillMaxWidth().padding(8.dp), contentAlignment = Alignment.Center) {
                        Text("Start of the session", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            }
            items(ui.rows, key = { it.key }, contentType = { r -> if (r is Row.One) r.item::class.simpleName else "group" }) { r ->
                when (r) {
                    is Row.One -> ItemRow(r.item, onLink, subagents)
                    is Row.Group -> ToolGroupRow(r, onLink, subagents)
                }
            }
            if (ui.working) item(key = "working", contentType = "working") { WorkingRow() }
            item(key = "end", contentType = "end") { Box(Modifier.padding(4.dp)) }
        }
        // Loading earlier messages, or why they didn't come, floating at the top while near it.
        val nearTop by remember { derivedStateOf { list.firstVisibleItemIndex < PREFETCH_ROWS } }
        if (nearTop && (ui.loadingOlder || ui.olderError != null)) {
            OlderLine(ui.loadingOlder, ui.olderError, { askedIn = ui.olderLoads; onRetryOlder() }, Modifier.align(Alignment.TopCenter).padding(top = 8.dp))
        }
        if (!stick && unread > 0) {
            SmallFloatingActionButton(
                onClick = {
                    scope.launch { list.animateScrollToItem(end) }
                    unread = 0
                    stick = true
                },
                modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 12.dp),
            ) { Text("  $unread new ↓  ", style = MaterialTheme.typography.labelLarge) }
        }
    }
    }
}

/** "Working…" at the end of the conversation while the session runs a turn; the dots move unless the system asks for less motion. */
@Composable
fun WorkingRow() {
    val still = reduceMotion()
    val color = LocalStatusColors.current.working
    Row(
        Modifier.fillMaxWidth().padding(vertical = 8.dp).semantics(mergeDescendants = true) { contentDescription = "Claude is working" },
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (still) {
            Box(Modifier.size(8.dp).clip(CircleShape).background(color))
        } else {
            val t = rememberInfiniteTransition(label = "working")
            for (i in 0 until 3) {
                val a by t.animateFloat(
                    0.25f, 1f,
                    infiniteRepeatable(tween(600, delayMillis = i * 200), RepeatMode.Reverse),
                    label = "dot$i",
                )
                Box(Modifier.padding(end = 4.dp).size(7.dp).alpha(a).clip(CircleShape).background(color))
            }
        }
        Spacer(Modifier.width(8.dp))
        Text("Working…", style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

/** The list's last item ("end"): after the start line (once shown), the rows and the working row. */
private fun endIndex(ui: TranscriptUi): Int = (if (ui.canLoadOlder) 0 else 1) + ui.rows.size + (if (ui.working) 1 else 0)

/** Where the row with [key] is in the list; null when it isn't there. */
private fun rowIndex(ui: TranscriptUi, key: String?): Int? {
    val first = if (ui.canLoadOlder) 0 else 1
    if (key == "start" && first == 1) return 0
    return ui.rows.indexOfFirst { it.key == key }.takeIf { it >= 0 }?.plus(first)
}

/** "Loading earlier messages…", or that they failed with Retry. */
@Composable
private fun OlderLine(loading: Boolean, error: String?, onRetry: () -> Unit, modifier: Modifier = Modifier) {
    Surface(shape = CircleShape, color = MaterialTheme.colorScheme.surfaceContainerHigh, shadowElevation = 2.dp, modifier = modifier) {
        Row(Modifier.padding(start = 14.dp, end = if (error != null) 4.dp else 14.dp, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            if (loading) {
                CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                Spacer(Modifier.width(8.dp))
                Text("Loading earlier messages…", style = MaterialTheme.typography.labelMedium)
            } else {
                Text("Couldn't load earlier messages", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.error)
                TextButton(onClick = onRetry) { Text("Retry") }
            }
        }
    }
}

/**
 * Which subagent an Agent call ran: its result names it; a call still running gets the newest
 * subagent no finished call claims (subagent files are not linked to calls until they finish).
 */
private fun agentResolver(ui: TranscriptUi): (ToolCall) -> String? {
    val agentCalls = ui.items.mapNotNull { (it as? Item.Tool)?.call?.takeIf { c -> c.kind == ToolKind.Agent } }
    val claimed = agentCalls.mapNotNull { it.result?.agentId }.toSet()
    val unclaimed = ui.subagents.keys.filter { it !in claimed }
    val running = agentCalls.filter { it.running }
    val byRunning = running.zip(unclaimed.takeLast(running.size)).associate { (c, a) -> c.id to a }
    return { call -> call.result?.agentId ?: byRunning[call.id] }
}
