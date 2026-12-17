package dev.pooltime.ui.screens.transcript

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.pooltime.core.transcript.BackgroundItem
import dev.pooltime.core.transcript.TaskStatus
import dev.pooltime.core.transcript.formatDuration
import dev.pooltime.core.transcript.isoMs
import dev.pooltime.core.transcript.runningCount
import dev.pooltime.core.util.nowMs
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.LinkedText
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.delay

/** Test tag of the [BackgroundBar]. */
const val BACKGROUND_BAR = "background-bar"

/** Test tag of each row in [BackgroundSheetContent]. */
const val BACKGROUND_ITEM = "background-item"

/** "Background · 2 running" ("· 1 done" too once some finished), or null when nothing runs. */
fun backgroundLabel(work: List<BackgroundItem>, live: Boolean): String? {
    val running = runningCount(work)
    if (running == 0 || !live) return null
    val finished = work.size - running
    return "Background · $running running" + if (finished > 0) " · $finished done" else ""
}

/**
 * A slim row by the composer while background work the session started (shells, subagents,
 * monitors, MCP tasks) runs; tapping it opens the list. Nothing shows when none runs, or when the
 * session itself stopped (its work can't be running then).
 */
@Composable
fun BackgroundBar(work: List<BackgroundItem>, live: Boolean, onOpen: () -> Unit) {
    val label = backgroundLabel(work, live) ?: return
    Row(
        Modifier
            .fillMaxWidth()
            .padding(horizontal = Spacing.m)
            .padding(top = Spacing.s)
            .clip(MaterialTheme.shapes.small)
            .background(MaterialTheme.colorScheme.surfaceContainerHighest)
            .clickable(onClickLabel = "Show background work", onClick = onOpen)
            .padding(horizontal = 12.dp, vertical = 7.dp)
            .testTag(BACKGROUND_BAR),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 1.5.dp)
        Spacer(Modifier.width(8.dp))
        Text(label, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
        Text("▸", style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun statusOf(item: BackgroundItem, live: Boolean): Pair<String, Color> {
    val c = LocalStatusColors.current
    return when (item.status) {
        TaskStatus.Running -> if (live) "running" to c.working else "no report" to c.muted
        TaskStatus.Completed -> "done" to c.done
        TaskStatus.Failed -> "failed" to c.failed
        TaskStatus.Killed -> "stopped" to c.muted
    }
}

/** How long [item] ran, or runs so far at [now]; a resumed subagent counts from its first start. */
fun elapsedOf(item: BackgroundItem, now: Long): String? {
    val start = isoMs(item.startedAt) ?: return null
    val end = if (item.status == TaskStatus.Running) now else isoMs(item.endedAt) ?: return null
    return formatDuration(end - start)
}

/**
 * Every piece of background work in the loaded conversation: running first, then the rest newest
 * first. Each row shows its kind, what it is, its state and how long it ran; tapping one shows
 * what it reported (its summary, result and the last output the transcript has).
 */
@Composable
fun BackgroundSheetContent(work: List<BackgroundItem>, live: Boolean, onLink: LinkHandler) {
    val ticking = live && work.any { it.status == TaskStatus.Running }
    val now by produceState(nowMs(), ticking) {
        while (ticking) {
            value = nowMs()
            delay(1_000)
        }
    }
    val sorted = work.sortedBy { if (it.status == TaskStatus.Running) 0 else 1 }
    Column(Modifier.fillMaxWidth().padding(horizontal = Spacing.m).padding(bottom = Spacing.l)) {
        Text("Background work", style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(bottom = 2.dp))
        Text(
            listOfNotNull(
                runningCount(work).takeIf { it > 0 && live }?.let { "$it running" },
                (work.size - runningCount(work)).takeIf { it > 0 }?.let { "$it finished" },
            ).joinToString(" · ").ifEmpty { "Nothing in the loaded conversation" },
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(bottom = Spacing.s),
        )
        LazyColumn(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            items(sorted, key = { it.key }) { BackgroundRow(it, live, now, onLink) }
        }
    }
}

@Composable
private fun BackgroundRow(item: BackgroundItem, live: Boolean, now: Long, onLink: LinkHandler) {
    var open by rememberSaveable(item.key) { mutableStateOf(false) }
    val (word, color) = statusOf(item, live)
    val dim = MaterialTheme.colorScheme.onSurfaceVariant
    Surface(
        onClick = { open = !open },
        shape = MaterialTheme.shapes.small,
        color = MaterialTheme.colorScheme.surfaceContainer,
        modifier = Modifier.fillMaxWidth().animateContentSize().testTag(BACKGROUND_ITEM),
    ) {
        Column(Modifier.padding(horizontal = 12.dp, vertical = 9.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                when {
                    item.status == TaskStatus.Running && live ->
                        CircularProgressIndicator(Modifier.size(12.dp).semantics { contentDescription = "running" }, strokeWidth = 1.5.dp)
                    item.status == TaskStatus.Running -> Box(Modifier.size(9.dp).clip(CircleShape).border(1.5.dp, color, CircleShape))
                    else -> Box(Modifier.size(9.dp).clip(CircleShape).background(color))
                }
                Spacer(Modifier.width(8.dp))
                Icon(iconOf(item.kind), kindWord(item.kind), Modifier.size(14.dp), tint = dim)
                Spacer(Modifier.width(6.dp))
                Column(Modifier.weight(1f)) {
                    Text(item.title, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Text(
                        listOfNotNull(kindWord(item.kind), word, elapsedOf(item, now)).joinToString(" · "),
                        style = MaterialTheme.typography.labelMedium,
                        color = if (item.status == TaskStatus.Failed) color else dim,
                        maxLines = 1,
                    )
                }
            }
            // A finished one says how it went without a tap.
            if (item.status != TaskStatus.Running) {
                item.summary?.takeIf { it.isNotBlank() && !open }?.let {
                    Text(it, style = MaterialTheme.typography.bodySmall, color = dim, maxLines = 2, overflow = TextOverflow.Ellipsis)
                }
            }
            if (open) {
                item.summary?.takeIf { it.isNotBlank() }?.let { LinkedText(it, onLink, style = MaterialTheme.typography.bodyMedium) }
                item.result?.takeIf { it.isNotBlank() }?.let { TaskResult(it, item.call.task?.truncated == true, onLink) }
                item.output?.let { TaskOutputLines(it, onLink) }
                if (item.summary.isNullOrBlank() && item.result.isNullOrBlank() && item.output == null) {
                    Text(if (item.status == TaskStatus.Running) "No report yet." else "Nothing more was reported.", style = MaterialTheme.typography.bodySmall, color = dim)
                }
            }
        }
    }
}
