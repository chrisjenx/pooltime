package dev.pooltime.ui.screens.transcript

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import kotlinx.coroutines.delay
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.Role
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.hideFromAccessibility
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.onLongClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.coerceAtMost
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.pooltime.core.outbox.Delivery
import dev.pooltime.core.outbox.HeldBy
import dev.pooltime.core.outbox.WaitsOn
import dev.pooltime.core.outbox.Why
import dev.pooltime.core.outbox.stuck
import dev.pooltime.core.transcript.Item
import dev.pooltime.core.transcript.KeptUi
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.components.OfflineGlyph
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import kotlin.math.roundToInt

/** What can be done with a kept message, by its id. */
class KeptActions(
    val onAgain: (String) -> Unit,
    val onEdit: (String) -> Unit,
    val onDelete: (String) -> Unit,
    /** Shows the question a message waits for; null when none is open here. */
    val onQuestion: (() -> Unit)? = null,
    val onHold: () -> Unit = {},
    val onCopied: () -> Unit = {},
    /** Send what waits for a question: as the answer to it, or as none. */
    val onHeld: (String, Boolean) -> Unit = { _, _ -> },
)

/** Set by the session screen; null elsewhere (kept messages then offer nothing). */
val LocalKeptActions = compositionLocalOf<KeptActions?> { null }

/** Test tags: a kept message's bubble, and the line under it. */
const val KEPT_BUBBLE = "kept-bubble"
const val KEPT_LINE = "kept-line"

/** Whose move it is: nobody's (the app sees to it), the owner's, or it failed for good. */
private enum class Tone { Calm, Yours, Failed }

/**
 * What the line under a kept message says: first whether it arrived, then why not or what comes
 * next. [KeptUi.count] messages at the same point share one line.
 */
fun keptWords(k: KeptUi): Pair<String, String?> {
    val many = k.count > 1
    val it = if (many) "them" else "it"
    val sends = if (many) "send" else "sends"
    val notYet = if (many) "${k.count} messages not sent yet" else "Not sent yet"
    val sent = if (many) "${k.count} messages sent" else "Sent"
    val machine = k.machine.ifEmpty { "the machine" }
    return when (val d = k.delivery) {
        Delivery.Sending -> "Sending…" to null
        is Delivery.Waiting -> (if (d.maybe) (if (many) "${k.count} messages not confirmed yet" else "Not confirmed yet") else notYet) to when (val on = d.on) {
            WaitsOn.Connection -> "no connection, $sends when you're back online"
            is WaitsOn.Machine -> "$sends when ${on.name} is back online"
            is WaitsOn.Question -> {
                val asks = on.text?.let(::cutQuestion)
                when {
                    on.refused -> "Claude would take $it as your answer to ${asks ?: "its open question"}"
                    asks == null -> "$sends after you answer Claude's question"
                    else -> "$sends after you answer $asks"
                }
            }
            WaitsOn.Conversation -> "$sends once this conversation shows its question is still open"
            WaitsOn.Board -> "$sends once the list of questions is seen to ask this still"
            WaitsOn.Turn -> if (many) "send after the message before them" else "sends after the message before it"
            is WaitsOn.Access -> on.why.trim().trimEnd('.')
            is WaitsOn.Another -> "${on.why ?: "couldn't reach $machine"}, trying again"
        }
        // Its machine keeps it for a session that did not start: that one doesn't have it.
        is Delivery.Held -> (if (d.by is HeldBy.Machine) (if (many) "${k.count} messages not delivered yet" else "Not delivered yet") else sent) to when (val by = d.by) {
            HeldBy.Work -> "Claude reads $it at its next step"
            HeldBy.Question -> "Claude reads $it after you answer its question"
            is HeldBy.Approval -> if (by.here) "Claude reads $it once you allow or deny what it asks" else by.needs?.takeIf { n -> n.isNotBlank() }?.let { n -> "Claude reads $it after you answer in a terminal: “$n”" }
                ?: "Claude is waiting for you in a terminal first"
            is HeldBy.Machine -> by.why.trim().trimEnd('.')
            HeldBy.Start -> null
        }
        is Delivery.Refused -> "Not delivered" to when (val why = d.why) {
            Why.Gone -> "this session was removed"
            Why.QuestionOver -> "that question was already answered"
            Why.NotAsked -> "that question is no longer asked"
            is Why.Said -> why.text.trim().trimEnd('.').ifEmpty { "this session can't take it" }
        }
        is Delivery.Unsure -> "Can't tell if it arrived" to if (d.gone) "this session was removed" else (d.why?.let { w -> "$w; " }.orEmpty() + "not sent again, so Claude doesn't get it twice")
        Delivery.NotSeen -> "Sent, but it never showed up here" to if (k.command) "a command may leave nothing to show" else "Claude may have missed it"
        Delivery.Ended -> "Sent" to "this session was removed before it showed up here"
    }
}

/** A question in the line under a message, in quotes: where it is long, the sentence that asks, cut between words. */
private fun cutQuestion(text: String): String {
    val one = text.trim().replace(Regex("""\s+"""), " ")
    val asks = if (one.length <= QUESTION_MAX) one else one.split(Regex("""(?<=[.!?:])\s""")).lastOrNull { it.endsWith("?") } ?: one
    return "“" + (if (asks.length <= QUESTION_MAX) asks else asks.take(QUESTION_MAX - 1).substringBeforeLast(' ') + "…") + "”"
}

private const val QUESTION_MAX = 60

private fun toneOf(d: Delivery): Tone = when (d) {
    is Delivery.Refused -> Tone.Failed
    is Delivery.Unsure, Delivery.NotSeen -> Tone.Yours
    is Delivery.Waiting -> if (d.on is WaitsOn.Question) Tone.Yours else Tone.Calm
    is Delivery.Held -> if (d.by == HeldBy.Question || d.by is HeldBy.Approval || d.by is HeldBy.Machine) Tone.Yours else Tone.Calm
    else -> Tone.Calm
}

/**
 * One thing to do with the message: its words, and whether it destroys something. A [late] one takes no tap for its
 * first second: it comes where another button was.
 */
private class Act(val label: String, val destroys: Boolean = false, val enabled: Boolean = true, val late: Boolean = false, /** What it acts on, where its words don't say. */ val on: String? = null, val run: () -> Unit)

/** The buttons under a message that waits for a question. */
private fun heldActs(on: WaitsOn.Question, press: (Boolean) -> Unit): Act = when {
    on.checking -> Act("Checking…", enabled = false) {}
    on.refused || !on.guarded -> Act("Send as my answer", enabled = on.ready, late = true, on = on.text) { press(true) }
    else -> Act("Send now", enabled = on.ready) { press(false) }
}

private const val LATE_MS = 1_000L

/**
 * A message this device keeps until the conversation shows it: the owner's words in full, and under
 * the bubble where it is. What needs the owner to decide has its buttons there; the rest is quiet,
 * with a long press for what else can be done.
 */
@Composable
fun KeptBubble(item: Item.UserText, k: KeptUi, onLink: LinkHandler) {
    val actions = LocalKeptActions.current
    val clipboard = LocalClipboardManager.current
    val d = k.delivery
    val tone = toneOf(d)
    val color = when (tone) {
        Tone.Calm -> MaterialTheme.colorScheme.onSurfaceVariant
        Tone.Yours -> LocalStatusColors.current.needsInput
        Tone.Failed -> MaterialTheme.colorScheme.error
    }
    val outline = if (tone == Tone.Calm) MaterialTheme.colorScheme.primary.copy(alpha = 0.35f) else color
    val copy = Act("Copy") {
        clipboard.setText(AnnotatedString(item.text))
        actions?.onCopied?.invoke()
    }
    val delete = Act("Delete", destroys = true) { actions?.onDelete?.invoke(k.id) }
    val edit = Act(if (k.answer && d is Delivery.Waiting) "Change answer" else "Edit") { actions?.onEdit?.invoke(k.id) }
    fun again(label: String) = Act(label) { actions?.onAgain?.invoke(k.id) }
    val buttons = when {
        actions == null -> emptyList()
        // Whatever is known of the question here: its machine says whether it is open.
        d is Delivery.Waiting && d.on is WaitsOn.Question -> if (k.count == 0) emptyList() else listOf(heldActs(d.on as WaitsOn.Question) { actions.onHeld(k.id, it) })
        !d.stuck -> emptyList()
        d == Delivery.Ended || (d is Delivery.Unsure && d.gone) || (d is Delivery.Refused && d.why == Why.Gone) -> listOf(delete, copy)
        d is Delivery.Refused && d.why == Why.QuestionOver -> listOf(delete, edit, again("Send as a message"))
        // Sent as it is, it could be taken as the answer to another question by now.
        d is Delivery.Refused && d.why == Why.NotAsked -> listOf(delete, edit)
        d is Delivery.Refused -> listOf(delete, edit, again("Send again"))
        else -> listOf(delete, again("Send again"))
    }
    val menuActs = when {
        actions == null -> emptyList()
        // Now: only where nothing but the time is in the way. Edited, one that may have arrived could come twice.
        d is Delivery.Waiting -> listOfNotNull(copy, again("Send now").takeIf { d.on is WaitsOn.Another }, edit.takeIf { !d.maybe }, delete)
        d.stuck -> listOf(copy) + buttons.filter { it.label != copy.label }.reversed()
        d is Delivery.Held -> listOf(copy, delete)
        else -> listOf(copy)
    }
    val (verdict, rest) = keptWords(k)
    val said = if (rest == null) verdict else "$verdict · $rest"
    val question = actions?.onQuestion?.takeIf { d == Delivery.Held(HeldBy.Question) || (d is Delivery.Waiting && d.on is WaitsOn.Question) }
    var menu by remember { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().padding(vertical = 6.dp), horizontalAlignment = Alignment.End) {
        Box {
            Surface(
                shape = MaterialTheme.shapes.large,
                color = MaterialTheme.colorScheme.primaryContainer.copy(alpha = 0.55f),
                modifier = Modifier.widthIn(max = 340.dp).testTag(KEPT_BUBBLE)
                    .border(1.dp, outline, MaterialTheme.shapes.large)
                    .then(
                        if (menuActs.isEmpty()) Modifier
                        else Modifier.pointerInput(k.id) { detectTapGestures(onLongPress = { actions?.onHold?.invoke(); menu = true }) },
                    )
                    .semantics(mergeDescendants = true) {
                        stateDescription = "Your message: $said"
                        if (menuActs.isNotEmpty()) {
                            onLongClick("Message actions") { menu = true; true }
                            customActions = menuActs.map { a -> CustomAccessibilityAction(a.label) { a.run(); true } }
                        }
                    },
            ) {
                Column(Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) {
                    val quiet = MaterialTheme.colorScheme.onPrimaryContainer.copy(alpha = 0.7f)
                    if (k.answer) Text(if (k.plan) "Your answer to the plan" else "Your answer", style = MaterialTheme.typography.labelMedium, color = quiet)
                    if (item.text.isNotBlank()) {
                        MarkdownText(item.text, onLink, style = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onPrimaryContainer))
                    }
                    if (item.images > 0) {
                        Text(if (item.images == 1) "1 image" else "${item.images} images", style = MaterialTheme.typography.labelMedium, color = quiet)
                    }
                }
            }
            DropdownMenu(menu, { menu = false }) {
                for (a in menuActs) {
                    DropdownMenuItem(
                        text = {
                            Column {
                                Text(a.label, color = if (a.destroys) MaterialTheme.colorScheme.error else Color.Unspecified)
                                if (a.destroys && d is Delivery.Held) {
                                    Text(if (d.by is HeldBy.Machine) "Only here: its machine keeps it" else "Only here: the session has it", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                }
                            }
                        },
                        onClick = {
                            menu = false
                            a.run()
                        },
                    )
                }
            }
        }
        // How much of the height of a thing to tap the words left free: the buttons may move into it.
        var free by remember { mutableStateOf(0.dp) }
        if (k.count > 0) {
            val refused = (d as? Delivery.Waiting)?.on.let { it is WaitsOn.Question && it.refused }
            val link = MaterialTheme.colorScheme.primary
            val density = LocalDensity.current
            Row(
                Modifier.widthIn(max = 340.dp).testTag(KEPT_LINE)
                    .then(
                        if (question == null) Modifier.semantics(mergeDescendants = true) {
                            // The bubble says the same; here for what changes for the worse.
                            if (d.stuck || refused) liveRegion = LiveRegionMode.Polite else hideFromAccessibility()
                        } else Modifier.clickable(onClickLabel = "Show the question", onClick = question)
                            .then(
                                // A message that has not gone: a button by that name, as the bubble has said the sentence.
                                if (d !is Delivery.Waiting) Modifier else Modifier.clearAndSetSemantics {
                                    role = Role.Button
                                    contentDescription = if (refused) "Not sent: a question is open. Show the question" else "Show the question"
                                    if (refused) liveRegion = LiveRegionMode.Polite
                                    onClick("Show the question") { question(); true }
                                },
                            )
                            .heightIn(min = 48.dp),
                    )
                    .padding(top = Spacing.xs),
            ) {
                // Beside the first line at any font scale.
                // A line that wraps leaves room at its start: the mark moves up to its words.
                var start by remember { mutableStateOf(0f) }
                // As large as the words, up to a point.
                val markSize = with(density) { 14.sp.toDp() }.coerceAtMost(24.dp)
                val lineHeight = with(density) { MaterialTheme.typography.labelMedium.lineHeight.toDp() }
                Box(Modifier.offset { IntOffset(start.roundToInt(), 0) }.heightIn(min = lineHeight).width(markSize), contentAlignment = Alignment.Center) { Mark(d, color, markSize) }
                Spacer(Modifier.width(6.dp))
                Text(
                    buildAnnotatedString {
                        withStyle(SpanStyle(color = color, fontWeight = FontWeight.SemiBold)) { append(verdict) }
                        rest?.let { words ->
                            append(" · ")
                            val at = length
                            append(words)
                            // The question it names is what a tap shows.
                            val from = words.indexOf('“')
                            if (question != null && d is Delivery.Waiting && from >= 0) addStyle(SpanStyle(color = link), at + from, at + words.lastIndexOf('”') + 1)
                        }
                    },
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.End,
                    onTextLayout = {
                        start = it.getLineLeft(0)
                        free = with(density) { (48.dp - Spacing.xs - it.size.height.toDp()).coerceIn(0.dp, 12.dp) }
                    },
                    modifier = Modifier.weight(1f, fill = false),
                )
            }
        }
        if (buttons.isNotEmpty()) {
            // The line above keeps the height of a thing to tap: what its words don't fill is room enough.
            Box(if (question == null) Modifier else Modifier.offset(y = -free)) {
                KeptButtons(buttons, item.text.ifBlank { if (item.images == 1) "1 image" else "${item.images} images" })
            }
        }
    }
}

@Composable
private fun Mark(d: Delivery, color: Color, size: Dp) {
    val icon: ImageVector = when (d) {
        Delivery.Sending -> return CircularProgressIndicator(Modifier.size(size * 0.85f), color = color, strokeWidth = 1.5.dp)
        is Delivery.Waiting -> when (d.on) {
            is WaitsOn.Machine -> return OfflineGlyph(size = (size.value * 0.7f).toInt())
            is WaitsOn.Question -> return Dot(color, size * 0.65f)
            else -> Icons.Default.Refresh
        }
        is Delivery.Held -> if (d.by == HeldBy.Question || d.by is HeldBy.Approval) return Dot(color, size * 0.65f) else if (d.by is HeldBy.Machine) Icons.Default.Info else Icons.Default.Check
        is Delivery.Refused -> Icons.Default.Warning
        is Delivery.Unsure, Delivery.NotSeen -> Icons.Default.Info
        Delivery.Ended -> Icons.Default.Check
    }
    Icon(icon, null, Modifier.size(size), tint = color)
}

@Composable
private fun Dot(color: Color, size: Dp) = Box(Modifier.size(size).clip(CircleShape).background(color))

/** The buttons in a row that wraps; under each other where a large font leaves few words to a line. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun KeptButtons(acts: List<Act>, text: String) {
    val button = @Composable { a: Act ->
        var armed by remember(a.label, a.on) { mutableStateOf(!a.late) }
        if (a.late) LaunchedEffect(a.label, a.on) {
            delay(LATE_MS)
            armed = true
        }
        TextButton(
            onClick = { if (armed) a.run() },
            enabled = a.enabled,
            // The same buttons under several messages: a screen reader says whose they are.
            modifier = Modifier.heightIn(min = 48.dp).semantics { contentDescription = "${a.label}: ${if (text.length > 30) text.take(30) + "…" else text}" },
        ) { Text(a.label, maxLines = 1, color = if (a.destroys) MaterialTheme.colorScheme.error else Color.Unspecified) }
    }
    // The last label ends where the bubble does.
    BoxWithConstraints(Modifier.fillMaxWidth().offset(x = 12.dp)) {
        if (maxWidth / LocalDensity.current.fontScale < 260.dp) {
            Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.End) { for (a in acts) button(a) }
        } else {
            FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(Spacing.s, Alignment.End)) { for (a in acts) button(a) }
        }
    }
}

/** Where the conversation can't be shown: [instead], and at its end, as in the conversation, the kept messages of [items]. */
@Composable
fun KeptMessages(items: List<Item>, onLink: LinkHandler, modifier: Modifier = Modifier, instead: @Composable () -> Unit) {
    val kept = items.filterIsInstance<Item.UserText>().filter { it.kept != null }
    BoxWithConstraints(modifier.fillMaxSize()) {
        val most = maxHeight * 0.6f
        Column(Modifier.fillMaxSize()) {
            Box(Modifier.weight(1f)) { instead() }
            if (kept.isNotEmpty()) {
                Column(Modifier.heightIn(max = most).fillMaxWidth().verticalScroll(rememberScrollState(Int.MAX_VALUE)).padding(horizontal = 16.dp, vertical = 8.dp)) {
                    for (i in kept) KeptBubble(i, i.kept!!, onLink)
                }
            }
        }
    }
}
