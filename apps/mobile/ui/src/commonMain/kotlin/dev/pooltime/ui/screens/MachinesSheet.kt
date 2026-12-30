package dev.pooltime.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.pooltime.core.machines.byNeed
import dev.pooltime.core.machines.cleanedLine
import dev.pooltime.core.machines.diskView
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.ui.components.Pill
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

const val MACHINES_SHEET = "machines-sheet"

/** Each machine's disk: how much is free, and under half free what takes the space. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MachinesSheet(machines: List<MachineInfo>, now: Long, sessions: List<dev.pooltime.core.proto.FleetSession> = emptyList(), onDismiss: () -> Unit) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        modifier = Modifier.testTag(MACHINES_SHEET),
    ) {
        var at by androidx.compose.runtime.remember { androidx.compose.runtime.mutableStateOf<String?>(null) }
        Column(
            Modifier.verticalScroll(androidx.compose.runtime.key(at) { rememberScrollState() }).navigationBarsPadding().padding(horizontal = Spacing.m).padding(bottom = Spacing.l),
            verticalArrangement = Arrangement.spacedBy(Spacing.s),
        ) {
            val detail = machines.find { it.name == at }
            if (detail != null) { DraftDetail(detail, sessions, now) { at = null }; return@Column }
            Text("Machines", style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(horizontal = Spacing.xs))
            byNeed(machines).sortedBy { if (!it.online) 2 else if (diskView(it)?.low == true || dev.pooltime.core.machines.cpuMeter(it)?.high == true || dev.pooltime.core.machines.memoryMeter(it)?.high == true) 0 else 1 }.forEach { if (draft == "") MachineCard(it, now) else DraftCard(it, sessions, now) { at = it.name } }
        }
    }
}

@Composable
private fun MachineCard(m: MachineInfo, now: Long) {
    val colors = LocalStatusColors.current
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val disk = diskView(m)
    val warn = if (disk?.low == true) colors.needsInput else null
    Card(colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.background), modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(Spacing.l).fillMaxWidth()) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Spacing.s)) {
                Box(Modifier.size(8.dp).clip(CircleShape).background(if (m.online) colors.done else muted))
                Text(m.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                if (warn != null) Pill("disk low", warn)
                val share = if (m.online) disk?.share else "offline"
                if (share != null) Text(share, style = MaterialTheme.typography.labelMedium, color = warn ?: muted, maxLines = 1)
            }
            if (disk == null) return@Column
            Text(disk.free, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.padding(top = Spacing.xxs))
            DiskBar(disk.used, warn ?: muted)
            disk.clears?.let { Uses("pooltime clears", it, muted) }
            disk.keeps?.let { Uses("pooltime keeps", it, warn ?: muted) }
            cleanedLine(m.resources.cleaned, now)?.let {
                Text(it, style = MaterialTheme.typography.bodySmall, color = muted, modifier = Modifier.padding(top = Spacing.m))
            }
        }
    }
}

/** What is used, with a mark at half. The text above says the same. */
@Composable
private fun DiskBar(used: Float, color: Color) {
    Box(
        Modifier.padding(top = Spacing.s).fillMaxWidth().height(6.dp).clip(RoundedCornerShape(3.dp))
            .background(MaterialTheme.colorScheme.surfaceContainerHighest),
    ) {
        Box(Modifier.fillMaxWidth(used).fillMaxHeight().background(color))
        Box(Modifier.align(Alignment.Center).width(2.dp).fillMaxHeight().background(MaterialTheme.colorScheme.background))
    }
}

@Composable
private fun Uses(label: String, uses: String, color: Color) {
    Text(label, style = MaterialTheme.typography.labelMedium, color = color, modifier = Modifier.padding(top = Spacing.m))
    Text(uses, style = MaterialTheme.typography.bodyMedium)
}
