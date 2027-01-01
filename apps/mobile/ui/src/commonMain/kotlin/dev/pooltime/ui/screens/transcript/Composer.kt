package dev.pooltime.ui.screens.transcript

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.TextUnit
import kotlin.math.roundToInt
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.FilterChip
import androidx.compose.material3.SuggestionChip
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
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Button
import androidx.compose.foundation.background
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.flow.drop
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.pointerInput
import dev.pooltime.core.drafts.AttachmentUi
import dev.pooltime.core.drafts.PlanDraft
import dev.pooltime.core.drafts.QuestionDraft
import dev.pooltime.core.util.nowMs
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import dev.pooltime.core.transcript.Suggestion
import dev.pooltime.core.transcript.SuggestionKind
import dev.pooltime.core.transcript.ToolCall
import dev.pooltime.core.outbox.DialogAnswer
import dev.pooltime.core.outbox.PLAN_APPROVED
import dev.pooltime.core.outbox.PLAN_REFUSED
import dev.pooltime.core.outbox.dialogAnswers
import dev.pooltime.core.transcript.answerText
import dev.pooltime.core.transcript.questionsOf
import dev.pooltime.ui.components.ComposerField
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.components.ComposerActions
import androidx.compose.foundation.layout.RowScope
import dev.pooltime.ui.components.FullScreenEditor
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.components.QuestionText
import dev.pooltime.ui.platform.DictateButton
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import dev.pooltime.ui.components.windowShare
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.FlowRow

/**
 * The bottom of a session: the open question (or plan) over the composer. While the card is open
 * the composer's field and buttons are hidden, so the card and the conversation share the screen;
 * folding the card (Hide, or "Reply in chat") brings the field back. [composer] draws the composer
 * with [top] above its field, the field shown only when `showField`. [onReplyInChat] runs once the
 * field is back (to focus it). [startFolded]: a card that appears while the user types in the
 * composer starts folded, so the field does not vanish under their fingers. [savedPicks] and
 * [onPicks] keep the question's picks outside the card (see [QuestionCard]), [savedWords] and [onWords]
 * what is written about a plan. Raising [unfold] opens a
 * folded card. [prompt], a permission prompt of the session, stands before everything else: while
 * [promptOpen] it is all there is.
 */
@Composable
fun AskOrReply(
    question: ToolCall?,
    plan: ToolCall?,
    busy: Boolean,
    onLink: LinkHandler,
    /** The card, and what was answered on it. */
    onAnswer: (card: ToolCall, String, List<DialogAnswer>) -> Unit,
    startFolded: Boolean = false,
    onReplyInChat: () -> Unit = {},
    savedPicks: (callId: String) -> QuestionDraft? = { null },
    onPicks: (QuestionDraft) -> Unit = {},
    savedWords: (callId: String) -> PlanDraft? = { null },
    onWords: (PlanDraft) -> Unit = {},
    unfold: Int = 0,
    promptOpen: Boolean = false,
    prompt: (@Composable () -> Unit)? = null,
    noCard: @Composable () -> Unit = {},
    onlyInSession: Boolean = false,
    takesNoText: Boolean = false,
    composer: @Composable (showField: Boolean, top: @Composable () -> Unit) -> Unit,
) {
    val card = question ?: plan
    // Which card is folded, not whether this one is: there is none yet when the app is back from being
    // killed, and another may be there then. The inputs of rememberSaveable are not looked at when it is
    // restored.
    val folded = rememberFolded()
    val fold = remember(card?.id) {
        if (startFolded && card != null) folded.value = card.id
        Fold(folded, card?.id)
    }
    val open = card != null && !fold.value
    val asked = remember { unfold }
    if (unfold > asked) LaunchedEffect(unfold) { fold.value = false }
    var replyAsked by remember { mutableIntStateOf(0) }
    val reply: () -> Unit = {
        fold.value = true
        replyAsked++
    }
    composer(!open && !promptOpen) {
        prompt?.invoke()
        when {
            promptOpen -> {}
            // A card's own saved state is no other's: what is picked comes back from [savedPicks].
            question != null -> key(question.id) {
                QuestionCard(question, busy, onLink, fold = fold, onReplyInChat = reply.takeUnless { takesNoText }, savedPicks = savedPicks, onPicks = onPicks, onlyInSession = onlyInSession) { text, answers -> onAnswer(question, text, answers) }
            }
            // Another plan starts at its top.
            plan != null -> key(plan.id) { PlanCard(plan, busy, onLink, fold = fold, onReplyInChat = reply, savedWords = savedWords, onWords = onWords) { text, answers -> onAnswer(plan, text, answers) } }
            else -> noCard()
        }
    }
    // After the field is composed again, so it can take the focus.
    if (replyAsked > 0 && !open && !promptOpen) LaunchedEffect(replyAsked) { onReplyInChat() }
}

/**
 * The id of the folded card, under a key of its own. Under the usual one, made from the place in the
 * screen, it was lost on a device: that seems to be another for what is there from the screen's first
 * frame (a turned phone) than for what comes later (an app that was killed). Compose advises against own
 * keys as two places may share one; a session's screen has one composer.
 */
@Suppress("DEPRECATION")
@Composable
private fun rememberFolded(): MutableState<String?> = rememberSaveable(key = "folded-card") { mutableStateOf(null) }

/** Whether card [id] is the one in [folded]. */
private class Fold(private val folded: MutableState<String?>, private val id: String?) : MutableState<Boolean> {
    override var value: Boolean
        get() = id != null && folded.value == id
        set(on) {
            folded.value = id.takeIf { on }
        }

    override fun component1() = value
    override fun component2(): (Boolean) -> Unit = { value = it }
}

/**
 * The question a waiting session asks (`AskUserQuestion`), answered like Claude Code's own dialog:
 * radio buttons for a single choice, checkboxes for several, an "Other" choice with its own text,
 * then Submit. Several questions in one call go one at a time behind tabs (their headers, in the
 * card's top row), and Submit sends every answer once each question has one. The question, the
 * options and their descriptions are markdown with tappable links (files open in the viewer); a
 * long description shows two lines until its option is picked or expanded. The card is capped to
 * part of the height above the keyboard (its body scrolls, Submit stays in view) and folds to one
 * line ([fold]).
 *
 * Its "Other" text is its own: the composer never fills or picks it, and Submit never reads the
 * composer. [onReplyInChat], when given, shows "Reply in chat", which folds the card for the composer.
 *
 * The picks (and the tab shown) start from [savedPicks] and go to [onPicks] as they change, so the
 * screen can keep them past this card: switching to another session and back drops the card and
 * its saved state, but not what was picked.
 *
 * With [onlyInSession] it takes no answer: it shows what is asked and the options, and says where to
 * answer.
 */
@Composable
fun QuestionCard(
    call: ToolCall,
    busy: Boolean,
    onLink: LinkHandler,
    fold: MutableState<Boolean> = rememberSaveable(call.id) { mutableStateOf(false) },
    onReplyInChat: (() -> Unit)? = null,
    savedPicks: (callId: String) -> QuestionDraft? = { null },
    onPicks: (QuestionDraft) -> Unit = {},
    onlyInSession: Boolean = false,
    onAnswer: (String, List<DialogAnswer>) -> Unit,
) {
    val questions = remember(call.id, call.input) { questionsOf(call.input) }
    // Kept through folding and rotating here, and past this card (another session opened, the app
    // killed) by whoever keeps [onPicks].
    val saved = remember(call.id) { savedPicks(call.id) }
    var picks by rememberSaveable(call.id, stateSaver = PicksSaver) { mutableStateOf(saved?.picks ?: Picks()) }
    var page by rememberSaveable(call.id) { mutableIntStateOf(saved?.page ?: 0) }
    val keep by rememberUpdatedState(onPicks)
    LaunchedEffect(call.id) {
        snapshotFlow { QuestionDraft(call.id, picks, page) }.drop(1).collect { keep(it) }
    }
    val accent = LocalStatusColors.current.needsInput
    AskPanel(Modifier.testTag(QUESTION_CARD)) {
        if (fold.value || questions.isEmpty()) {
            FoldedRow("Claude is asking", plainOf(questions.firstOrNull()?.question.orEmpty()), "Show the question", enabled = questions.isNotEmpty()) { fold.value = false }
            return@AskPanel
        }
        val i = page.coerceIn(0, questions.lastIndex)
        val q = questions[i]
        val last = i == questions.lastIndex
        // Capped by the height above the keyboard, so typing in Other keeps the conversation's last
        // lines and the top bar; the body scrolls, the buttons stay.
        Column(Modifier.heightIn(max = windowShare(0.55f, max = 520.dp, min = 160.dp)).padding(bottom = 6.dp)) {
            CardHeader(
                onHide = { fold.value = true },
                hideLabel = "Hide the question",
                onReplyInChat = onReplyInChat,
            ) {
                if (questions.size > 1) {
                    // One tab per question, ticked once answered, like the CLI's header row.
                    Row(
                        Modifier.horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(Spacing.xs),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        questions.forEachIndexed { k, qq ->
                            val done = picks.answer(qq, k) != null
                            FilterChip(
                                selected = k == i,
                                onClick = { page = k },
                                label = { Text((if (done) "✓ " else "") + (qq.header?.takeIf { it.isNotBlank() } ?: "Question ${k + 1}"), maxLines = 1) },
                                modifier = Modifier.semantics { contentDescription = "Question ${k + 1} of ${questions.size}" },
                            )
                        }
                    }
                } else {
                    Text("Claude is asking", style = MaterialTheme.typography.labelLarge, color = accent, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
            Column(
                Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()).padding(horizontal = 6.dp).selectableGroup(),
            ) {
                QuestionText(
                    q.question, onLink,
                    Modifier.padding(horizontal = 10.dp).padding(bottom = 4.dp).testTag(QUESTION_TEXT),
                    style = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
                )
                if (q.multiSelect) {
                    Text("Choose any", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(horizontal = 10.dp).padding(bottom = 2.dp))
                }
                q.options.forEachIndexed { n, o ->
                    val on = picks.isChosen(i, o.label)
                    // Read more without picking; a picked option shows all of it.
                    var more by rememberSaveable(call.id, i, n) { mutableStateOf(false) }
                    var long by remember(call.id, i, n) { mutableStateOf(false) }
                    ChoiceRow(
                        multi = q.multiSelect,
                        on = on,
                        enabled = !busy,
                        plain = onlyInSession,
                        onClick = { picks = picks.toggle(q, i, o.label) },
                        trailing = if (long && !on) {
                            {
                                IconButton(onClick = { more = !more }, modifier = Modifier.size(40.dp)) {
                                    Icon(
                                        if (more) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown,
                                        if (more) "Show less" else "Show the whole description",
                                        tint = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        } else null,
                    ) {
                        MarkdownText(
                            "${n + 1}. " + o.label, onLink,
                            style = MaterialTheme.typography.bodyLarge.copy(
                                fontWeight = if (o.recommended) FontWeight.SemiBold else FontWeight.Medium,
                                color = MaterialTheme.colorScheme.onSurface,
                            ),
                        )
                        o.description?.takeIf { it.isNotBlank() }?.let {
                            val style = MaterialTheme.typography.bodyMedium.copy(color = MaterialTheme.colorScheme.onSurfaceVariant)
                            Clamped(lines = 2, lineHeight = style.lineHeight, open = on || more, onLong = { l -> long = l }) {
                                MarkdownText(it, onLink, style = style)
                            }
                        }
                    }
                }
                // "Other": a choice of its own with the text to send; typing in it picks it.
                if (!onlyInSession) ChoiceRow(multi = q.multiSelect, on = picks.isOther(i), enabled = !busy, onClick = { picks = picks.toggleOther(q, i) }) {
                    OtherField(picks.other[i].orEmpty(), enabled = !busy) { picks = picks.typeOther(q, i, it) }
                }
            }
            // Apart from the options, which it would read as part of.
            if (onlyInSession) HorizontalDivider(Modifier.padding(top = 4.dp))
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 12.dp).padding(top = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(Spacing.s),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                val complete = picks.complete(questions)
                if (onlyInSession) {
                    Text(
                        "Answer these in the session, on a computer.",
                        Modifier.weight(1f).padding(horizontal = 4.dp, vertical = 6.dp).testTag(QUESTION_ONLY_THERE),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    return@Row
                }
                if (!last) {
                    OutlinedButton(onClick = { page = i + 1 }, enabled = !busy, modifier = Modifier.weight(1f).heightIn(min = 44.dp)) { Text("Next question", maxLines = 1, overflow = TextOverflow.Ellipsis) }
                }
                Button(
                    onClick = { onAnswer(answerText(questions, picks), dialogAnswers(questions, picks)) },
                    enabled = !busy && complete,
                    modifier = Modifier.weight(1f).heightIn(min = 44.dp).testTag(QUESTION_SUBMIT),
                ) {
                    Text(if (complete || questions.size == 1) "Submit" else "Submit (${questions.indices.count { picks.answer(questions[it], it) != null }}/${questions.size})", maxLines = 1)
                }
            }
        }
    }
}

/**
 * The panel a question or plan card sits on: the composer's own surface, edge to edge, with an
 * accent rule along its top, so the card reads as part of the bottom bar rather than a box in it.
 */
@Composable
internal fun AskPanel(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    val accent = LocalStatusColors.current.needsInput
    Column(
        modifier.fillMaxWidth().drawBehind { drawRect(accent, size = Size(size.width, 3.dp.toPx())) }.padding(top = 3.dp),
        content = content,
    )
}

/** A folded card: one line, the whole row a touch target that opens it. */
@Composable
internal fun FoldedRow(label: String, preview: String, openLabel: String, enabled: Boolean = true, onOpen: () -> Unit) {
    val accent = LocalStatusColors.current.needsInput
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(enabled = enabled, onClickLabel = openLabel, onClick = onOpen).padding(start = 16.dp, end = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(label, style = MaterialTheme.typography.labelLarge, color = accent, fontWeight = FontWeight.SemiBold, maxLines = 1)
        Spacer(Modifier.width(8.dp))
        Text(preview, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurface, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
        if (enabled) {
            Text("Show", style = MaterialTheme.typography.labelLarge, color = accent, modifier = Modifier.padding(start = 8.dp))
            Icon(Icons.Default.KeyboardArrowUp, null, tint = accent, modifier = Modifier.size(20.dp))
        }
    }
}

/** A card's top row: [title] (a label or the question tabs), then "Reply in chat" and Hide. */
@Composable
private fun CardHeader(onHide: () -> Unit, hideLabel: String, onReplyInChat: (() -> Unit)?, title: @Composable () -> Unit) {
    val accent = LocalStatusColors.current.needsInput
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp).padding(start = 14.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.weight(1f).padding(end = 4.dp)) { title() }
        if (onReplyInChat != null) {
            TextButton(onClick = onReplyInChat, contentPadding = PaddingValues(horizontal = 10.dp)) {
                Text("Reply in chat", style = MaterialTheme.typography.labelLarge, maxLines = 1)
            }
        }
        IconButton(onClick = onHide) { Icon(Icons.Default.KeyboardArrowDown, hideLabel, tint = accent) }
    }
}

/**
 * [content] cut to [lines] lines of [lineHeight] unless [open]; [onLong] says whether it is longer
 * than that (so the caller can offer to show the rest).
 */
@Composable
private fun Clamped(lines: Int, lineHeight: TextUnit, open: Boolean, onLong: (Boolean) -> Unit, content: @Composable () -> Unit) {
    val density = LocalDensity.current
    // A little slack so a two-line text whose lines sit a pixel high is not called long.
    val maxPx = with(density) { (lineHeight.toPx() * lines).roundToInt() + 2.dp.roundToPx() }
    var wasLong by remember { mutableStateOf<Boolean?>(null) }
    Layout(content, Modifier.clipToBounds()) { ms, c ->
        val p = ms.first().measure(c.copy(minHeight = 0, maxHeight = Constraints.Infinity))
        val long = p.height > maxPx
        if (long != wasLong) {
            wasLong = long
            onLong(long)
        }
        val h = if (open || !long) p.height else maxPx - 2.dp.roundToPx()
        layout(p.width, h.coerceIn(c.minHeight, c.maxHeight)) { p.place(0, 0) }
    }
}

/** The "Other" answer's text: no box of its own (the choice row is its box), as tall as a row. */
@Composable
private fun OtherField(value: String, enabled: Boolean, onValue: (String) -> Unit) {
    BasicTextField(
        value = value,
        onValueChange = onValue,
        enabled = enabled,
        textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
        cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
        keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
        modifier = Modifier.fillMaxWidth().testTag("question-other"),
        decorationBox = { inner ->
            Box(contentAlignment = Alignment.CenterStart) {
                if (value.isEmpty()) Text("Other: type your own answer", style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
                inner()
            }
        },
    )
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
const val QUESTION_ONLY_THERE = "question-only-there"

/** One choice of a question: a radio button or a checkbox and its content, all one touch target. */
@Composable
private fun ChoiceRow(
    multi: Boolean,
    on: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
    trailing: (@Composable () -> Unit)? = null,
    /** Only to read: nothing to pick. */
    plain: Boolean = false,
    content: @Composable ColumnScope.() -> Unit,
) {
    val select = if (plain) Modifier else if (multi) Modifier.toggleable(value = on, enabled = enabled, role = Role.Checkbox) { onClick() }
    else Modifier.selectable(selected = on, enabled = enabled, role = Role.RadioButton, onClick = onClick)
    val bg = if (on) MaterialTheme.colorScheme.secondaryContainer else Color.Transparent
    Row(
        Modifier.fillMaxWidth().padding(vertical = 1.dp).heightIn(min = if (plain) 0.dp else 48.dp).clip(MaterialTheme.shapes.medium).background(bg).then(select)
            .padding(end = if (trailing != null) 0.dp else 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (plain) Spacer(Modifier.width(10.dp))
        else if (multi) Checkbox(on, null, enabled = enabled, modifier = Modifier.padding(start = 10.dp, end = 10.dp))
        else RadioButton(on, null, enabled = enabled, modifier = Modifier.padding(start = 10.dp, end = 10.dp))
        Column(Modifier.weight(1f).padding(vertical = 6.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) { content() }
        trailing?.invoke()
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

internal const val CUT_PLAN = "This plan is too long for the app, and its end is missing here. Open the session in a terminal to read it all."

/** The [PlanDraft] of plan [id], from [saved] and to [onWords] with each change. */
internal class PlanWords(first: PlanDraft, private val onWords: (PlanDraft) -> Unit) {
    var now by mutableStateOf(first)
        private set

    fun change(text: String = now.text, open: Boolean = now.open) {
        now = now.copy(text = text, open = open)
        onWords(now)
    }

    /** They go with their plan, not here: until then the answer can fail to be kept, or be taken back. */
    fun send(onAnswer: (String) -> Unit) {
        change(open = false)
        onAnswer(PLAN_REFUSED + now.text)
    }
}

@Composable
internal fun rememberPlanWords(id: String, saved: (callId: String) -> PlanDraft?, onWords: (PlanDraft) -> Unit): PlanWords {
    val keep by rememberUpdatedState(onWords)
    return remember(id) { PlanWords(saved(id) ?: PlanDraft(id)) { keep(it) } }
}

/** A plan waiting for approval: it scrolls inside the card, its buttons stay; folds like [QuestionCard]. */
@Composable
fun PlanCard(
    call: ToolCall,
    busy: Boolean,
    onLink: LinkHandler,
    fold: MutableState<Boolean> = rememberSaveable(call.id) { mutableStateOf(false) },
    onReplyInChat: (() -> Unit)? = null,
    savedWords: (callId: String) -> PlanDraft? = { null },
    onWords: (PlanDraft) -> Unit = {},
    onAnswer: (String, List<DialogAnswer>) -> Unit,
) {
    // What they write is kept past this card by whoever keeps [onWords]: it stays through a turned phone,
    // a killed app, a tap beside the dialog, and while the card is away.
    val words = rememberPlanWords(call.id, savedWords, onWords)
    val accent = LocalStatusColors.current.needsInput
    AskPanel {
        if (fold.value) {
            FoldedRow("Plan ready", plainOf(call.str("plan")), "Show the plan") { fold.value = false }
            return@AskPanel
        }
        Column(Modifier.heightIn(max = windowShare(0.55f, max = 520.dp, min = 160.dp)).padding(bottom = 6.dp)) {
            CardHeader(onHide = { fold.value = true }, hideLabel = "Hide the plan", onReplyInChat = onReplyInChat) {
                Text("Plan ready for review", style = MaterialTheme.typography.labelLarge, color = accent, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            // A long plan scrolls inside the card (it was cut off at the cap before).
            Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState()).padding(horizontal = 16.dp)) {
                MarkdownText(call.str("plan"), onLink, style = MaterialTheme.typography.bodyMedium.copy(color = MaterialTheme.colorScheme.onSurface))
            }
            // Always in sight: who approves without reading to the end has to know it too.
            if (call.truncated) {
                Text(CUT_PLAN, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(horizontal = 16.dp).padding(top = Spacing.s))
            }
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(Spacing.s, Alignment.End),
                verticalArrangement = Arrangement.spacedBy(Spacing.xs),
                modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp).padding(top = 6.dp),
            ) {
                OutlinedButton(onClick = { words.change(open = true) }, enabled = !busy, modifier = Modifier.heightIn(min = 44.dp)) { Text("Keep planning") }
                Button(onClick = { onAnswer(PLAN_APPROVED, emptyList()) }, enabled = !busy, modifier = Modifier.heightIn(min = 44.dp)) { Text("Approve") }
            }
        }
    }
    if (words.now.open) {
        AlertDialog(
            onDismissRequest = { words.change(open = false) },
            title = { Text("What should change?") },
            text = { OutlinedTextField(words.now.text, { words.change(text = it) }, minLines = 3, modifier = Modifier.fillMaxWidth()) },
            confirmButton = {
                TextButton(enabled = words.now.text.isNotBlank(), onClick = { words.send { onAnswer(it, emptyList()) } }) { Text("Send") }
            },
            dismissButton = { TextButton(onClick = { words.change(open = false) }) { Text("Cancel") } },
        )
    }
}

/**
 * The message box: a full-width field that grows with its text (then scrolls), `/` and `@`
 * completions above it, and a slim row under it with photo attach and the mic on the left and send
 * on the right; an expand button opens a full-screen editor. Sending is a reply to the session (its
 * next user message). Paddings are tight: typing space is the point (D52). With [showField] false
 * only [top] shows (an open question or plan card in its place).
 */
@Composable
fun Composer(
    value: TextFieldValue,
    onValue: (TextFieldValue) -> Unit,
    suggestions: List<Suggestion>,
    onPick: (Suggestion) -> Unit,
    onAttach: (() -> Unit)?,
    busy: Boolean,
    enabled: Boolean,
    hint: String,
    onSend: () -> Unit,
    modifier: Modifier = Modifier,
    /** Pick a file to upload to the session's folder; null when the machine or server can't take one. */
    onAttachFile: (() -> Unit)? = null,
    /** The reply's attachments: each is a tag in the text, drawn as one chip ([AttachmentTags]). */
    attachments: List<AttachmentUi> = emptyList(),
    /** A tag was tapped: its id. */
    onAttachment: (Int) -> Unit = {},
    /** Why the reply can't be sent yet (an upload going or failed): Send is off and this shows. */
    sendBlocked: String? = null,
    title: String = "Reply",
    extra: @Composable RowScope.() -> Unit = {},
    top: @Composable () -> Unit = {},
    focus: ComposerFocus? = null,
    showField: Boolean = true,
) {
    var expanded by rememberSaveable { mutableStateOf(false) }
    val canSend = enabled && !busy && value.text.isNotBlank() && sendBlocked == null
    val tags = AttachmentTags(attachments, tagColors())
    // A jump of the cursor into a tag is a tap on it only right after a finger (or mouse) let go,
    // not a Ctrl+arrow or a screen reader moving the cursor.
    var pointerUpAt by remember { mutableLongStateOf(0L) }
    val pointer = Modifier.pointerInput(Unit) {
        awaitPointerEventScope {
            while (true) {
                if (awaitPointerEvent(PointerEventPass.Initial).type == PointerEventType.Release) pointerUpAt = nowMs()
            }
        }
    }
    val onEdit = guardAttachments(value, attachments, onValue, onAttachment, pointer = { nowMs() - pointerUpAt < TAP_WINDOW_MS })
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, tonalElevation = 2.dp, modifier = modifier) {
        // Clear of the navigation bar, the keyboard and a landscape cutout (safeDrawing is all three).
        Column(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom))) {
            top()
            // Hidden while a question or plan card is open over it (the card has its own answer).
            if (!showField) return@Column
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
            // The field takes the whole width; the buttons sit in a slim row under it (D52).
            ComposerField(value, onEdit, hint, enabled, onExpand = { expanded = true }, modifier = pointer, focus = focus, visualTransformation = tags)
            if (sendBlocked != null && value.text.isNotBlank()) {
                Text(
                    sendBlocked,
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.fillMaxWidth().padding(horizontal = Spacing.l).padding(top = Spacing.xs).testTag(SEND_BLOCKED),
                )
            }
            ComposerActions(
                start = {
                    AttachButton(onAttach, onAttachFile, enabled)
                    if (value.text.isBlank()) DictateButton(value, onEdit, enabled)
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
        FullScreenEditor(title, value, onEdit, canSend, onSend = { expanded = false; onSend() }, onClose = { expanded = false }, visualTransformation = tags, fieldModifier = pointer)
    }
}

/** How soon after a pointer lets go a cursor jump into a tag counts as a tap on it. */
private const val TAP_WINDOW_MS = 600L

/** Test tag of the line saying why Send is off. */
const val SEND_BLOCKED = "send-blocked"

/** The composer's "+": a photo straight away, or (when files can go too) a menu of Photo and File. */
@Composable
private fun AttachButton(onPhoto: (() -> Unit)?, onFile: (() -> Unit)?, enabled: Boolean) {
    if (onFile == null) {
        if (onPhoto != null) IconButton(onClick = onPhoto, enabled = enabled) { Icon(Icons.Default.Add, "Attach a photo") }
        return
    }
    var open by remember { mutableStateOf(false) }
    Box {
        IconButton(onClick = { open = true }, enabled = enabled) { Icon(Icons.Default.Add, "Attach") }
        DropdownMenu(open, { open = false }) {
            if (onPhoto != null) {
                DropdownMenuItem(text = { Text("Photo") }, onClick = {
                    open = false
                    onPhoto()
                })
            }
            DropdownMenuItem(
                text = {
                    Column {
                        Text("File")
                        Text("Upload to the session's folder (up to 100 MiB)", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                },
                onClick = {
                    open = false
                    onFile()
                },
            )
        }
    }
}
