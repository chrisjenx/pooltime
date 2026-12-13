package dev.pooltime.ui.screens.transcript

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.FilterChip
import androidx.compose.material3.SuggestionChip
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import dev.pooltime.core.transcript.Picks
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
import androidx.compose.material3.Button
import androidx.compose.foundation.background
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
import androidx.compose.runtime.saveable.listSaver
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
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.components.ComposerActions
import androidx.compose.foundation.layout.RowScope
import dev.pooltime.ui.components.FullScreenEditor
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.platform.DictateButton
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import dev.pooltime.ui.components.windowShare
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.FlowRow

/**
 * The question a waiting session asks (`AskUserQuestion`), answered like Claude Code's own dialog:
 * radio buttons for a single choice, checkboxes for several, an "Other" choice with its own text,
 * then Submit. Several questions in one call go one at a time behind tabs (their headers), and
 * Submit sends every answer once each question has one. The question, the options and their
 * descriptions are markdown with tappable links (files open in the viewer). The card is capped to
 * part of the window (its body scrolls, Submit stays in view) and folds to one line.
 *
 * Its "Other" text is its own: the composer under it never fills or picks it, and Submit never
 * reads the composer.
 */
@Composable
fun QuestionCard(call: ToolCall, busy: Boolean, onLink: LinkHandler, onAnswer: (String) -> Unit) {
    val questions = remember(call.id) { questionsOf(call.input) }
    // Kept through folding, rotating and the app being killed in the background.
    var picks by rememberSaveable(call.id, stateSaver = PicksSaver) { mutableStateOf(Picks()) }
    var page by rememberSaveable(call.id) { mutableIntStateOf(0) }
    val accent = LocalStatusColors.current.needsInput
    // Folds to one line so the conversation above can be read before answering.
    var folded by rememberSaveable(call.id) { mutableStateOf(false) }
    Surface(shape = MaterialTheme.shapes.medium, color = accent.copy(alpha = 0.10f), modifier = Modifier.fillMaxWidth().testTag(QUESTION_CARD)) {
        if (folded || questions.isEmpty()) {
            Row(
                Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(onClickLabel = "Show the question") { folded = false }.padding(horizontal = 14.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Claude is asking", style = MaterialTheme.typography.labelLarge, color = accent, fontWeight = FontWeight.SemiBold)
                Spacer(Modifier.width(8.dp))
                Text(plainOf(questions.firstOrNull()?.question.orEmpty()), style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                if (questions.isNotEmpty()) Text(" Show ▴", style = MaterialTheme.typography.labelMedium, color = accent)
            }
            return@Surface
        }
        val i = page.coerceIn(0, questions.lastIndex)
        val q = questions[i]
        val last = i == questions.lastIndex
        // Capped (by the window's height too, so a phone in landscape keeps its conversation and top
        // bar) so the conversation above stays in view; the body scrolls, the buttons stay.
        Column(Modifier.heightIn(max = windowShare(0.5f, max = 460.dp)).padding(top = 6.dp, bottom = 8.dp)) {
            Row(
                Modifier.fillMaxWidth().heightIn(min = 40.dp).clickable(onClickLabel = "Hide the question") { folded = true }.padding(horizontal = 14.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "Claude is asking" + if (questions.size > 1) " · ${i + 1} of ${questions.size}" else "",
                    style = MaterialTheme.typography.labelLarge, color = accent, fontWeight = FontWeight.SemiBold, modifier = Modifier.weight(1f),
                )
                Text("Hide ▾", style = MaterialTheme.typography.labelMedium, color = accent)
            }
            if (questions.size > 1) {
                // One tab per question, ticked once answered, like the CLI's header row.
                Row(
                    Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 10.dp),
                    horizontalArrangement = Arrangement.spacedBy(Spacing.xs),
                ) {
                    questions.forEachIndexed { k, qq ->
                        val done = picks.answer(qq, k) != null
                        FilterChip(
                            selected = k == i,
                            onClick = { page = k },
                            label = { Text((if (done) "✓ " else "") + (qq.header?.takeIf { it.isNotBlank() } ?: "Question ${k + 1}"), maxLines = 1) },
                        )
                    }
                }
            }
            Column(
                Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()).padding(horizontal = 6.dp).selectableGroup(),
            ) {
                MarkdownText(
                    q.question, onLink,
                    Modifier.padding(horizontal = 8.dp, vertical = 6.dp).testTag(QUESTION_TEXT),
                    style = MaterialTheme.typography.bodyLarge.copy(fontWeight = FontWeight.Medium),
                )
                if (q.multiSelect) {
                    Text("Choose any", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(horizontal = 8.dp))
                }
                q.options.forEachIndexed { n, o ->
                    ChoiceRow(
                        multi = q.multiSelect,
                        on = picks.isChosen(i, o.label),
                        enabled = !busy,
                        onClick = { picks = picks.toggle(q, i, o.label) },
                    ) {
                        MarkdownText(
                            "${n + 1}. " + o.label, onLink,
                            style = MaterialTheme.typography.bodyLarge.copy(fontWeight = if (o.recommended) FontWeight.SemiBold else FontWeight.Medium),
                        )
                        o.description?.takeIf { it.isNotBlank() }?.let {
                            MarkdownText(it, onLink, style = MaterialTheme.typography.bodyMedium.copy(color = MaterialTheme.colorScheme.onSurfaceVariant))
                        }
                    }
                }
                // "Other": a choice of its own with the text to send; typing in it picks it.
                ChoiceRow(multi = q.multiSelect, on = picks.isOther(i), enabled = !busy, onClick = { picks = picks.toggleOther(q, i) }) {
                    TextField(
                        value = picks.other[i].orEmpty(),
                        onValueChange = { picks = picks.typeOther(q, i, it) },
                        placeholder = { Text("Other: type your own answer") },
                        enabled = !busy,
                        textStyle = MaterialTheme.typography.bodyLarge,
                        colors = TextFieldDefaults.colors(
                            focusedContainerColor = Color.Transparent,
                            unfocusedContainerColor = Color.Transparent,
                            disabledContainerColor = Color.Transparent,
                        ),
                        modifier = Modifier.fillMaxWidth().testTag("question-other"),
                    )
                }
            }
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 12.dp).padding(top = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(Spacing.s),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                val complete = picks.complete(questions)
                if (!last) {
                    OutlinedButton(onClick = { page = i + 1 }, enabled = !busy, modifier = Modifier.weight(1f).heightIn(min = 48.dp)) { Text("Next question") }
                }
                Button(
                    onClick = { onAnswer(answerText(questions, picks)) },
                    enabled = !busy && complete,
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp).testTag(QUESTION_SUBMIT),
                ) {
                    Text(if (complete || questions.size == 1) "Submit" else "Submit (${questions.indices.count { picks.answer(questions[it], it) != null }}/${questions.size})")
                }
            }
        }
    }
}

/** [md] without markdown marks, for a one-line preview. */
private fun plainOf(md: String): String = md.replace("**", "").replace("`", "").replace(Regex("""\[([^\]]+)]\([^)]*\)"""), "$1").lines().firstOrNull { it.isNotBlank() }.orEmpty()

/** [Picks] as a list of strings: "c<index>\t<label>", "o<index>" (Other on), "t<index>\t<text>". */
private val PicksSaver = listSaver<Picks, String>(
    save = { p ->
        p.chosen.flatMap { (i, ls) -> ls.map { "c$i\t$it" } } + p.otherOn.map { "o$it" } + p.other.map { (i, t) -> "t$i\t$t" }
    },
    restore = { list ->
        var p = Picks()
        for (e in list) {
            val i = e.drop(1).substringBefore('\t').toIntOrNull() ?: continue
            val v = e.substringAfter('\t', "")
            p = when (e.first()) {
                'c' -> p.copy(chosen = p.chosen + (i to (p.chosen[i].orEmpty() + v)))
                'o' -> p.copy(otherOn = p.otherOn + i)
                't' -> p.copy(other = p.other + (i to v))
                else -> p
            }
        }
        p
    },
)

/** Test tags of the question card, its question text and its Submit button. */
const val QUESTION_CARD = "question-card"
const val QUESTION_TEXT = "question-text"
const val QUESTION_SUBMIT = "question-submit"

/** One choice of a question: a radio button or a checkbox and its content, all one touch target. */
@Composable
private fun ChoiceRow(multi: Boolean, on: Boolean, enabled: Boolean, onClick: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val select = if (multi) Modifier.toggleable(value = on, enabled = enabled, role = Role.Checkbox) { onClick() }
    else Modifier.selectable(selected = on, enabled = enabled, role = Role.RadioButton, onClick = onClick)
    val bg = if (on) MaterialTheme.colorScheme.secondaryContainer.copy(alpha = 0.6f) else Color.Transparent
    Row(
        Modifier.fillMaxWidth().padding(vertical = 2.dp).heightIn(min = 56.dp).clip(MaterialTheme.shapes.medium).background(bg).then(select).padding(end = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (multi) Checkbox(on, null, enabled = enabled, modifier = Modifier.padding(horizontal = 12.dp))
        else RadioButton(on, null, enabled = enabled, modifier = Modifier.padding(horizontal = 12.dp))
        Column(Modifier.weight(1f).padding(vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) { content() }
    }
}

/**
 * Options Claude listed in plain text and asked to pick from, as chips over the composer: a tap
 * puts the option in the reply, to send as it is or with more words.
 */
@Composable
fun ChoiceChips(choices: List<String>, enabled: Boolean, onPick: (String) -> Unit) {
    Row(
        Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = Spacing.m).padding(top = Spacing.s).testTag(CHOICE_CHIPS),
        horizontalArrangement = Arrangement.spacedBy(Spacing.s),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        for (c in choices) {
            SuggestionChip(onClick = { onPick(c) }, enabled = enabled, label = { Text(c, maxLines = 1, overflow = TextOverflow.Ellipsis) })
        }
    }
}

/** Test tag of the row of [ChoiceChips]. */
const val CHOICE_CHIPS = "choice-chips"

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
 * The message box: a full-width field that grows with its text (then scrolls), `/` and `@`
 * completions above it, and a slim row under it with photo attach and the mic on the left and send
 * on the right; an expand button opens a full-screen editor. Sending is a reply to the session (its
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
    extra: @Composable RowScope.() -> Unit = {},
    top: @Composable () -> Unit = {},
    focus: ComposerFocus? = null,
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
            // The field takes the whole width; the buttons sit in a slim row under it (D52).
            ComposerField(value, onValue, hint, enabled, onExpand = { expanded = true }, focus = focus)
            ComposerActions(
                start = {
                    if (onAttach != null) IconButton(onClick = onAttach, enabled = enabled) { Icon(Icons.Default.Add, "Attach a photo") }
                    if (value.text.isBlank()) DictateButton(value, onValue, enabled)
                    extra()
                },
                end = {
                    FilledIconButton(onClick = onSend, enabled = canSend, modifier = Modifier.size(40.dp)) {
                        if (busy) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp) else Icon(Icons.Default.Send, "Send", Modifier.size(20.dp))
                    }
                },
            )
        }
    }
    if (expanded) {
        FullScreenEditor(title, value, onValue, canSend, onSend = { expanded = false; onSend() }, onClose = { expanded = false })
    }
}
