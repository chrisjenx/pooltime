package dev.pooltime.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import dev.pooltime.core.machines.Meter
import dev.pooltime.core.machines.RestartView
import dev.pooltime.core.machines.UsageRow
import dev.pooltime.core.machines.byNeed
import dev.pooltime.core.machines.cleanedLine
import dev.pooltime.core.machines.coresText
import dev.pooltime.core.machines.cpuMeter
import dev.pooltime.core.machines.diskMeter
import dev.pooltime.core.machines.diskView
import dev.pooltime.core.machines.memoryMeter
import dev.pooltime.core.machines.memoryText
import dev.pooltime.core.machines.noUsage
import dev.pooltime.core.machines.restartView
import dev.pooltime.core.machines.sentence
import dev.pooltime.core.machines.slowReasonInFull
import dev.pooltime.core.machines.strains
import dev.pooltime.core.machines.topUse
import dev.pooltime.core.machines.usageView
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NotResumed
import dev.pooltime.ui.components.BackPress
import dev.pooltime.ui.components.Pill
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

const val MACHINES_SHEET = "machines-sheet"

/** How large text may get before a line with a value beside it breaks in two. */
private const val LARGE_FONT = 1.3f

/** The sessions of one kind of process that are named at first; a tap names the others. */
private const val NAMED_SESSIONS = 3

/** Each machine's processor, memory and disk, and what its last restart came to; a tap on one shows what uses it. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MachinesSheet(machines: List<MachineInfo>, sessions: List<FleetSession>, now: Long, onOpen: (id: String, name: String) -> Unit, onDismiss: () -> Unit) {
    // As they were when the sheet opened: a card never moves under the finger because a build began.
    val order = remember { byNeed(machines).map { it.name } }
    var shown by remember { mutableStateOf<String?>(null) }
    val listScroll = rememberScrollState()
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        modifier = Modifier.testTag(MACHINES_SHEET),
    ) {
        val machine = machines.find { it.name == shown }
        BackPress(enabled = machine != null) { shown = null }
        Column(
            Modifier.verticalScroll(if (machine == null) listScroll else key(machine.name) { rememberScrollState() })
                .navigationBarsPadding().padding(horizontal = Spacing.m).padding(bottom = Spacing.l),
            verticalArrangement = Arrangement.spacedBy(Spacing.s),
        ) {
            if (machine != null) {
                MachineDetail(machine, sessions, now, onOpen) { shown = null }
            } else {
                Text("Machines", style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(horizontal = Spacing.xs))
                machines.sortedBy { m -> order.indexOf(m.name).let { if (it < 0) order.size else it } }
                    .forEach { m -> MachineCard(m, sessions, now, onOpen) { shown = m.name } }
            }
        }
    }
}

@Composable
private fun largeFont(): Boolean = LocalDensity.current.fontScale > LARGE_FONT

@Composable
private fun MachineCard(m: MachineInfo, sessions: List<FleetSession>, now: Long, onOpen: (id: String, name: String) -> Unit, onDetail: () -> Unit) {
    val colors = LocalStatusColors.current
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val strains = strains(m)
    val tap = if (m.online) Modifier.clickable(onClickLabel = "Show what uses it", role = Role.Button, onClick = onDetail) else Modifier
    Card(
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.background),
        modifier = Modifier.fillMaxWidth().clip(CardDefaults.shape).then(tap),
    ) {
        Column(Modifier.padding(horizontal = Spacing.l, vertical = Spacing.m).fillMaxWidth()) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Spacing.s)) {
                Box(Modifier.size(8.dp).clip(CircleShape).background(if (m.online) colors.done else muted))
                Text(m.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                // Beside the name there is room for two.
                if (strains.size <= 2 && !largeFont()) strains.forEach { Pill(it, colors.needsInput) }
                if (m.online) {
                    Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = muted, modifier = Modifier.size(20.dp))
                } else {
                    Text("offline", style = MaterialTheme.typography.labelMedium, color = muted, maxLines = 1)
                }
            }
            if (strains.size > 2 || largeFont()) Strains(strains, Modifier.padding(top = Spacing.xs))
            restartView(m, now)?.let { Restarted(it) { s -> onOpen(s.sessionId, s.name) } }
            Meters(m)
            remember(m, sessions) { topUse(m, sessions) }?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = muted, maxLines = 2, overflow = TextOverflow.Ellipsis, modifier = Modifier.padding(top = Spacing.s))
            }
        }
    }
}

@Composable
private fun Strains(strains: List<String>, modifier: Modifier) {
    if (strains.isEmpty()) return
    FlowRow(modifier, horizontalArrangement = Arrangement.spacedBy(Spacing.s), verticalArrangement = Arrangement.spacedBy(Spacing.xs)) {
        strains.forEach { Pill(it, LocalStatusColors.current.needsInput) }
    }
}

/** Processor, memory and disk side by side, each as the part in use. */
@Composable
private fun Meters(m: MachineInfo) {
    val meters = listOfNotNull(
        cpuMeter(m)?.let { "CPU" to it },
        memoryMeter(m)?.let { "Memory" to it },
        diskMeter(m)?.let { "Disk" to it },
    )
    if (meters.isEmpty()) return
    Row(Modifier.padding(top = Spacing.s), horizontalArrangement = Arrangement.spacedBy(Spacing.m)) {
        meters.forEach { (label, meter) ->
            Column(Modifier.weight(1f)) {
                Text(label, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
                Text(meter.share, style = MaterialTheme.typography.titleMedium, color = strainColor(meter.high, MaterialTheme.colorScheme.onSurface), maxLines = 1)
                Bar(meter, Modifier.padding(top = Spacing.xs))
            }
        }
    }
}

@Composable
private fun strainColor(high: Boolean, calm: Color): Color = if (high) LocalStatusColors.current.needsInput else calm

/** What is used. The text above says the same. */
@Composable
private fun Bar(meter: Meter, modifier: Modifier) {
    Box(modifier.fillMaxWidth().height(6.dp).clip(RoundedCornerShape(3.dp)).background(MaterialTheme.colorScheme.surfaceContainerHighest)) {
        Box(Modifier.fillMaxWidth(meter.used).fillMaxHeight().background(strainColor(meter.high, MaterialTheme.colorScheme.onSurfaceVariant)))
    }
}

/** One machine: its meters in full, what uses its processor and memory, and what takes its disk. */
@Composable
private fun MachineDetail(m: MachineInfo, sessions: List<FleetSession>, now: Long, onOpen: (id: String, name: String) -> Unit, onBack: () -> Unit) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val strains = strains(m)
    val beside = strains.size <= 2 && !largeFont()
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Spacing.s), modifier = Modifier.padding(end = Spacing.l)) {
        IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "All machines") }
        Text(m.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
        if (beside) strains.forEach { Pill(it, LocalStatusColors.current.needsInput) }
        if (!m.online) Text("offline", style = MaterialTheme.typography.labelMedium, color = muted)
    }
    Column(Modifier.padding(horizontal = Spacing.l).fillMaxWidth()) {
        if (!beside) Strains(strains, Modifier)
        slowReasonInFull(m)?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = LocalStatusColors.current.needsInput) }
        cpuMeter(m)?.let { MeterLine("CPU", it) }
        memoryMeter(m)?.let { MeterLine("Memory", it) }
        diskMeter(m)?.let { MeterLine("Disk", it) }
        val usage = remember(m, sessions) { usageView(m, sessions) }
        if (usage != null) {
            Heading(if (usage.byMemory) "What uses memory and CPU" else "What uses CPU and memory")
            // Rows trade places as they are measured; what was unfolded stays with its row.
            usage.rows.forEach { key(it.id) { UsageLine(it, usage.byMemory, onOpen) } }
            listOfNotNull(usage.small, usage.rest).forEach { UsageLine(it, usage.byMemory, onOpen, quiet = true) }
        }
        noUsage(m)?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = muted, modifier = Modifier.padding(top = Spacing.xl)) }
        val disk = diskView(m) ?: return@Column
        val cleaned = cleanedLine(m.resources.cleaned, now)
        if (disk.clears != null || disk.keeps != null) Heading("What takes the disk")
        disk.clears?.let { Uses("pooltime clears", it, muted) }
        disk.keeps?.let { Uses("pooltime keeps", it, strainColor(disk.low, muted)) }
        cleaned?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = muted, modifier = Modifier.padding(top = Spacing.m)) }
    }
}

@Composable
private fun Heading(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.labelMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(top = Spacing.xl).semantics { heading() },
    )
}

/** `CPU`, with `97% · 17.4 of 18 cores` beside it, or under it in large text. */
@Composable
private fun MeterLine(label: String, meter: Meter) {
    val style = MaterialTheme.typography.bodyMedium
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val color = strainColor(meter.high, MaterialTheme.colorScheme.onSurface)
    val amount = meter.amount ?: meter.share
    if (largeFont()) {
        Text(label, style = style, color = muted, modifier = Modifier.padding(top = Spacing.m))
        Text(amount, style = style, color = color)
    } else {
        Row(Modifier.padding(top = Spacing.s)) {
            Text(label, style = style, color = muted, modifier = Modifier.weight(1f))
            Text(amount, style = style, color = color)
        }
    }
    Bar(meter, Modifier.padding(top = Spacing.xs))
}

/** What it is, whose it is, and what it takes: first of what the machine is short of. */
@Composable
private fun UsageLine(r: UsageRow, byMemory: Boolean, onOpen: (id: String, name: String) -> Unit, quiet: Boolean = false) {
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val text = if (quiet) muted else MaterialTheme.colorScheme.onSurface
    val small = MaterialTheme.typography.bodySmall
    fun opens(s: FleetSession) = Modifier.clickable(onClickLabel = "Open the session", role = Role.Button) { onOpen(s.sessionId, s.name) }
    // One session: all of the row opens it. Several are a finger apart.
    val single = r.sessions.singleOrNull()
    var all by remember { mutableStateOf(false) }
    val cores = coresText(r.cores)
    val memory = r.memBytes.takeIf { it > 0 }?.let(::memoryText)
    Column(Modifier.fillMaxWidth().then(single?.let(::opens) ?: Modifier).padding(vertical = Spacing.s)) {
        Row(horizontalArrangement = Arrangement.spacedBy(Spacing.m)) {
            Column(Modifier.weight(1f)) {
                Text(r.what, style = MaterialTheme.typography.bodyMedium, color = text)
                r.place?.let { Text(it, style = small, color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis) }
            }
            Column(horizontalAlignment = Alignment.End) {
                Text((if (byMemory) memory else cores) ?: cores, style = MaterialTheme.typography.bodyMedium, color = text)
                (if (byMemory) cores.takeIf { memory != null } else memory)?.let { Text(it, style = small, color = muted) }
            }
        }
        // Under both, so that a name has all of the width.
        r.sessions.take(if (all) r.sessions.size else NAMED_SESSIONS).forEach { s ->
            Row(
                if (single == null) opens(s).heightIn(min = 40.dp) else Modifier,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(s.name, style = small, color = MaterialTheme.colorScheme.primary, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = MaterialTheme.colorScheme.primary, modifier = Modifier.size(16.dp))
            }
        }
        (r.sessions.size - NAMED_SESSIONS).takeIf { it > 0 && !all }?.let {
            Box(Modifier.clickable(onClickLabel = "Name them all", role = Role.Button) { all = true }.heightIn(min = 40.dp), contentAlignment = Alignment.CenterStart) {
                Text("+ $it more", style = small, color = MaterialTheme.colorScheme.primary)
            }
        }
        r.notes.forEach { Text(it, style = small, color = LocalStatusColors.current.needsInput) }
    }
}

/** A quiet line; only what did not resume is coloured, and each such session opens where that helps. */
@Composable
private fun Restarted(r: RestartView, onOpen: (NotResumed) -> Unit) {
    val warn = LocalStatusColors.current.needsInput
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val line = buildAnnotatedString {
        append(r.text)
        if (r.look != null) {
            append(" · ")
            withStyle(SpanStyle(color = warn)) { append(r.look) }
        }
        if (r.others != null) append(" · ${r.others}")
    }
    Text(line, style = MaterialTheme.typography.bodySmall, color = muted, modifier = Modifier.padding(top = Spacing.xxs))
    r.failed.forEach { s ->
        val opens = if (s.next == null) Modifier else Modifier.clickable(onClickLabel = "Open the session", role = Role.Button) { onOpen(s) }
        Row(
            Modifier.fillMaxWidth().then(opens).padding(vertical = Spacing.s),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text(s.name, style = MaterialTheme.typography.bodyMedium)
                Text(s.sentence(), style = MaterialTheme.typography.bodySmall, color = muted)
            }
            if (s.next != null) Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = muted)
        }
    }
}

@Composable
private fun Uses(label: String, uses: String, color: Color) {
    Text(label, style = MaterialTheme.typography.labelMedium, color = color, modifier = Modifier.padding(top = Spacing.m))
    Text(uses, style = MaterialTheme.typography.bodyMedium)
}
