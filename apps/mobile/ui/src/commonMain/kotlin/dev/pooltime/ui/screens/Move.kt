package dev.pooltime.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.core.proto.Moving
import dev.pooltime.core.sessions.MoveChoice
import dev.pooltime.core.sessions.MovePhase
import dev.pooltime.core.sessions.MoveTone
import dev.pooltime.core.sessions.moveNote
import dev.pooltime.core.sessions.movePhase
import dev.pooltime.core.sessions.stepWords
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

/** A move note's colour: an error in red, a detail as a warning, progress as working. */
@Composable
fun moveColor(tone: MoveTone): Color = LocalStatusColors.current.run {
    when (tone) {
        MoveTone.Busy -> working
        MoveTone.Warning -> needsInput
        MoveTone.Error -> failed
        MoveTone.Quiet -> muted
    }
}

/**
 * The session menu's move entry: "Move to…" (greyed out with [blocked] when it can't), or, while a
 * move runs, "Abort move" (greyed out once it is committed or already aborting).
 */
@Composable
fun MoveMenuItem(s: FleetSession, blocked: String?, onMove: () -> Unit, onAbort: () -> Unit) {
    val m = s.moving
    val phase = m?.let { movePhase(it.step) } ?: MovePhase.Over
    val (label, why) = when (phase) {
        MovePhase.Over -> "Move to…" to blocked
        MovePhase.Abortable -> "Abort move" to null
        MovePhase.Committed -> "Abort move" to "Already moved to ${m?.to}: it can't be aborted now."
        MovePhase.Aborting -> "Abort move" to "The move is being aborted."
    }
    val sub = why ?: m?.takeIf { phase == MovePhase.Abortable }?.let { "Keep it on ${it.from} (moving to ${it.to}: ${stepWords(it.step)})" }
    DropdownMenuItem(
        text = {
            Column(Modifier.padding(vertical = if (sub != null) Spacing.s else 0.dp)) {
                Text(label)
                if (sub != null) Text(sub, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        },
        enabled = why == null,
        onClick = if (phase == MovePhase.Over) onMove else onAbort,
    )
}

/** Where to move a session: `@remote`, `@local`, then each machine that can take it. */
@Composable
fun MoveSheetContent(s: FleetSession, choices: List<MoveChoice>, onPick: (String) -> Unit) {
    Column(Modifier.verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
        Text(
            "Move ${s.name.ifEmpty { "this session" }} to…",
            style = MaterialTheme.typography.titleMedium,
            modifier = Modifier.padding(horizontal = Spacing.edge),
        )
        Text(
            "It finishes what it is doing first, then carries on there with its conversation and uncommitted work. This can take a few minutes.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.s),
        )
        if (choices.isEmpty()) {
            Text("No other online machine can take it.", modifier = Modifier.padding(Spacing.edge))
        }
        choices.forEach { c ->
            Column(Modifier.fillMaxWidth().clickable { onPick(c.to) }.padding(horizontal = Spacing.edge, vertical = Spacing.s)) {
                Text(c.label, style = MaterialTheme.typography.bodyLarge)
                if (c.detail.isNotEmpty()) {
                    Text(c.detail, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}

/** A session's move under the screen's bar: where it is, or how it ended. */
@Composable
fun MoveBanner(m: Moving, modifier: Modifier = Modifier) {
    val note = moveNote(m)
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, modifier = modifier.fillMaxWidth().semantics(mergeDescendants = true) {}) {
        Column {
            if (movePhase(m.step) != MovePhase.Over) LinearProgressIndicator(Modifier.fillMaxWidth())
            Text(
                note.text,
                style = MaterialTheme.typography.labelLarge,
                color = moveColor(note.tone),
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.s),
            )
        }
    }
}
