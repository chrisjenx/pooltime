package dev.pooltime.ui.screens.prompt

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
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
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import dev.pooltime.core.prompt.LeftWords
import dev.pooltime.core.prompt.PromptItem
import dev.pooltime.core.prompt.PromptStep
import dev.pooltime.core.prompt.Prompts
import dev.pooltime.core.prompt.SessionPrompts
import dev.pooltime.core.prompt.allowLabel
import dev.pooltime.core.prompt.codePoints
import dev.pooltime.core.prompt.deleteLines
import dev.pooltime.core.prompt.folderLine
import dev.pooltime.core.prompt.gapLine
import dev.pooltime.core.prompt.outcomeOf
import dev.pooltime.core.prompt.linesOf
import dev.pooltime.core.prompt.plainly
import dev.pooltime.core.prompt.readLabel
import dev.pooltime.core.prompt.spoken
import dev.pooltime.core.prompt.straight
import dev.pooltime.core.prompt.takenLine
import dev.pooltime.core.prompt.wants
import dev.pooltime.core.proto.FleetSession
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.components.Haptics
import dev.pooltime.ui.components.LocalPromptGuard
import dev.pooltime.ui.components.composerFocus
import dev.pooltime.ui.components.saysPrompt
import dev.pooltime.ui.components.windowShare
import dev.pooltime.ui.screens.board.Quote
import dev.pooltime.ui.screens.transcript.AskPanel
import dev.pooltime.ui.screens.transcript.FoldedRow
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing

/** Test tags of a prompt's panel in its session, its choices, Allow among them, the words for a Deny, and what became of an answer. */
const val PROMPT_PANEL = "prompt-panel"
const val PROMPT_ANSWERS = "prompt-answers"
const val PROMPT_ALLOW = "prompt-allow"
const val PROMPT_WORDS = "prompt-words"
const val PROMPT_OUTCOME = "prompt-outcome"
const val PROMPT_TAKEN = "prompt-taken"

/** An open prompt's panel needs at least this much, or little of the call shows over its choices. */
internal val PROMPT_LEAST = 220.dp

/** So much of what a prompt asks shows at least, whatever stands over it: on For you, and in the session over its choices. Where the window allows it, more for large text. */
internal val CALL_LEAST = 72.dp
private val PANEL_CALL_LEAST = 56.dp

/** What the bars at the top leave of the window for a panel at its bottom. */
internal val LocalBarRoom = compositionLocalOf { Dp.Infinity }

/** The permission prompts of [session], as a screen shows and answers them. */
class PromptDesk(
    private val store: Prompts,
    val session: FleetSession,
    val ui: SessionPrompts,
    /** The folder that the screen's bar names. */
    private val folder: String,
    val haptics: Haptics,
    /** To the session itself; null where that is on screen. */
    val onOpenSession: (() -> Unit)?,
    /** Puts words into the session's message; null where that isn't on screen. */
    private val putInChat: ((String) -> Unit)?,
) {
    private val id get() = session.sessionId

    fun shown(x: PromptItem, screen: Any) = store.shown(id, x.id, x.digest, screen)
    fun hidden(screen: Any) = store.hidden(id, screen)
    fun saw(x: PromptItem, parts: Collection<Long>, all: Collection<Long>) = store.saw(id, x.id, x.digest, parts, all)
    fun allow(x: PromptItem) {
        if (store.allow(id, x.id, x.digest)) haptics.confirm()
    }
    fun deny(x: PromptItem, words: String): Boolean = store.deny(id, x.id, x.digest, words).also { if (it) haptics.confirm() }
    fun type(x: PromptItem, words: String) = store.type(id, x.id, words)
    fun close(x: PromptItem?) = store.close(id, x?.id)
    fun retry() = store.retry(id)
    fun toChat(x: PromptItem?, words: String): (() -> Unit)? = putInChat?.let { put -> { put(words); close(x) } }

    /** What is said of where [x] is made; null when that goes without saying. */
    fun where(x: PromptItem): String? = folderLine(x.prompt, session, folder)

    /** What there is to say of [x]; its row counts only while it is current. */
    fun outcome(x: PromptItem): String? = outcomeOf(x, session.machine, session.takeIf { !ui.offline })
}

/**
 * In its session, in the composer's place: the whole of the prompt over its choices, folding to one
 * line ([fold]). [onNeeds]: the height it needs to show some of the call over all of its choices.
 */
@Composable
fun PromptPanel(desk: PromptDesk, focus: ComposerFocus, now: Long, fold: MutableState<Boolean>, onNeeds: (Dp) -> Unit = {}) {
    val x = desk.ui.first
    if (x == null) return AskPanel(Modifier.testTag(PROMPT_PANEL)) { NoPrompt(desk) }
    val tool = straight(plainly(x.prompt.tool))
    AskPanel(Modifier.testTag(PROMPT_PANEL)) {
        // One that is over is a line, whatever it asked.
        if (x.step == PromptStep.Over) return@AskPanel key(x.id, x.digest) { PromptAnswers(desk, x, focus) }
        if (fold.value) {
            FoldedRow("Claude Code asks", tool, "Show what it asks") { fold.value = false }
            return@AskPanel
        }
        key(x.id, x.digest) {
            val accent = LocalStatusColors.current.needsInput
            val density = LocalDensity.current
            var head by remember { mutableIntStateOf(0) }
            var choices by remember { mutableIntStateOf(0) }
            val needs = with(density) { (head + choices).toDp() + PANEL_CALL_LEAST * fontScale }
            SideEffect { if (head > 0 && choices > 0) onNeeds(maxOf(needs, PROMPT_LEAST)) }
            // Never more than this much of the screen: past it the text scrolls, the choices stay.
            Column(Modifier.heightIn(max = windowShare(0.72f, max = Dp.Infinity, min = maxOf(needs, PROMPT_LEAST)))) {
                Row(Modifier.onSizeChanged { head = it.height }.saysPrompt().fillMaxWidth().heightIn(min = 44.dp).padding(start = Spacing.edge, end = Spacing.xs), verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        buildAnnotatedString {
                            withStyle(SpanStyle(color = accent, fontWeight = FontWeight.SemiBold)) { append("Claude Code asks") }
                            append(" · ")
                            withStyle(if ("tool" in x.prompt.oddIn) SpanStyle(background = accent.copy(alpha = 0.28f), fontWeight = FontWeight.Bold) else SpanStyle()) { append(tool) }
                            if (desk.ui.items.size > 1) append(" · 1 of ${desk.ui.items.size}")
                        },
                        style = MaterialTheme.typography.labelLarge,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.weight(1f),
                    )
                    IconButton(onClick = { fold.value = true }) { Icon(Icons.Default.KeyboardArrowDown, "Hide", tint = accent) }
                }
                PromptText(x.prompt, title = false, desk.where(x), now, { parts, all -> desk.saw(x, parts, all) }, Modifier.weight(1f, fill = false).padding(horizontal = 14.dp))
                Box(Modifier.onSizeChanged { choices = it.height }) { PromptAnswers(desk, x, focus) }
            }
        }
    }
}

/** On an assistant's For you, in the room over the choices. */
@Composable
fun PromptBody(desk: PromptDesk, now: Long, modifier: Modifier = Modifier) {
    val x = desk.ui.first
    if (x == null || x.step == PromptStep.Over) return Column(modifier.fillMaxWidth().padding(horizontal = Spacing.edge)) {
        val what = x?.prompt?.let { straight(wants(it)) }
        Text(
            if (what != null) "Wanted to $what" else if (desk.ui.stands) "Asks for a permission" else "Asked for a permission",
            style = MaterialTheme.typography.bodyLarge, color = if (x == null && desk.ui.stands) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    key(x.id, x.digest) {
        PromptText(
            x.prompt, title = true, desk.where(x), now, { parts, all -> desk.saw(x, parts, all) }, modifier,
            padding = androidx.compose.foundation.layout.PaddingValues(start = Spacing.edge, end = Spacing.edge, top = Spacing.xs, bottom = Spacing.l),
        )
    }
}

/** On an assistant's For you, at the bottom: what can be done about the prompt shown. */
@Composable
fun PromptChoices(desk: PromptDesk, focus: ComposerFocus) {
    val x = desk.ui.first ?: return NoPrompt(desk)
    key(x.id, x.digest) { PromptAnswers(desk, x, focus) }
}

/** It stands at a prompt that can't be shown here, or did when words were typed for it. */
@Composable
private fun NoPrompt(desk: PromptDesk) {
    val ui = desk.ui
    val left = ui.left
    Column(Modifier.fillMaxWidth().heightIn(max = windowShare(0.5f, max = Dp.Infinity, min = 140.dp)).verticalScroll(rememberScrollState()).padding(horizontal = 14.dp, vertical = Spacing.s).testTag(PROMPT_ANSWERS), verticalArrangement = Arrangement.spacedBy(Spacing.xs)) {
        when {
            left != null -> {
                OutcomeRow(if (left.sent) "Your Deny with these words may have arrived." else "Not sent: that prompt no longer waits here.", Tone.Neither)
                WordsLeft(left, desk)
            }
            !ui.here -> OutcomeRow(if (desk.onOpenSession != null) "Answer it at a terminal." else "Asks for a permission: answer it at a terminal.", Tone.Neither) {
                desk.onOpenSession?.let { TextButton(onClick = it) { Text("Open the session") } }
            }
            ui.failed -> OutcomeRow("Couldn’t read what it asks.", Tone.Neither) { TextButton(onClick = desk::retry) { Text("Try again") } }
            ui.offline -> OutcomeRow("Asks for a permission. No connection.", Tone.Neither)
            else -> OutcomeRow("Reading what it asks…", Tone.Busy)
        }
    }
}

@Composable
private fun WordsLeft(left: LeftWords, desk: PromptDesk) = WordsBack(null, left.words, desk)

/** Words that went nowhere: to the chat, or away. */
@Composable
private fun WordsBack(x: PromptItem?, words: String, desk: PromptDesk) {
    Column(Modifier.fillMaxWidth()) {
        Quote(words)
        Row(Modifier.align(Alignment.End)) {
            TextButton(onClick = { desk.close(x) }) { Text("Discard") }
            val put = desk.toChat(x, words)
            if (put != null) TextButton(onClick = put) { Text("Put in chat") }
            else desk.onOpenSession?.let { TextButton(onClick = it) { Text("Open the session") } }
        }
    }
}

@Composable
private fun PromptAnswers(desk: PromptDesk, x: PromptItem, focus: ComposerFocus) {
    // From here on it is on screen, under a finger that may be meant for something else.
    var turns by remember { mutableStateOf(0) }
    // The same prompt may be on another screen that is just coming or going.
    val screen = remember { Any() }
    DisposableEffect(turns) {
        desk.shown(x, screen)
        onDispose { desk.hidden(screen) }
    }
    var writing by rememberSaveable { mutableStateOf(x.words.isNotEmpty()) }
    var early by remember { mutableStateOf(false) }
    val outcome = desk.outcome(x)
    Column(
        Modifier.fillMaxWidth().padding(horizontal = 14.dp).padding(top = Spacing.s, bottom = Spacing.s).testTag(PROMPT_ANSWERS),
        verticalArrangement = Arrangement.spacedBy(Spacing.s),
    ) {
        when (x.step) {
            PromptStep.Sending, PromptStep.Checking -> outcome?.let { OutcomeRow(it, Tone.Busy) }
            PromptStep.Over -> {
                OutcomeRow(outcome.orEmpty(), Tone.Neither) {
                    if (x.words.isBlank()) {
                        if (desk.ui.items.size > 1 || desk.onOpenSession != null) TextButton(onClick = { desk.close(x) }) { Text("Next") }
                        else IconButton(onClick = { desk.close(x) }) { Icon(Icons.Default.Close, "Close", Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant) }
                    }
                }
                if (x.words.isNotBlank()) WordsBack(x, x.words, desk)
            }
            PromptStep.Open -> {
                outcome?.let { OutcomeRow(it, Tone.Neither) }
                gapLine(x.prompt)?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = LocalStatusColors.current.needsInput, modifier = Modifier.padding(horizontal = Spacing.xxs)) }
                if (writing) {
                    DenyWords(desk, x, focus) {
                        writing = false
                        // Other choices are under the finger now.
                        turns++
                    }
                } else {
                    Choices(desk, x, onEarly = { early = it })
                    if (early) Text("Nothing sent: hold until the bar is full.", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(horizontal = Spacing.xxs).semantics { liveRegion = LiveRegionMode.Polite })
                    WriteRow { writing = true }
                }
            }
        }
    }
}

/** Deny and, only where it may be, Allow. What can't be allowed from here has the way to the session, where that isn't on screen. */
@Composable
private fun Choices(desk: PromptDesk, x: PromptItem, onEarly: (Boolean) -> Unit) {
    val p = x.prompt
    val on = x.ready && desk.ui.here && !desk.ui.offline
    // Something floats over what it asks.
    val covered = LocalPromptGuard.current.covered
    val lines = remember(p) { p.input.map(::linesOf) }
    val where = desk.where(x)
    // The folder may be said only since all the rest was read.
    val read = x.readAll && (where == null || x.saw(FOLDER_PART))
    Row(Modifier.fillMaxWidth().height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        PlainButton("Deny", on, Modifier.weight(3f).fillMaxHeight()) { desk.deny(x, "") }
        if (p.allowable) {
            HoldButton(
                label = when {
                    desk.ui.offline -> "No connection"
                    covered -> "A message covers it"
                    !read -> readLabel(p, lines, x::saw)
                    else -> allowLabel(p)
                },
                spoken = remember(p, where) { spoken(p, where) },
                enabled = on && read && !covered,
                danger = deleteLines(p).isNotEmpty(),
                onHeld = { onEarly(false); desk.allow(x) },
                onShort = { onEarly(true) },
                modifier = Modifier.weight(7f).fillMaxHeight().testTag(PROMPT_ALLOW),
            )
        } else desk.onOpenSession?.let { PlainButton("Open the session", true, Modifier.weight(7f).fillMaxHeight(), it) }
    }
}

@Composable
private fun PlainButton(label: String, enabled: Boolean, modifier: Modifier = Modifier, onClick: () -> Unit) {
    val c = MaterialTheme.colorScheme
    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = ButtonShape,
        color = if (enabled) Color.Transparent else c.surfaceContainerHighest,
        contentColor = if (enabled) c.onSurface else c.onSurfaceVariant,
        border = if (enabled) BorderStroke(1.dp, c.outline) else null,
        modifier = modifier.heightIn(min = 52.dp),
    ) {
        Box(Modifier.padding(horizontal = 10.dp, vertical = 10.dp), contentAlignment = Alignment.Center) {
            Text(label, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center)
        }
    }
}

/** The way to a few words for the session; the field takes the place of the choices. */
@Composable
private fun WriteRow(onClick: () -> Unit) {
    Column(Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick)) {
        Row(Modifier.heightIn(min = 48.dp).padding(horizontal = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Icon(Icons.Default.Edit, null, Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
            Text("Deny with a few words…", style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.padding(horizontal = Spacing.m))
        }
        HorizontalDivider(color = MaterialTheme.colorScheme.outline)
    }
}

/** Words for the session, and Deny with them. While this is up there is no Allow. */
@Composable
private fun DenyWords(desk: PromptDesk, x: PromptItem, focus: ComposerFocus, onBack: () -> Unit) {
    // What is typed lives in the store and its draft: the session's words must not be lost with this screen.
    var text by remember { mutableStateOf(TextFieldValue(x.words, TextRange(x.words.length))) }
    val c = MaterialTheme.colorScheme
    var had by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { focus.request() }
    // The keyboard was put away with nothing typed: the choices are back.
    LaunchedEffect(focus.focused) {
        if (focus.focused) had = true else if (had && text.text.isBlank()) onBack()
    }
    val length = codePoints(text.text.trim()).size
    val long = length > Prompts.MAX_WORDS
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Column {
            Row(verticalAlignment = Alignment.CenterVertically) {
                BasicTextField(
                    value = text,
                    onValueChange = {
                        if (it.text != text.text) desk.type(x, it.text)
                        text = it
                    },
                    textStyle = MaterialTheme.typography.bodyLarge.copy(color = c.onSurface),
                    cursorBrush = SolidColor(c.primary),
                    keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                    modifier = Modifier.weight(1f).heightIn(min = 48.dp, max = windowShare(0.3f, max = Dp.Infinity, min = 72.dp)).composerFocus(focus).testTag(PROMPT_WORDS),
                    decorationBox = { inner ->
                        Box(Modifier.padding(horizontal = Spacing.xs, vertical = Spacing.m), contentAlignment = Alignment.CenterStart) {
                            if (text.text.isEmpty()) Text("Why not, in a few words", style = MaterialTheme.typography.bodyLarge, color = c.onSurfaceVariant)
                            inner()
                        }
                    },
                )
                IconButton(onClick = {
                    desk.type(x, "")
                    focus.release()
                    onBack()
                }) { Icon(Icons.Default.Close, if (text.text.isBlank()) "Back to the choices" else "Drop these words", Modifier.size(20.dp), tint = c.onSurfaceVariant) }
            }
            HorizontalDivider(thickness = if (focus.focused) 2.dp else 1.dp, color = if (long) c.error else if (focus.focused) c.primary else c.outline)
        }
        if (long) Text("$length of ${Prompts.MAX_WORDS} characters: too long to send", style = MaterialTheme.typography.bodyMedium, color = c.error)
        PlainButton(if (desk.ui.offline) "No connection" else "Deny with these words", x.ready && desk.ui.here && !desk.ui.offline && text.text.isNotBlank() && !long, Modifier.fillMaxWidth()) {
            if (desk.deny(x, text.text)) focus.release()
        }
    }
}

private enum class Tone { Good, Neither, Busy }

/** What became of it, in a line, and what can be done about that. */
@Composable
private fun OutcomeRow(text: String, tone: Tone, modifier: Modifier = Modifier, action: @Composable () -> Unit = {}) {
    val c = MaterialTheme.colorScheme
    val good = LocalStatusColors.current.done
    Row(modifier.fillMaxWidth().heightIn(min = 40.dp).semantics { liveRegion = LiveRegionMode.Polite }.testTag(PROMPT_OUTCOME), verticalAlignment = Alignment.CenterVertically) {
        when (tone) {
            Tone.Busy -> CircularProgressIndicator(Modifier.padding(horizontal = 3.dp).size(18.dp), strokeWidth = 2.dp)
            Tone.Good -> Box(Modifier.size(24.dp).clip(CircleShape).background(good.copy(alpha = 0.14f)), contentAlignment = Alignment.Center) { Icon(Icons.Default.Check, null, Modifier.size(16.dp), tint = good) }
            Tone.Neither -> Box(Modifier.size(24.dp).clip(CircleShape).background(c.surfaceContainerHighest), contentAlignment = Alignment.Center) { Box(Modifier.width(10.dp).height(2.dp).background(c.onSurfaceVariant)) }
        }
        Spacer(Modifier.width(10.dp))
        Text(text, style = MaterialTheme.typography.bodyLarge, modifier = Modifier.weight(1f))
        action()
    }
}

/** The answer that a session just took, over whatever comes next; gone by itself after a while. [named]: that session isn't the one on screen. */
@Composable
fun TakenBar(s: FleetSession, prompts: SessionPrompts, named: Boolean, modifier: Modifier = Modifier) {
    val taken = prompts.taken ?: return
    Surface(
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        shape = MaterialTheme.shapes.medium,
        modifier = modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal)).padding(horizontal = Spacing.m, vertical = Spacing.xs).testTag(PROMPT_TAKEN),
    ) {
        OutcomeRow(takenLine(taken, if (named) s.name.ifBlank { "The session" } else null, s.takeIf { !prompts.offline }), Tone.Good, Modifier.padding(horizontal = Spacing.m))
    }
}
