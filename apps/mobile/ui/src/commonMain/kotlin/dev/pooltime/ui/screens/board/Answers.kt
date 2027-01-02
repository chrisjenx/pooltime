package dev.pooltime.ui.screens.board

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Send
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.produceState
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.BoardAnswers
import dev.pooltime.core.board.BoardOption
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.Finished
import dev.pooltime.core.board.Unsent
import dev.pooltime.core.board.askerOf
import dev.pooltime.core.board.goesTo
import dev.pooltime.core.board.quoted
import dev.pooltime.core.board.slow
import dev.pooltime.core.board.standLine
import dev.pooltime.core.board.throughLine
import dev.pooltime.core.markdown.withoutMarks
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.vm.BoardItem
import dev.pooltime.core.vm.BoardUi
import dev.pooltime.core.vm.Stand
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.components.composerFocus
import dev.pooltime.ui.components.fadesOut
import dev.pooltime.ui.components.windowShare
import dev.pooltime.ui.screens.prompt.PromptChoices
import dev.pooltime.ui.screens.prompt.PromptDesk
import dev.pooltime.ui.screens.prompt.TakenBar
import dev.pooltime.ui.screens.transcript.AskPanel
import dev.pooltime.ui.screens.transcript.FoldedRow
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.delay

/** Test tags of the answers, and of the lines over them. */
const val ANSWERS = "board-answers"
const val OWN_WORDS = "board-own-words"
const val HOLD_BAR = "board-hold"
const val FAILED_BAR = "board-failed"
const val NOTICE_BAR = "board-notice"
const val WAITING_BAR = "board-waiting"
const val STAND = "board-stand"

/** Test tags of the finished message, and of the line over it. */
const val FINISHED = "board-finished"
const val FINISHED_LINE = "board-finished-line"
const val LOOKING_BAR = "board-looking"

/** An answer that waits on this phone for longer than this is said to. */
private const val WAITS_MS = 1_500L

/** What the answers' buttons do. */
class AnswerActions(
    val onPick: (BoardQuestion, BoardOption) -> Unit,
    /** False when it wasn't taken; true also when it is shown finished first. */
    val onSay: (BoardQuestion, String) -> Boolean,
    val words: (BoardQuestion) -> String,
    val onType: (BoardQuestion, words: String) -> Unit,
    val onUndo: () -> Unit,
    /** Send what is shown finished, or go back to its question. */
    val onSend: () -> Unit,
    val onBack: () -> Unit,
    /** Take back one that waits on this phone for the others of its dialog. */
    val onTakeBack: (questionId: String) -> Unit,
    val onAgain: (questionId: String) -> Unit,
    val onSelect: (itemId: String) -> Unit,
    val onNoticed: () -> Unit,
    val onOpenChat: () -> Unit,
    val onToChat: (Unsent) -> Unit,
    val onDiscard: (Unsent) -> Unit,
    /** Its owner has seen that nobody knows whether the answer of this item arrived. */
    val onForget: (itemId: String) -> Unit,
    val onOpenSession: (sessionId: String) -> Unit,
)

/** The time, ticking: often while an answer counts down, else every few seconds. */
@Composable
internal fun rememberNow(counting: Boolean): Long {
    var now by remember { mutableLongStateOf(nowMs()) }
    LaunchedEffect(counting) {
        while (true) {
            now = nowMs()
            delay(if (counting) 200 else 10_000)
        }
    }
    return now
}

/**
 * The bottom of the questions, in the composer's place: what happens to the answer just given. The
 * choices stand under the question. [viewer]: under a
 * picture, so with the question and its choices, folding to one line. [choices]: they stand here, for
 * the question has a place of its own.
 */
@Composable
internal fun AnswerArea(ui: BoardUi, actions: AnswerActions, focus: ComposerFocus, typing: Boolean, modifier: Modifier = Modifier, viewer: Boolean = false, desk: PromptDesk? = null, choices: Reading? = null) {
    val item = ui.current
    Column(modifier.fillMaxWidth()) {
        ui.taken?.let { TakenBar(it.session, it.prompts, named = true) }
        // Under a picture only what can be done something about: it needs the room.
        NewsBars(if (viewer) ui.copy(notice = null) else ui, actions, heldOnly = typing)
        if (item == null) return@Column
        if (ui.finishing) LookingBar(askerOf(item), actions.onBack)
        val q = item.question?.takeIf { item.stand == Stand.Asks && desk == null }
        // Nothing to say under the question: only what keeps its choices clear of the keyboard.
        val bare = q != null && !viewer && ui.finished == null && (choices != null || (item.answer == null && !ui.offline))
        Surface(color = if (bare) MaterialTheme.colorScheme.background else MaterialTheme.colorScheme.surfaceContainer, tonalElevation = if (bare) 0.dp else 2.dp) {
            val place = Modifier.windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom)).testTag(ANSWERS)
            val finished = ui.finished
            if (finished != null) AskPanel(place) { FinishedPanel(ui, item, finished, actions) }
            else if (q != null && !viewer) Box(place) { key(questionKey(item)) { StateBar(ui, item, q, actions, focus, typing, choices) } }
            else AskPanel(place) {
                if (desk != null) PromptChoices(desk, focus) else if (q != null) key(questionKey(item)) { Answers(ui, item, q, actions, focus, typing) } else StandPanel(ui, item, actions)
            }
        }
    }
}

/** They answered, and what the session that asks wrote last isn't here yet. */
@Composable
private fun LookingBar(asker: String, onBack: () -> Unit) = Bar(Modifier.testTag(LOOKING_BAR)) {
    CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.5.dp)
    BarText("Getting what $asker wrote last…")
    TextButton(onClick = onBack) { Text("Cancel", maxLines = 1) }
}

/** The message that answers a session's text, as the session gets it: nothing goes before Send. However long it is, the two buttons stay in reach. */
@Composable
private fun FinishedPanel(ui: BoardUi, item: BoardItem, finished: Finished, actions: AnswerActions) {
    val c = MaterialTheme.colorScheme
    val asker = askerOf(item)
    Column(Modifier.fillMaxWidth().padding(horizontal = Spacing.edge).padding(top = Spacing.m, bottom = Spacing.s)) {
        Text(
            if (finished.gone) "$asker has gone on since, so this can’t be sent" else if (ui.offline) "Answers are off for now" else "Goes to $asker as your message",
            style = if (finished.gone) MaterialTheme.typography.bodyMedium else MaterialTheme.typography.labelMedium,
            color = if (finished.gone) c.error else c.onSurfaceVariant,
            modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite }.testTag(FINISHED_LINE),
        )
        Surface(shape = MaterialTheme.shapes.large, color = c.primaryContainer, contentColor = c.onPrimaryContainer, modifier = Modifier.fillMaxWidth().padding(vertical = Spacing.s).alpha(if (finished.gone) 0.6f else 1f)) {
            // Word for word: marks and all. Where there is little room it has more of it than what it answers, which it quotes.
            val scroll = rememberScrollState()
            Text(finished.message, Modifier.testTag(FINISHED).heightIn(max = windowShare(0.3f, max = Dp.Infinity)).fadesOut(scroll, c.primaryContainer).verticalScroll(scroll).padding(horizontal = 14.dp, vertical = 10.dp), style = MaterialTheme.typography.bodyLarge)
        }
        // In large text a session's name needs a line of its own.
        FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(Spacing.s, Alignment.End), itemVerticalAlignment = Alignment.CenterVertically) {
            TextButton(onClick = actions.onBack) { Text("Back", maxLines = 1) }
            if (finished.gone) ui.asker?.let { s -> OutlinedButton(onClick = { actions.onOpenSession(s.sessionId) }) { Text("Open $asker", maxLines = 1, overflow = TextOverflow.Ellipsis) } }
            else Button(onClick = actions.onSend, enabled = !ui.offline) { Text("Send", maxLines = 1) }
        }
    }
}

/** What the answer given before came to, and why nothing can go now: over the owner's own words. */
@Composable
private fun AnswerState(ui: BoardUi, item: BoardItem, q: BoardQuestion, actions: AnswerActions, modifier: Modifier = Modifier) {
    val given = item.answer
    val on = !ui.offline
    if (given == null && on) return
    Column(modifier) {
        if (given != null) {
            // It came back, or is asked for still: why, and the same answer again. Nothing typed is gone.
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    standLine(item, ui.name, nowMs()).orEmpty(),
                    style = MaterialTheme.typography.bodyMedium,
                    color = if (given.underWay) MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.error,
                    modifier = Modifier.weight(1f).padding(horizontal = Spacing.xs).testTag(STAND),
                )
                when {
                    // Its two buttons have a line of their own.
                    given.step == AnswerStep.Unsure -> {}
                    given.mayGoAgain -> TextButton(onClick = { actions.onAgain(q.id) }, enabled = on) { Text(if (given.step == AnswerStep.Failed) "Try again" else "Send again", maxLines = 1) }
                    else -> TextButton(onClick = actions.onOpenChat) { Text("Open chat", maxLines = 1) }
                }
            }
            // Nobody can say whether it arrived, and nothing sends it again by itself.
            if (given.step == AnswerStep.Unsure) FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(Spacing.s, Alignment.End)) {
                TextButton(onClick = { actions.onForget(q.id) }) { Text("Dismiss", maxLines = 1) }
                TextButton(onClick = { actions.onAgain(q.id) }, enabled = on) { Text("Send again", maxLines = 1) }
            }
        }
        if (!on) {
            Text(
                // Why stands under the bar already.
                "Answers are off for now. What you type is kept.",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(horizontal = Spacing.xs),
            )
        }
    }
}

/**
 * Under a question: what came of the answer given before, and why nothing can go now. [choices]: on a
 * fold that lies flat the question has the upper half, and its choices stand here.
 */
@Composable
private fun StateBar(ui: BoardUi, item: BoardItem, q: BoardQuestion, actions: AnswerActions, focus: ComposerFocus, typing: Boolean, choices: Reading?) {
    Column {
        if (choices != null) {
            val scroll = rememberScrollState()
            val pane = remember(scroll) { Pane(scroll) }
            Column(Modifier.weight(1f).then(pane.modifier()).verticalScroll(scroll)) { Choices(ui, item, q, actions, focus, typing, choices, pane) }
        }
        AnswerState(ui, item, q, actions, Modifier.fillMaxWidth().heightIn(max = windowShare(0.3f, max = Dp.Infinity)).verticalScroll(rememberScrollState()).padding(horizontal = Spacing.m, vertical = Spacing.s))
    }
}

/** The answers under a picture: short, for the picture needs the room; what each means stands with the question. */
@Composable
private fun Answers(ui: BoardUi, item: BoardItem, q: BoardQuestion, actions: AnswerActions, focus: ComposerFocus, typing: Boolean) {
    var hidden by rememberSaveable { mutableStateOf(false) }
    // The field shows once asked for.
    var writing by rememberSaveable { mutableStateOf(false) }
    if (hidden) {
        FoldedRow("${ui.name} is asking", withoutMarks(q.text), "Show the answers") { hidden = false }
        return
    }
    if (!typing) {
        Row(Modifier.fillMaxWidth().padding(start = Spacing.edge, end = Spacing.xs), verticalAlignment = Alignment.CenterVertically) {
            Text(
                "${ui.name} is asking",
                style = MaterialTheme.typography.labelLarge,
                color = LocalStatusColors.current.needsInput,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            TextButton(onClick = { hidden = true }) {
                Text("Hide", color = LocalStatusColors.current.needsInput)
                Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(20.dp), tint = LocalStatusColors.current.needsInput)
            }
        }
    }
    val picked = q.options.firstOrNull { it.pick }
    val others = q.options.filter { it !== picked }
    val given = item.answer
    val on = !ui.offline
    // Never more than this much of the screen: past it the answers scroll, none is cut.
    val most = windowShare(0.5f, max = Dp.Infinity, min = 140.dp)
    Column(
        Modifier.fillMaxWidth().heightIn(max = most).verticalScroll(rememberScrollState()).padding(horizontal = 14.dp).padding(bottom = 10.dp),
        verticalArrangement = Arrangement.spacedBy(Spacing.s),
    ) {
        if (!typing) {
            Text(remember(q) { withoutMarks(q.text) }, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis, modifier = Modifier.padding(horizontal = Spacing.xxs))
        }
        AnswerState(ui, item, q, actions)
        // The keyboard takes half the screen: the options are back with it gone.
        if (!typing) {
            if (picked != null) {
                // Not at its intrinsic height: that leaves out the line its tag wraps to.
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(Spacing.s), verticalAlignment = Alignment.CenterVertically) {
                    Option(picked, on && !(ui.away && ui.through(picked)), filled = true, marked = given?.to?.option == picked.label, went = given?.underWay == true, tag = if (q.prepared) "${ui.name}’s pick" else "Suggested", modifier = Modifier.weight(1f), sends = q.sends(picked), note = if (ui.through(picked)) throughLine(item, ui.name) else null) { actions.onPick(q, picked) }
                    if (!writing) Pencil { writing = true }
                }
            }
            if (others.isNotEmpty() || (picked == null && !writing)) {
                Others({ q.sends(it) == null && !ui.through(it) }, others, pencil = picked == null && !writing, onWrite = { writing = true }) { o, m ->
                    Option(o, on && !(ui.away && ui.through(o)), filled = false, marked = given?.to?.option == o.label, went = given?.underWay == true, modifier = m, sends = q.sends(o), note = if (ui.through(o)) throughLine(item, ui.name) else null) { actions.onPick(q, o) }
                }
            }
        }
        if (writing) Column {
            OwnWords(ui, item, q, actions, focus, takeFocus = true)
            HorizontalDivider(color = MaterialTheme.colorScheme.outline)
        }
    }
}

/**
 * The options besides the pick: two share a row where both labels fit on one line there; a longer
 * one, or one with more to say than its label (not [bare]), has a row of its own and wraps. [pencil]: the way to one's own words at the end of the last.
 */
@Composable
private fun Others(bare: (BoardOption) -> Boolean, others: List<BoardOption>, pencil: Boolean, onWrite: () -> Unit, option: @Composable (BoardOption, Modifier) -> Unit) {
    val measurer = rememberTextMeasurer()
    val style = optionStyle()
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val whole = with(LocalDensity.current) { (maxWidth - if (pencil) PencilWidth + Spacing.s else 0.dp).roundToPx() }
        val gap = with(LocalDensity.current) { Spacing.s.roundToPx() }
        val sides = with(LocalDensity.current) { (CentredSides * 2).roundToPx() }
        val rows = remember(others, others.map(bare), whole, style) {
            fun short(o: BoardOption) = bare(o) && measurer.measure(o.label, style).size.width <= (whole - gap) / 2 - sides
            val out = mutableListOf<List<BoardOption>>()
            for (o in others) {
                val last = out.lastOrNull()?.singleOrNull()
                if (last != null && short(last) && short(o)) out[out.lastIndex] = listOf(last, o) else out += listOf(o)
            }
            out.toList()
        }
        Column(verticalArrangement = Arrangement.spacedBy(Spacing.s)) {
            rows.ifEmpty { listOf(emptyList()) }.forEachIndexed { i, row ->
                Row(Modifier.fillMaxWidth().height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(Spacing.s)) {
                    row.forEach { option(it, Modifier.weight(1f).fillMaxHeight()) }
                    if (pencil && i == maxOf(rows.lastIndex, 0)) {
                        Pencil(onWrite)
                    }
                }
            }
        }
    }
}

/** The way to one's own words where the field isn't shown yet. */
@Composable
private fun Pencil(onClick: () -> Unit) = Surface(
    onClick = onClick,
    shape = OptionShape,
    color = Color.Transparent,
    border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
    modifier = Modifier.heightIn(min = 48.dp).width(PencilWidth).fillMaxHeight(),
) {
    Box(contentAlignment = Alignment.Center) { Icon(Icons.Default.Edit, "In my own words", Modifier.size(20.dp)) }
}

private val PencilWidth = 56.dp
private val OptionSides = 18.dp
private val CentredSides = 10.dp

@Composable
private fun optionStyle() = MaterialTheme.typography.bodyLarge.copy(fontWeight = FontWeight.Medium)

private val OptionShape = RoundedCornerShape(24.dp)

/** One option: its whole label, however long. */
@Composable
private fun Option(
    o: BoardOption,
    enabled: Boolean,
    filled: Boolean,
    /** It is what they answered; [went]: and the session has that. */
    marked: Boolean,
    modifier: Modifier = Modifier,
    went: Boolean = false,
    tag: String? = null,
    /** What it sends, when the label doesn't tell. */
    sends: String? = null,
    /** Which way it goes, when that isn't the usual one. */
    note: String? = null,
    onClick: () -> Unit,
) {
    val c = MaterialTheme.colorScheme
    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = OptionShape,
        color = if (!filled) Color.Transparent else if (enabled) c.primary else c.surfaceContainerHighest,
        contentColor = (if (filled && enabled) c.onPrimary else c.onSurface).copy(alpha = if (enabled) 1f else 0.5f),
        border = if (marked) BorderStroke(2.dp, if (went) c.onSurface else c.error) else if (filled) null else BorderStroke(1.dp, c.outline),
        modifier = modifier.heightIn(min = 48.dp),
    ) {
        val centred = tag == null && sends == null && note == null
        Column(
            Modifier.padding(horizontal = if (centred) CentredSides else OptionSides, vertical = 10.dp),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = if (centred) Alignment.CenterHorizontally else Alignment.Start,
        ) {
            val label = @Composable { m: Modifier ->
                Text(o.label, m, style = MaterialTheme.typography.bodyLarge, fontWeight = if (filled) FontWeight.SemiBold else FontWeight.Medium, textAlign = if (centred) TextAlign.Center else null)
            }
            if (tag == null) {
                label(Modifier)
            } else {
                // Beside the label, or under it where that leaves the label too little.
                FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, itemVerticalAlignment = Alignment.CenterVertically) {
                    label(Modifier.padding(end = Spacing.m))
                    Text(tag, style = MaterialTheme.typography.labelMedium)
                }
            }
            if (sends != null) Text("Sends “$sends”", style = MaterialTheme.typography.bodyMedium)
            if (note != null) Text(note, style = MaterialTheme.typography.bodyMedium)
        }
    }
}

/** The owner's own answer: kept as it is typed, and until the session is known to have it. */
@Composable
internal fun OwnWords(ui: BoardUi, item: BoardItem, q: BoardQuestion, actions: AnswerActions, focus: ComposerFocus, takeFocus: Boolean, modifier: Modifier = Modifier) {
    // Each question's own ([questionKey]), also after the app was stopped: never another one's words.
    var text by rememberSaveable(stateSaver = TextFieldValue.Saver) {
        mutableStateOf(actions.words(q).let { TextFieldValue(it, TextRange(it.length)) })
    }
    if (takeFocus) LaunchedEffect(Unit) { focus.request() }
    val through = ui.through(text.text)
    Column(modifier) {
        Row(verticalAlignment = Alignment.Bottom) {
            BasicTextField(
                value = text,
                onValueChange = {
                    if (it.text != text.text) actions.onType(q, it.text)
                    text = it
                },
                textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
                cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                modifier = Modifier.weight(1f).heightIn(min = 48.dp, max = windowShare(0.35f, max = Dp.Infinity, min = 72.dp)).composerFocus(focus).testTag(OWN_WORDS),
                decorationBox = { inner ->
                    Box(Modifier.padding(end = Spacing.m).padding(vertical = Spacing.m), contentAlignment = Alignment.CenterStart) {
                        if (text.text.isEmpty()) Text(item.need?.let { if (it.need is dev.pooltime.core.needs.Need.Plan) "No, change this…" else "Reply to ${it.name}…" } ?: "In my own words…", style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        inner()
                    }
                },
            )
            if (text.text.isNotBlank()) {
                FilledIconButton(
                    onClick = {
                        if (actions.onSay(q, text.text)) focus.release()
                    },
                    enabled = !ui.offline && !(ui.away && through),
                    modifier = Modifier.padding(vertical = Spacing.xs).size(40.dp),
                ) { Icon(Icons.Default.Send, "Send", Modifier.size(20.dp)) }
            }
        }
        // A session that asked in its text gets the words alone.
        (if (through) throughLine(item, ui.name) else q.sendsBefore?.takeIf { ui.said == null }?.let { "Sends “$it” and then your words" })?.let {
            Text(
                it,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(bottom = Spacing.s),
            )
        }
    }
}

/** In place of the answers: how the one given stands, for a question that needs none now. */
@Composable
private fun StandPanel(ui: BoardUi, item: BoardItem, actions: AnswerActions) {
    val a = item.answer
    val now = rememberNow(a?.step == AnswerStep.Holding)
    Column(
        Modifier.fillMaxWidth().heightIn(max = windowShare(0.5f, max = Dp.Infinity, min = 140.dp)).verticalScroll(rememberScrollState())
            .padding(horizontal = Spacing.edge, vertical = Spacing.m),
        verticalArrangement = Arrangement.spacedBy(Spacing.s),
    ) {
        Text(standLine(item, ui.name, now).orEmpty(), style = MaterialTheme.typography.bodyLarge, modifier = Modifier.testTag(STAND))
        (a?.to?.words ?: item.unsent?.words ?: item.question?.answer?.takeIf { it.length > 48 })?.let { Quote(it) }
        when {
            a?.step == AnswerStep.Holding -> TextButton(onClick = actions.onUndo, modifier = Modifier.align(Alignment.End)) { Text("Undo") }
            // Its question went, and nobody can say whether it arrived.
            a?.step == AnswerStep.Unsure -> TextButton(onClick = { actions.onForget(item.id) }, modifier = Modifier.align(Alignment.End)) { Text("Dismiss") }
            a?.rest == true && item.question != null -> TextButton(onClick = { actions.onTakeBack(item.id) }, modifier = Modifier.align(Alignment.End)) { Text("Undo") }
            a?.step == AnswerStep.NotSeen || a?.step == AnswerStep.AtMachine || slow(a, now) -> Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(Spacing.s, Alignment.End)) {
                TextButton(onClick = actions.onOpenChat) { Text("Open chat") }
                // Never for one that the session has: it would get it twice.
                if (a?.mayGoAgain == true) OutlinedButton(onClick = { actions.onAgain(item.id) }, enabled = !ui.offline) { Text("Send again") }
            }
            item.unsent != null -> Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(Spacing.s, Alignment.End)) {
                val u = item.unsent!!
                TextButton(onClick = { actions.onDiscard(u) }) { Text("Discard") }
                OutlinedButton(onClick = { actions.onToChat(u) }) { Text("Put in chat") }
            }
        }
    }
}

/** Words as said, with a rule beside them. */
@Composable
internal fun Quote(text: String, modifier: Modifier = Modifier, maxLines: Int = Int.MAX_VALUE, onCut: ((Boolean) -> Unit)? = null) {
    val rule = MaterialTheme.colorScheme.outlineVariant
    Text(
        text,
        style = MaterialTheme.typography.bodyLarge,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = maxLines,
        overflow = TextOverflow.Ellipsis,
        onTextLayout = { onCut?.invoke(it.hasVisualOverflow) },
        modifier = modifier.fillMaxWidth().leadingRule(rule),
    )
}

/**
 * What became of answers to other questions than the one shown, and of a question that went: one line
 * at a time, the one with something to do first. [heldOnly]: only an answer that can still be taken
 * back, which can't wait until the keyboard is gone.
 */
@Composable
fun NewsBars(ui: BoardUi, actions: AnswerActions, modifier: Modifier = Modifier, heldOnly: Boolean = false) {
    val held = ui.holding?.takeIf { it.id != ui.current?.id }
    val failed = ui.failedElsewhere.takeIf { !heldOnly }
    val notice = ui.notice.takeIf { !heldOnly }
    // Not for the moment in which it goes.
    val waiting = ui.waitingElsewhere.takeIf { !heldOnly }
    val stays by produceState(false, waiting?.id) {
        value = false
        delay(WAITS_MS)
        value = true
    }
    when {
        held != null -> {
            val a = held.answer!!
            val now = rememberNow(counting = true)
            Bar(modifier.testTag(HOLD_BAR), spoken = false) {
                CircularProgressIndicator(
                    progress = { ((a.at - now).toFloat() / held.holds).coerceIn(0f, 1f) },
                    modifier = Modifier.size(18.dp),
                    strokeWidth = 2.5.dp,
                    trackColor = Color.Transparent,
                )
                // Read out once, not each second.
                BarText(standLine(held, ui.name, now).orEmpty(), spoken = if (a.why != null) null else "${quoted(a.label)} goes to ${goesTo(held, ui.name)} in ${held.holds / 1000} seconds")
                TextButton(onClick = actions.onUndo) { Text("Undo", maxLines = 1) }
            }
        }
        failed != null -> Bar(modifier.testTag(FAILED_BAR)) {
            BarText(standLine(failed, ui.name, nowMs()).orEmpty(), MaterialTheme.colorScheme.error)
            TextButton(onClick = { actions.onSelect(failed.id) }) { Text("Show", maxLines = 1) }
        }
        waiting != null && stays -> Bar(modifier.testTag(WAITING_BAR)) {
            BarText(standLine(waiting, ui.name, nowMs()).orEmpty())
            TextButton(onClick = { actions.onSelect(waiting.id) }) { Text("Show", maxLines = 1) }
        }
        notice != null -> Bar(modifier.testTag(NOTICE_BAR)) {
            BarText(notice)
            IconButton(onClick = actions.onNoticed) { Icon(Icons.Default.Close, "Dismiss", Modifier.size(20.dp)) }
        }
    }
}

@Composable
private fun Bar(modifier: Modifier, spoken: Boolean = true, content: @Composable RowScope.() -> Unit) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.medium,
        modifier = modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal)).padding(horizontal = Spacing.m, vertical = Spacing.xs).then(if (spoken) Modifier.semantics { liveRegion = LiveRegionMode.Polite } else Modifier),
    ) {
        Row(Modifier.heightIn(min = 48.dp).padding(start = Spacing.m, end = Spacing.xs), verticalAlignment = Alignment.CenterVertically, content = content)
    }
}

@Composable
private fun RowScope.BarText(text: String, color: Color = Color.Unspecified, spoken: String? = null) =
    Text(text, (if (spoken == null) Modifier else Modifier.clearAndSetSemantics {
        contentDescription = spoken
        liveRegion = LiveRegionMode.Polite
    }).weight(1f).padding(horizontal = Spacing.m, vertical = Spacing.xs), color = color, style = MaterialTheme.typography.bodyMedium, maxLines = 3, overflow = TextOverflow.Ellipsis)
