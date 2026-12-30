package dev.pooltime.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import dev.pooltime.core.machines.byNeed
import dev.pooltime.core.machines.cleanedLine
import dev.pooltime.core.machines.RestartView
import dev.pooltime.core.machines.diskView
import dev.pooltime.core.machines.restartView
import dev.pooltime.core.machines.sentence
import dev.pooltime.core.proto.MachineInfo
import dev.pooltime.core.proto.NotResumed
import dev.pooltime.ui.components.Pill
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

const val MACHINES_SHEET = "machines-sheet"

/** Each machine: what its last restart came to, how much of its disk is free, and under half free what takes the space. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MachinesSheet(machines: List<MachineInfo>, now: Long, onOpen: (NotResumed) -> Unit, onDismiss: () -> Unit) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        modifier = Modifier.testTag(MACHINES_SHEET),
    ) {
        Column(
            Modifier.verticalScroll(rememberScrollState()).navigationBarsPadding().padding(horizontal = Spacing.m).padding(bottom = Spacing.l),
            verticalArrangement = Arrangement.spacedBy(Spacing.s),
        ) {
            Text("Machines", style = MaterialTheme.typography.titleMedium, modifier = Modifier.padding(horizontal = Spacing.xs))
            byNeed(machines).forEach { MachineCard(it, now, onOpen) }
        }
    }
}

@Composable
private fun MachineCard(m: MachineInfo, now: Long, onOpen: (NotResumed) -> Unit) {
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
            restartView(m, now)?.let { Restarted(it, onOpen) }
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
