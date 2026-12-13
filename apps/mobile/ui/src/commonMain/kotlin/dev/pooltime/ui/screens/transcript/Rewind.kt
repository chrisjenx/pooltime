package dev.pooltime.ui.screens.transcript

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.pooltime.core.proto.RewindMode
import dev.pooltime.core.proto.RewindOutcome
import dev.pooltime.core.proto.RewindPoint
import dev.pooltime.core.proto.RewindPoints
import dev.pooltime.core.rewind.RewindAvailability
import dev.pooltime.core.rewind.RewindDone
import dev.pooltime.core.rewind.RewindRunning
import dev.pooltime.core.rewind.RewindSheet
import dev.pooltime.core.rewind.RewindUi
import dev.pooltime.core.rewind.newestFirst
import dev.pooltime.core.rewind.sentence
import dev.pooltime.core.sessions.humanDuration
import dev.pooltime.core.transcript.isoMs
import dev.pooltime.ui.components.Pill
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Mono
import dev.pooltime.ui.theme.Spacing

/*
 * Rewinding a session, as Claude Code's Esc Esc / `/rewind`: the prompts (newest first), what to
 * restore, a confirm step with the dry run's files, then a progress line and the result. Stateless:
 * the steps live in `dev.pooltime.core.rewind.SessionRewind`.
 */

/**
 * What a prompt's long press can do here: rewind to it (when the machine can), or why not.
 * [onMenu]: the menu opened (a chance to refresh whether the machine can).
 */
class PromptActions(val rewind: RewindAvailability, val running: Boolean, val onMenu: () -> Unit = {}, val onRewind: (String) -> Unit)

/** Why a prompt's "Rewind to here" can't be used now, or null when it can. */
fun PromptActions.whyNot(): String? = when {
    rewind is RewindAvailability.Unavailable -> rewind.reason
    rewind == RewindAvailability.Unknown -> "Waiting for the session's machine to report."
    running -> "A rewind is running."
    else -> null
}

/** Set by the session screen around its conversation; null elsewhere (no long-press menu). */
val LocalPromptActions = compositionLocalOf<PromptActions?> { null }

/** Test tags. */
const val REWIND_POINT = "rewind-point"
const val REWIND_CONFIRM = "rewind-confirm"

/** The sheet's content for [ui]'s step. */
@Composable
fun RewindSheetContent(
    ui: RewindUi,
    now: Long,
    onPick: (RewindPoint) -> Unit,
    onChoose: (RewindMode) -> Unit,
    onConfirm: () -> Unit,
    onRetry: () -> Unit,
    onBack: () -> Unit,
    onDismiss: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(modifier.fillMaxWidth().padding(horizontal = Spacing.edge).padding(bottom = Spacing.xl)) {
        when (val s = ui.sheet) {
            is RewindSheet.Points -> RewindPicker(ui.points, s, now, onPick, onRetry)
            is RewindSheet.Modes -> RewindModes(s.point, onChoose, onBack, onDismiss)
            is RewindSheet.Confirm -> RewindConfirm(s, onConfirm, onRetry, onBack)
            null -> {}
        }
    }
}

@Composable
private fun SheetTitle(title: String, subtitle: String? = null) {
    Text(title, style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold)
    if (subtitle != null) {
        Spacer(Modifier.padding(top = Spacing.xxs))
        Text(subtitle, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    Spacer(Modifier.padding(top = Spacing.m))
}

/** A note on a tinted card: a warning, a reason, a busy session. */
@Composable
private fun Note(text: String, warn: Boolean = false, modifier: Modifier = Modifier, content: (@Composable ColumnScope.() -> Unit)? = null) {
    val color = if (warn) LocalStatusColors.current.needsInput else MaterialTheme.colorScheme.onSurfaceVariant
    Surface(shape = MaterialTheme.shapes.medium, color = color.copy(alpha = 0.10f), modifier = modifier.fillMaxWidth().padding(vertical = Spacing.xs)) {
        Row(Modifier.padding(Spacing.m), verticalAlignment = Alignment.Top) {
            if (warn) {
                Icon(Icons.Default.Warning, null, Modifier.size(18.dp), tint = color)
                Spacer(Modifier.width(Spacing.s))
            }
            Column {
                Text(text, style = MaterialTheme.typography.bodyMedium)
                content?.invoke(this)
            }
        }
    }
}

/** "5m ago", or nothing when the time is unknown. */
private fun ago(now: Long, at: String?): String = isoMs(at)?.let { humanDuration(now - it) + " ago" }.orEmpty()

private fun files(n: Int) = if (n == 1) "1 file" else "$n files"

/** The prompts, newest first, with their time, how many files changed since, and images. */
@Composable
fun ColumnScope.RewindPicker(points: RewindPoints?, sheet: RewindSheet.Points, now: Long, onPick: (RewindPoint) -> Unit, onRetry: () -> Unit) {
    SheetTitle("Rewind", "Put the conversation, the code or both back to just before one of your prompts, then edit it and send it again.")
    when {
        sheet.loading -> Row(Modifier.fillMaxWidth().padding(vertical = Spacing.xl), horizontalArrangement = Arrangement.Center) {
            CircularProgressIndicator(Modifier.size(24.dp), strokeWidth = 2.dp)
        }
        sheet.error != null -> {
            Note(sheet.error.orEmpty(), warn = true)
            TextButton(onClick = onRetry) { Text("Try again") }
        }
        points == null -> {}
        !points.supported -> Note(sentence(points.unsupported ?: "Rewinding doesn't work on this session's machine."), warn = true)
        else -> {
            if (points.busy) Note("Claude is mid-turn: rewinding stops the turn first.")
            sheet.note?.let { Note(it) }
            val list = points.newestFirst()
            if (list.isEmpty()) {
                Text("No prompts to rewind to yet.", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(vertical = Spacing.l))
            } else {
                // Takes what the sheet has left, and scrolls.
                LazyColumn(Modifier.fillMaxWidth().weight(1f, fill = false)) {
                    items(list, key = { it.uuid }) { p ->
                        PointRow(p, now, onPick)
                        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f))
                    }
                }
            }
        }
    }
}

@Composable
private fun PointRow(p: RewindPoint, now: Long, onPick: (RewindPoint) -> Unit) {
    val dim = MaterialTheme.colorScheme.onSurfaceVariant
    Column(
        Modifier
            .fillMaxWidth()
            .testTag(REWIND_POINT)
            .clickable(enabled = !p.disabled, role = Role.Button) { onPick(p) }
            .padding(vertical = Spacing.m)
            .alpha(if (p.disabled) 0.55f else 1f),
    ) {
        Text(
            p.text.ifBlank { if (p.images > 0) "(an image)" else "(empty)" } + if (p.truncated) "…" else "",
            style = MaterialTheme.typography.bodyLarge,
            maxLines = 3,
            overflow = TextOverflow.Ellipsis,
        )
        Spacer(Modifier.padding(top = Spacing.xs))
        FlowRow(horizontalArrangement = Arrangement.spacedBy(Spacing.s), verticalArrangement = Arrangement.spacedBy(Spacing.xs), itemVerticalAlignment = Alignment.CenterVertically) {
            ago(now, p.at).takeIf { it.isNotEmpty() }?.let { Text(it, style = MaterialTheme.typography.labelMedium, color = dim) }
            if (p.files.isNotEmpty()) Pill(files(p.files.size) + " changed", MaterialTheme.colorScheme.primary)
            if (p.images > 0) Pill(if (p.images == 1) "1 image" else "${p.images} images", MaterialTheme.colorScheme.tertiary)
        }
        if (p.disabled) {
            Spacer(Modifier.padding(top = Spacing.xs))
            Text(
                "Can't rewind here: " + (p.conversationUnavailable ?: p.codeUnavailable ?: "no mode works"),
                style = MaterialTheme.typography.bodySmall,
                color = dim,
                fontStyle = FontStyle.Italic,
            )
        }
    }
}

/** The prompt being rewound to, quoted. */
@Composable
private fun Quote(p: RewindPoint, lines: Int = 2) {
    Surface(shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.primaryContainer, modifier = Modifier.fillMaxWidth().padding(bottom = Spacing.s)) {
        Text(
            p.text.ifBlank { "(an image)" } + if (p.truncated) "…" else "",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onPrimaryContainer,
            maxLines = lines,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(horizontal = Spacing.m, vertical = Spacing.s),
        )
    }
}

fun modeTitle(mode: RewindMode): String = when (mode) {
    RewindMode.Both -> "Restore code and conversation"
    RewindMode.Conversation -> "Restore conversation"
    RewindMode.Code -> "Restore code"
    RewindMode.Unknown -> "Rewind"
}

/** What to restore, as Claude Code offers it; a choice the prompt doesn't allow says why. */
@Composable
fun RewindModes(point: RewindPoint, onChoose: (RewindMode) -> Unit, onBack: () -> Unit, onDismiss: () -> Unit) {
    SheetTitle("Rewind to this prompt")
    Quote(point)
    val n = point.files.size
    val codeWhat = if (n == 0) "No files Claude Code edited differ from then." else "Puts back ${files(n)} Claude Code changed since."
    ModeRow(RewindMode.Both, point, "The session continues from just before this prompt, with the files as they were then.", onChoose)
    ModeRow(RewindMode.Conversation, point, "The session continues from just before this prompt; the files stay as they are.", onChoose)
    ModeRow(RewindMode.Code, point, "$codeWhat The conversation stays.", onChoose)
    Row(Modifier.fillMaxWidth().padding(top = Spacing.s)) {
        TextButton(onClick = onBack) { Text("All prompts") }
        Spacer(Modifier.weight(1f))
        TextButton(onClick = onDismiss) { Text("Never mind") }
    }
}

@Composable
private fun ModeRow(mode: RewindMode, point: RewindPoint, what: String, choose: (RewindMode) -> Unit) {
    val why = point.whyNot(mode)
    Column(
        Modifier
            .fillMaxWidth()
            .clickable(enabled = why == null, role = Role.Button) { choose(mode) }
            .padding(vertical = Spacing.m)
            .alpha(if (why == null) 1f else 0.5f),
    ) {
        Text(modeTitle(mode), style = MaterialTheme.typography.titleMedium, color = if (why == null) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurface)
        Text(
            why?.let { "Not available: $it" } ?: what,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** A list of paths behind its count; tap to open. */
@Composable
private fun FileList(label: String, paths: List<String>, startOpen: Boolean) {
    if (paths.isEmpty()) return
    var open by rememberSaveable(label) { mutableStateOf(startOpen) }
    Column(Modifier.fillMaxWidth().animateContentSize()) {
        Row(
            Modifier.fillMaxWidth().clickable(role = Role.Button) { open = !open }.padding(vertical = Spacing.s),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("$label ${files(paths.size)}", style = MaterialTheme.typography.titleSmall, modifier = Modifier.weight(1f))
            Text(if (open) "Hide ▾" else "Show ▸", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
        }
        if (open) {
            Column(Modifier.padding(start = Spacing.s, bottom = Spacing.s)) {
                paths.forEach { Text(it, style = Mono, maxLines = 2, overflow = TextOverflow.Ellipsis) }
            }
        }
    }
}

/** Confirm: the files a code restore changes (from the dry run), what the safety ref won't hold, a busy turn. */
@Composable
fun ColumnScope.RewindConfirm(s: RewindSheet.Confirm, onConfirm: () -> Unit, onRetry: () -> Unit, onBack: () -> Unit) {
    SheetTitle(modeTitle(s.mode) + "?")
    Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())) {
        Quote(s.point)
        if (s.busy) Note("Claude is mid-turn. Rewinding stops the turn first.", warn = true)
        if (s.mode.conversation) {
            Text(
                "The session continues from just before this prompt: the later messages leave the conversation, and the prompt goes back in the composer to edit.",
                style = MaterialTheme.typography.bodyMedium,
                modifier = Modifier.padding(vertical = Spacing.xs),
            )
        }
        if (s.mode.code) CodePreview(s, onRetry)
    }
    Row(Modifier.fillMaxWidth().padding(top = Spacing.m), verticalAlignment = Alignment.CenterVertically) {
        TextButton(onClick = onBack) { Text("Back") }
        Spacer(Modifier.weight(1f))
        Button(
            onClick = onConfirm,
            enabled = s.ready,
            colors = if (s.busy) ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error) else ButtonDefaults.buttonColors(),
            modifier = Modifier.testTag(REWIND_CONFIRM),
        ) { Text(if (s.busy) "Stop and rewind" else "Rewind") }
    }
}

@Composable
private fun CodePreview(s: RewindSheet.Confirm, onRetry: () -> Unit) {
    val p = s.preview
    when {
        s.previewing -> Row(Modifier.padding(vertical = Spacing.m), verticalAlignment = Alignment.CenterVertically) {
            CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
            Spacer(Modifier.width(Spacing.s))
            Text("Checking which files change…", style = MaterialTheme.typography.bodyMedium)
        }
        s.previewError != null -> {
            Note("Couldn't check which files change: ${s.previewError.orEmpty()}", warn = true)
            TextButton(onClick = onRetry) { Text("Check again") }
        }
        p != null -> {
            if (p.restore.isEmpty() && p.delete.isEmpty()) {
                Text("No files differ from that prompt: nothing on disk changes.", style = MaterialTheme.typography.bodyMedium, modifier = Modifier.padding(vertical = Spacing.xs))
            } else {
                // Short lists open; long ones stay behind their count.
                FileList("Restore", p.restore, startOpen = p.restore.size + p.delete.size <= 6)
                FileList("Delete", p.delete, startOpen = p.restore.size + p.delete.size <= 6)
            }
            if (p.uncovered.isNotEmpty()) {
                Note("The safety ref won't hold ${files(p.uncovered.size)} (outside the git checkout, or there is none): their current content is lost.", warn = true) {
                    p.uncovered.forEach { Text(it, style = Mono, maxLines = 2, overflow = TextOverflow.Ellipsis) }
                }
            }
            Text(
                "Before restoring, pooltime keeps the folder's current files in a git safety ref (refs/pooltime/rewind/…) when it is a git checkout. " +
                    "Files changed by Bash or subagents are not restored.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(vertical = Spacing.xs),
            )
        }
    }
}

private fun RewindPoint.quote(max: Int = 48): String {
    val t = text.lineSequence().firstOrNull { it.isNotBlank() }?.trim().orEmpty()
    return if (t.length > max) t.take(max).trimEnd() + "…" else t
}

/** A rewind on its way: it can take minutes, and the session stays usable meanwhile. */
@Composable
fun RewindProgress(r: RewindRunning, modifier: Modifier = Modifier) {
    // One node for screen readers: the sentence below says it all.
    Surface(color = MaterialTheme.colorScheme.secondaryContainer, modifier = modifier.fillMaxWidth().semantics(mergeDescendants = true) {}) {
        Column {
            LinearProgressIndicator(Modifier.fillMaxWidth())
            Text(
                "Rewinding to “${r.point.quote()}”" + (if (r.force) ": stopping the turn," else ":") + " this can take a few minutes.",
                style = MaterialTheme.typography.labelLarge,
                color = MaterialTheme.colorScheme.onSecondaryContainer,
                modifier = Modifier.padding(horizontal = Spacing.edge, vertical = Spacing.s),
            )
        }
    }
}

/** What a finished rewind did, in a line or two. */
fun doneText(d: RewindDone): String {
    val o: RewindOutcome = d.outcome
    val what = when (o.mode) {
        RewindMode.Both -> "Rewound the conversation and the code"
        RewindMode.Conversation -> "Rewound the conversation"
        RewindMode.Code -> "Restored the code"
        RewindMode.Unknown -> "Rewound"
    }
    val files = if (o.mode.code) {
        listOfNotNull(
            o.restore.size.takeIf { it > 0 }?.let { "restored ${files(it)}" },
            o.delete.size.takeIf { it > 0 }?.let { "deleted ${files(it)}" },
        ).joinToString(", ").ifEmpty { "no files changed" }.let { " ($it)" }
    } else ""
    val images = d.point.images.takeIf { it > 0 }?.let { n -> if (n == 1) " Its image wasn't put back: attach it again." else " Its $n images weren't put back: attach them again." }.orEmpty()
    val cut = if (o.promptTruncated) " (cut to its first 64 KB)" else ""
    val where = if (d.placed) "The prompt is in the composer$cut." else "You typed meanwhile, so your text was kept."
    return "$what$files. $where$images"
}

/** The result, with the safety ref to copy. */
@Composable
fun RewindDoneBanner(d: RewindDone, onCopy: (String) -> Unit, onUsePrompt: () -> Unit, onDismiss: () -> Unit, modifier: Modifier = Modifier) {
    Surface(color = MaterialTheme.colorScheme.secondaryContainer, modifier = modifier.fillMaxWidth()) {
        Row(Modifier.padding(start = Spacing.edge, top = Spacing.xs, bottom = Spacing.xs), verticalAlignment = Alignment.Top) {
            Column(Modifier.weight(1f).padding(top = Spacing.s)) {
                Text(doneText(d), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSecondaryContainer)
                if (!d.placed) TextButton(onClick = onUsePrompt) { Text("Use rewound prompt") }
                d.outcome.safetyRef?.let { ref ->
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            "Safety ref: $ref",
                            style = Mono,
                            color = MaterialTheme.colorScheme.onSecondaryContainer,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(onClick = { onCopy(ref) }) { Text("Copy") }
                    }
                }
            }
            IconButton(onClick = onDismiss) { Icon(Icons.Default.Close, "Dismiss") }
        }
    }
}

/** A failed rewind: the agent's whole text (what was changed already, where the safety ref is). */
@Composable
fun RewindErrorDialog(text: String, onCopy: (String) -> Unit, onDismiss: () -> Unit, uncertain: Boolean = false) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(if (uncertain) "No answer from the rewind" else "The rewind failed") },
        text = {
            Box(Modifier.heightIn(max = 420.dp).verticalScroll(rememberScrollState())) {
                SelectionContainer { Text(text, style = MaterialTheme.typography.bodyMedium) }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("OK") } },
        dismissButton = { TextButton(onClick = { onCopy(text) }) { Text("Copy") } },
    )
}
