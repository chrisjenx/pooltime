package dev.pooltime.ui.screens.transcript

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.InputChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import dev.pooltime.core.proto.PastedImage
import dev.pooltime.core.transcript.Suggestion
import dev.pooltime.core.transcript.SuggestionKind
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.transcript.answerText
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.ui.components.ComposerField
import dev.pooltime.ui.components.FullScreenEditor
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.platform.DictateButton
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import dev.pooltime.ui.components.windowShare
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.FlowRow

/** The question a waiting session asks, answered with taps (and "Other" text). */
@Composable
fun QuestionCard(call: ToolCall, busy: Boolean, onAnswer: (String) -> Unit) {
    val questions = remember(call.id) { questionsOf(call.input) }
    val chosen = remember(call.id) { mutableStateMapOf<Int, Set<String>>() }
    val other = remember(call.id) { mutableStateMapOf<Int, String>() }
    val accent = LocalStatusColors.current.needsInput
    // Folds to one line so the conversation above can be read before answering.
    var folded by rememberSaveable(call.id) { mutableStateOf(false) }
    Surface(shape = MaterialTheme.shapes.medium, color = accent.copy(alpha = 0.10f), modifier = Modifier.fillMaxWidth()) {
        if (folded) {
            Row(Modifier.fillMaxWidth().clickable { folded = false }.padding(horizontal = 14.dp, vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
                Text("Claude is asking", style = MaterialTheme.typography.labelLarge, color = accent, fontWeight = FontWeight.SemiBold)
                Spacer(Modifier.width(8.dp))
                Text(questions.firstOrNull()?.question.orEmpty(), style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                Text(" ▴", color = accent)
            }
            return@Surface
        }
        // Capped (by the window's height too, so a phone in landscape keeps its conversation and top
        // bar) so the conversation above stays in view; long question sets scroll.
        Column(Modifier.heightIn(max = windowShare(0.3f, max = 300.dp)).verticalScroll(rememberScrollState()).padding(14.dp), verticalArrangement = Arrangement.spacedBy(Spacing.s)) {
            Row(Modifier.fillMaxWidth().clickable { folded = true }, verticalAlignment = Alignment.CenterVertically) {
                Text("Claude is asking", style = MaterialTheme.typography.labelLarge, color = accent, fontWeight = FontWeight.SemiBold, modifier = Modifier.weight(1f))
                Text("Hide ▾", style = MaterialTheme.typography.labelMedium, color = accent)
            }
            questions.forEachIndexed { i, q ->
                q.header?.takeIf { it.isNotBlank() && questions.size > 1 }?.let {
                    Text(it.uppercase(), style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                Text(q.question, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium)
                for (o in q.options) {
                    val on = o.label in chosen[i].orEmpty()
                    Row(
                        Modifier.fillMaxWidth().clickable(enabled = !busy) {
                            val cur = chosen[i].orEmpty()
                            chosen[i] = if (q.multiSelect) (if (on) cur - o.label else cur + o.label) else setOf(o.label)
                        }.padding(vertical = 2.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (q.multiSelect) Checkbox(on, null) else RadioButton(on, null)
                        Spacer(Modifier.width(6.dp))
                        Column(Modifier.weight(1f)) {
                            Text(o.label, style = MaterialTheme.typography.bodyMedium, fontWeight = if (o.recommended) FontWeight.SemiBold else null)
                            o.description?.takeIf { it.isNotBlank() }?.let {
                                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                        }
                    }
                }
                OutlinedTextField(
                    value = other[i].orEmpty(),
                    onValueChange = { other[i] = it },
                    placeholder = { Text("Other…") },
                    singleLine = true,
                    enabled = !busy,
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            val text = answerText(questions, chosen, other)
            FilledTonalButton(onClick = { onAnswer(text) }, enabled = !busy && text.isNotBlank(), modifier = Modifier.align(Alignment.End)) {
                Text("Send answer")
            }
        }
    }
}

/** A plan waiting for approval. */
@Composable
fun PlanCard(call: ToolCall, busy: Boolean, onLink: LinkHandler, onAnswer: (String) -> Unit) {
    var feedback by remember(call.id) { mutableStateOf<String?>(null) }
    val accent = LocalStatusColors.current.needsInput
    Surface(shape = MaterialTheme.shapes.medium, color = accent.copy(alpha = 0.10f), modifier = Modifier.fillMaxWidth()) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Plan ready for review", style = MaterialTheme.typography.labelLarge, color = accent, fontWeight = FontWeight.SemiBold)
            // A long plan scrolls inside the card (it was cut off at the cap before).
            Column(Modifier.heightIn(max = windowShare(0.3f, max = 220.dp)).verticalScroll(rememberScrollState())) {
                MarkdownText(call.str("plan"), onLink, style = MaterialTheme.typography.bodyMedium)
            }
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(Spacing.s, Alignment.End),
                verticalArrangement = Arrangement.spacedBy(Spacing.xs),
                modifier = Modifier.fillMaxWidth(),
            ) {
                OutlinedButton(onClick = { feedback = "" }, enabled = !busy) { Text("Keep planning") }
                FilledTonalButton(onClick = { onAnswer("Yes, go ahead with the plan.") }, enabled = !busy) { Text("Approve") }
            }
        }
    }
    feedback?.let { f ->
        AlertDialog(
            onDismissRequest = { feedback = null },
            title = { Text("What should change?") },
            text = { OutlinedTextField(f, { feedback = it }, minLines = 3, modifier = Modifier.fillMaxWidth()) },
            confirmButton = {
                TextButton(enabled = f.isNotBlank(), onClick = {
                    feedback = null
                    onAnswer("No, keep planning: $f")
                }) { Text("Send") }
            },
            dismissButton = { TextButton(onClick = { feedback = null }) { Text("Cancel") } },
        )
    }
}

/**
 * The message box: grows with its text (then scrolls), `/` and `@` completions above it, photo
 * attach, an expand button to a full-screen editor, and send. Sending is a reply to the session (its
 * next user message). Paddings are tight: typing space is the point (D52).
 */
@Composable
fun Composer(
    value: TextFieldValue,
    onValue: (TextFieldValue) -> Unit,
    suggestions: List<Suggestion>,
    onPick: (Suggestion) -> Unit,
    images: List<PastedImage>,
    onRemoveImage: (Int) -> Unit,
    onAttach: (() -> Unit)?,
    busy: Boolean,
    enabled: Boolean,
    hint: String,
    onSend: () -> Unit,
    modifier: Modifier = Modifier,
    title: String = "Reply",
    extra: @Composable () -> Unit = {},
    top: @Composable () -> Unit = {},
) {
    var expanded by rememberSaveable { mutableStateOf(false) }
    val canSend = enabled && !busy && value.text.isNotBlank()
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, tonalElevation = 2.dp, modifier = modifier) {
        // Clear of the navigation bar, the keyboard and a landscape cutout (safeDrawing is all three).
        Column(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom))) {
            top()
            if (suggestions.isNotEmpty()) {
                LazyColumn(Modifier.fillMaxWidth().heightIn(max = 220.dp)) {
                    items(suggestions, key = { it.kind.name + it.insert }) { s ->
                        Row(
                            Modifier.fillMaxWidth().clickable { onPick(s) }.padding(horizontal = 16.dp, vertical = 9.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(s.label, style = MaterialTheme.typography.bodyMedium, fontWeight = FontWeight.Medium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            Spacer(Modifier.width(10.dp))
                            Text(
                                when (s.kind) {
                                    SuggestionKind.Skill -> "skill · " + s.detail
                                    else -> s.detail
                                },
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                        }
                    }
                }
                HorizontalDivider()
            }
            if (images.isNotEmpty()) {
                // Up to four chips: they scroll sideways rather than run off the edge.
                Row(
                    Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = Spacing.m).padding(top = Spacing.xs),
                    horizontalArrangement = Arrangement.spacedBy(Spacing.s),
                ) {
                    for (img in images) {
                        InputChip(
                            selected = false,
                            onClick = { onRemoveImage(img.id) },
                            label = { Text("Image #${img.id}") },
                            trailingIcon = { Icon(Icons.Default.Close, "Remove", Modifier.size(16.dp)) },
                        )
                    }
                }
            }
            Row(Modifier.fillMaxWidth().padding(start = Spacing.xs, end = Spacing.s, top = 6.dp, bottom = 6.dp), verticalAlignment = Alignment.Bottom) {
                if (onAttach != null) IconButton(onClick = onAttach, enabled = enabled) { Icon(Icons.Default.Add, "Attach a photo") }
                extra()
                ComposerField(value, onValue, hint, enabled, onExpand = { expanded = true }, modifier = Modifier.weight(1f).padding(horizontal = 4.dp))
                if (value.text.isBlank()) DictateButton(value, onValue, enabled)
                FilledIconButton(onClick = onSend, enabled = canSend) {
                    if (busy) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp) else Icon(Icons.Default.Send, "Send")
                }
            }
        }
    }
    if (expanded) {
        FullScreenEditor(title, value, onValue, canSend, onSend = { expanded = false; onSend() }, onClose = { expanded = false })
    }
}
