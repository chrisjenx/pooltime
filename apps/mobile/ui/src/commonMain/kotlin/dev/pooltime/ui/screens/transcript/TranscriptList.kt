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
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.Row
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.ToolKind
import dev.pooltime.core.util.debugLog
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.vm.TranscriptUi
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.LinkHandler
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.launch

/**
 * The conversation, oldest at the top. It sticks to the newest message while the user is at the
 * bottom; scrolled up, new messages only raise a "new" pill. Reaching the top loads older pages.
 */
@Composable
fun TranscriptList(
    ui: TranscriptUi,
    onLink: LinkHandler,
    onLoadOlder: () -> Unit,
    onLoadSubagent: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    if (!ui.loaded) {
        Box(modifier) { CenteredMessage("Loading the conversation…", null, loading = true) }
        return
    }
    if (ui.items.isEmpty()) {
        Box(modifier) { CenteredMessage("Nothing here yet", "Messages appear as the session writes them.") }
        return
    }
    val list = rememberLazyListState(initialFirstVisibleItemIndex = ui.rows.size + 1)
    val scope = rememberCoroutineScope()
    var stick by remember { mutableStateOf(true) }
    var unread by remember { mutableIntStateOf(0) }
    // The newest item seen: only items after it are new (older pages prepend and are not news).
    var lastKey by remember { mutableStateOf(ui.items.lastOrNull()?.key) }
    val canOlder by rememberUpdatedState(ui.canLoadOlder)
    val count by rememberUpdatedState(ui.rows.size)
    val loadOlder by rememberUpdatedState(onLoadOlder)
    val subagents = remember { Subagents(onLoadSubagent) }
    LaunchedEffect(ui.subagents, ui.items) {
        subagents.items = ui.subagents
        subagents.agentOf = agentResolver(ui)
    }

    // Only the user dragging up unsticks (not our own scrolls); reaching the bottom again sticks.
    val dragged by list.interactionSource.collectIsDraggedAsState()
    LaunchedEffect(list) {
        snapshotFlow { list.canScrollForward }.collect { more ->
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
            if (stick) list.scrollToItem(count + 1)
        }
    }
    LaunchedEffect(list) {
        snapshotFlow { list.firstVisibleItemIndex }.distinctUntilChanged().filter { it == 0 }.collect { if (canOlder) loadOlder() }
    }
    LaunchedEffect(ui.items.size) {
        val at = ui.items.indexOfLast { it.key == lastKey }
        val added = if (lastKey == null) ui.items.size else if (at < 0) 0 else ui.items.size - 1 - at
        lastKey = ui.items.lastOrNull()?.key
        if (added <= 0) return@LaunchedEffect
        if (stick) list.animateScrollToItem(ui.rows.size + 1) else unread += added
    }
    if (ui.receivedAt > 0) {
        // Measures push-to-frame latency on a device (debug log only).
        SideEffect { debugLog("transcript composed ${nowMs() - ui.receivedAt} ms after the batch arrived") }
    }
    Box(modifier) {
        LazyColumn(state = list, contentPadding = PaddingValues(horizontal = 16.dp, vertical = 8.dp), modifier = Modifier.fillMaxWidth()) {
            item(key = "older", contentType = "older") {
                Box(Modifier.fillMaxWidth().padding(8.dp), contentAlignment = Alignment.Center) {
                    when {
                        ui.loadingOlder -> CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                        ui.canLoadOlder -> Text("Scroll up for earlier messages", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        else -> Text("Start of the session", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
            }
            items(ui.rows, key = { it.key }, contentType = { r -> if (r is Row.One) r.item::class.simpleName else "group" }) { r ->
                when (r) {
                    is Row.One -> ItemRow(r.item, onLink, subagents)
                    is Row.Group -> ToolGroupRow(r, onLink, subagents)
                }
            }
            item(key = "end", contentType = "end") { Box(Modifier.padding(4.dp)) }
        }
        if (!stick && unread > 0) {
            SmallFloatingActionButton(
                onClick = {
                    scope.launch { list.animateScrollToItem(ui.rows.size + 1) }
                    unread = 0
                    stick = true
                },
                modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 12.dp),
            ) { Text("  $unread new ↓  ", style = MaterialTheme.typography.labelLarge) }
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
