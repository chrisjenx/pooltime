package dev.pooltime.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.pooltime.core.machines.*
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.ui.components.Pill
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

/** DRAFT for the pictures only. */
var draft = ""
var draftRestart: Map<String, String> = emptyMap()

private data class M(val label: String, val value: String, val used: Float, val high: Boolean)

private fun meters(m: MachineInfo): List<M> = listOfNotNull(
    cpuMeter(m)?.let { M("CPU", it.share, it.used, it.high) },
    memoryMeter(m)?.let { M("Memory", it.share, it.used, it.high) },
    diskView(m)?.let { M("Disk", it.free.substringBefore(" of"), it.used, it.low) },
)

private fun words(m: MachineInfo): List<String> = listOfNotNull(
    "disk low".takeIf { diskView(m)?.low == true },
    "memory low".takeIf { memoryMeter(m)?.high == true },
    "CPU busy".takeIf { cpuMeter(m)?.high == true },
)

@Composable
fun DraftCard(m: MachineInfo, sessions: List<FleetSession>, now: Long, onOpen: () -> Unit) {
    val colors = LocalStatusColors.current
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val big = LocalDensity.current.fontScale > 1.3f
    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.background), modifier = Modifier.fillMaxWidth().clickable(enabled = m.online, onClick = onOpen)) {
        Column(Modifier.padding(horizontal = Spacing.l, vertical = Spacing.m).fillMaxWidth()) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Spacing.s)) {
                Box(Modifier.size(8.dp).clip(CircleShape).background(if (m.online) colors.done else muted))
                Text(m.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                if (!m.online) Text("offline", style = MaterialTheme.typography.labelMedium, color = muted)
                if (!big) words(m).forEach { Pill(it, colors.needsInput) }
                if (m.online && draft != "C") Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = muted, modifier = Modifier.size(20.dp))
            }
            if (big && words(m).isNotEmpty()) FlowRow(horizontalArrangement = Arrangement.spacedBy(Spacing.s), verticalArrangement = Arrangement.spacedBy(Spacing.xs), modifier = Modifier.padding(top = Spacing.xs)) { words(m).forEach { Pill(it, colors.needsInput) } }
            draftRestart[m.name]?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = muted, modifier = Modifier.padding(top = Spacing.xs)) }
            if (!m.online) return@Column
            when (draft) {
                "A" -> meters(m).forEach { MeterRow(it) }
                "B" -> Tiles(meters(m))
                else -> { meters(m).forEach { MeterRow(it) }; Users(m, sessions, 3) ; DiskUses(m, now) }
            }
            if (draft != "C" && words(m).any { it != "disk low" }) usageView(m, sessions)?.let { u -> u.rows.firstOrNull()?.let {
                Text(
                    (if (u.byMemory) "Top memory: " else "Top CPU: ") + it.what + ", " + if (u.byMemory) diskSizeUi(it.memBytes) else coresText(it.cores),
                    style = MaterialTheme.typography.bodySmall, color = muted, maxLines = 2, overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(top = Spacing.s),
                )
            } }
        }
    }
}

private fun diskSizeUi(b: Long) = "${(b / (1L shl 30).toDouble()).let { kotlin.math.round(it * 10) / 10 }.toString().removeSuffix(".0")} GB"

@Composable
private fun Bar(used: Float, color: Color, modifier: Modifier) {
    Box(modifier.height(6.dp).clip(RoundedCornerShape(3.dp)).background(MaterialTheme.colorScheme.surfaceContainerHighest)) {
        Box(Modifier.fillMaxWidth(used).fillMaxHeight().background(color))
    }
}

@Composable
private fun MeterRow(it: M, detail: String? = null) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val warn = LocalStatusColors.current.needsInput
    val color = if (it.high) warn else muted
    val text = if (it.high) warn else MaterialTheme.colorScheme.onSurface
    val style = MaterialTheme.typography.bodyMedium
    if (detail != null && LocalDensity.current.fontScale > 1.3f) {
        Text(it.label, style = style, color = muted, modifier = Modifier.padding(top = Spacing.m))
        Text(detail, style = style, color = text)
        Bar(it.used, color, Modifier.padding(top = Spacing.xs).fillMaxWidth())
    } else if (detail != null || LocalDensity.current.fontScale > 1.3f) {
        Row(Modifier.padding(top = Spacing.s)) {
            Text(it.label, style = style, color = muted, modifier = Modifier.weight(1f))
            Text(detail ?: it.value, style = style, color = text)
        }
        Bar(it.used, color, Modifier.padding(top = Spacing.xs).fillMaxWidth())
    } else {
        val d = LocalDensity.current
        Row(Modifier.padding(top = Spacing.s), verticalAlignment = Alignment.CenterVertically) {
            Text(it.label, style = style, color = muted, modifier = Modifier.width(with(d) { 64.sp.toDp() }))
            Bar(it.used, color, Modifier.weight(1f))
            Text(it.value, style = style, color = text, textAlign = androidx.compose.ui.text.style.TextAlign.End, modifier = Modifier.width(with(d) { 92.sp.toDp() }))
        }
    }
}

@Composable
private fun Tiles(all: List<M>) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val warn = LocalStatusColors.current.needsInput
    Row(Modifier.padding(top = Spacing.s), horizontalArrangement = Arrangement.spacedBy(Spacing.m)) {
        all.forEach {
            Column(Modifier.weight(1f)) {
                Text(it.label, style = MaterialTheme.typography.labelMedium, color = muted, maxLines = 1)
                Text("${kotlin.math.round(it.used * 100).toInt()}%", style = MaterialTheme.typography.titleMedium, color = if (it.high) warn else MaterialTheme.colorScheme.onSurface, maxLines = 1)
                Bar(it.used, if (it.high) warn else muted, Modifier.padding(top = Spacing.xs).fillMaxWidth())
            }
        }
    }
}

@Composable
private fun Users(m: MachineInfo, sessions: List<FleetSession>, max: Int) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val u = usageView(m, sessions) ?: return
    Text(if (u.byMemory) "What uses memory and CPU" else "What uses CPU and memory", style = MaterialTheme.typography.labelMedium, color = muted, modifier = Modifier.padding(top = Spacing.xl))
    u.rows.take(max).forEach { UseRow(it, u.byMemory) }
    if (max > 3) {
        u.small?.let { UseRow(it, u.byMemory, quiet = true) }
        UseRow(u.rest, u.byMemory, quiet = true)
    }
}

@Composable
private fun UseRow(r: UsageRow, byMemory: Boolean, quiet: Boolean = false) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val warn = LocalStatusColors.current.needsInput
    val small = MaterialTheme.typography.bodySmall
    Row(Modifier.padding(top = Spacing.m), horizontalArrangement = Arrangement.spacedBy(Spacing.m)) {
        Column(Modifier.weight(1f)) {
            Text(r.what, style = MaterialTheme.typography.bodyMedium, color = if (quiet) muted else MaterialTheme.colorScheme.onSurface)
            r.place?.let { Text(it, style = small, color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis) }
            r.sessions.take(3).forEach { s ->
                Row(verticalAlignment = Alignment.CenterVertically, modifier = if (r.sessions.size > 1) Modifier.heightIn(min = 36.dp) else Modifier) {
                    Text(s.name, style = small, color = MaterialTheme.colorScheme.primary, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                    Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = MaterialTheme.colorScheme.primary, modifier = Modifier.size(16.dp))
                }
            }
            r.note?.let { Text(it, style = small, color = warn) }
        }
        val cores = coresText(r.cores)
        val mem = if (r.memBytes > 0) diskSizeUi(r.memBytes) else null
        Column(horizontalAlignment = Alignment.End) {
            Text((if (byMemory) mem else cores) ?: "", style = MaterialTheme.typography.bodyMedium, color = if (quiet) muted else MaterialTheme.colorScheme.onSurface)
            (if (byMemory) cores else mem)?.let { Text(it, style = small, color = muted) }
        }
    }
}

@Composable
private fun DiskUses(m: MachineInfo, now: Long) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val disk = diskView(m) ?: return
    if (disk.clears != null || disk.keeps != null) Text("What takes the disk", style = MaterialTheme.typography.labelMedium, color = muted, modifier = Modifier.padding(top = Spacing.l))
    listOf("pooltime clears" to disk.clears, "pooltime keeps" to disk.keeps).forEach { (l, t) ->
        if (t != null) {
            Text(l, style = MaterialTheme.typography.labelMedium, color = if (disk.low && l.endsWith("keeps")) LocalStatusColors.current.needsInput else muted, modifier = Modifier.padding(top = Spacing.m))
            Text(t, style = MaterialTheme.typography.bodyMedium)
        }
    }
    cleanedLine(m.resources.cleaned, now)?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = muted, modifier = Modifier.padding(top = Spacing.m)) }
}

@Composable
fun DraftDetail(m: MachineInfo, sessions: List<FleetSession>, now: Long, onBack: () -> Unit) {
    val warn = LocalStatusColors.current.needsInput
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Spacing.s)) {
        IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Machines") }
        Text(m.name, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold, modifier = Modifier.weight(1f))
        if (LocalDensity.current.fontScale <= 1.3f) words(m).forEach { Pill(it, warn) }
        Spacer(Modifier.width(Spacing.s))
    }
    Column(Modifier.padding(horizontal = Spacing.l)) {
        cpuMeter(m)?.let { MeterRow(M("CPU", it.share, it.used, it.high), "${it.share} · ${it.amount}") }
        memoryMeter(m)?.let { MeterRow(M("Memory", it.share, it.used, it.high), "${it.share} · ${it.amount}") }
        diskView(m)?.let { MeterRow(M("Disk", it.share, it.used, it.low), it.free) }
        Users(m, sessions, 99)
        Spacer(Modifier.height(Spacing.s))
        DiskUses(m, now)
    }
}
