package dev.pooltime.ui.screens.board

import dev.pooltime.ui.components.imeVisible
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.material.icons.filled.Edit
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.animateScrollBy
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.pooltime.core.board.BoardOption
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.throughLine
import dev.pooltime.core.vm.BoardItem
import dev.pooltime.core.vm.BoardUi
import dev.pooltime.ui.components.ComposerFocus
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.launch
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.TimeMark
import kotlin.time.TimeSource

/** Test tags of the choices under a question, and of the line that opens the reason for the pick. */
const val CHOICES = "board-choices"
const val WHY = "board-why"

/** So long after a choice moved (a scroll, something new above it), a tap on it was meant for what stood there before. */
private val STILL = 300.milliseconds

/** What [STILL] is measured by; a test has its own. */
internal var stillBy: TimeSource = TimeSource.Monotonic

/** What scrolls, and what of it is on screen. */
internal class Pane(val scroll: ScrollState) {
    var box: LayoutCoordinates? = null

    /** Where [it] begins and ends in what shows of this pane, or null while either isn't laid out. */
    fun place(it: LayoutCoordinates): ClosedFloatingPointRange<Float>? =
        box?.takeIf { b -> b.isAttached && it.isAttached }?.localPositionOf(it)?.y?.let { y -> y..(y + it.size.height) }

    /** The pane's own place; before the scrolling. */
    fun modifier(): Modifier = Modifier.onGloballyPositioned { box = it }
}

/** Whether something was on screen to its end, and since when it stands where it does. [came]: it took the place of something else just now. */
internal class Seen(came: Boolean = false) {
    private var top = false
    private var bottom = false
    private var at: Float? = null
    private var moved: TimeMark? = if (came) stillBy.markNow() else null
    private var last: LayoutCoordinates? = null

    val whole: Boolean get() = top && bottom
    val still: Boolean get() = moved?.let { it.elapsedNow() >= STILL } ?: true

    fun placed(pane: Pane, it: LayoutCoordinates) {
        last = it
        val place = pane.place(it) ?: return
        val shows = 0f..(pane.box!!.size.height + 1f)
        if (place.start in shows) top = true
        if (place.endInclusive in shows) bottom = true
        if (at != null && at != place.start) moved = stillBy.markNow()
        at = place.start
    }

    /** Scrolls until the end of it is on screen. */
    suspend fun show(pane: Pane, room: Float) {
        val end = last?.let(pane::place)?.endInclusive ?: return
        pane.scroll.animateScrollBy(end + room - pane.box!!.size.height)
    }
}

/** The question shown, as far as its answers need to know: whether it was on screen to its end. */
internal class Reading(val pane: Pane, seen: Boolean, private val onSeen: () -> Unit) {
    val end = Seen()
    var seen = seen
        private set

    fun placed(it: LayoutCoordinates) {
        end.placed(pane, it)
        if (end.whole && !seen) {
            seen = true
            onSeen()
        }
    }
}

/** The number [o] goes by, at [at] in the list. */
private fun numberOf(o: BoardOption, at: Int): Int = o.number.takeIf { it > 0 } ?: (at + 1)

/** [o]'s label without the number its session wrote before it, when that is the one shown beside it; a number that says something ("2-3 days") stays. */
internal fun labelOf(o: BoardOption, number: Int): String =
    Regex("""^\s*$number\s*[·.)]\s+(?=\S)""").replaceFirst(o.label, "").ifBlank { o.label }

/**
 * The choices of a question as slim rows, in the board's order and by its numbers; a tap answers. It
 * doesn't while the row still moves; one on a row, or for a question, that wasn't on screen to its end
 * shows the rest instead, and one while they type puts the keyboard away. The last one is the owner's own words.
 */
@Composable
internal fun Choices(ui: BoardUi, item: BoardItem, q: BoardQuestion, actions: AnswerActions, focus: ComposerFocus, typing: Boolean, reading: Reading, pane: Pane, modifier: Modifier = Modifier) {
    val scope = rememberCoroutineScope()
    val keyboard = LocalFocusManager.current
    val room = with(LocalDensity.current) { Spacing.m.toPx() }
    // One that comes later came under a finger that was meant for another.
    val stood = remember { BooleanArray(1) }
    SideEffect { stood[0] = true }
    // A number in one label alone says something ("1. January").
    val counted = remember(q.options) { q.options.withIndex().all { (i, o) -> numberOf(o, i).let { labelOf(o, it) != o.label } } }
    Column(modifier.fillMaxWidth().testTag(CHOICES)) {
        q.options.forEachIndexed { i, o -> key(o) {
            val seen = remember { Seen(came = stood[0]) }
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            Choice(ui, item, q, o, numberOf(o, i), counted, pane, seen) {
                when {
                    // Whichever field has the keyboard.
                    typing -> keyboard.clearFocus()
                    !seen.still -> {}
                    !reading.seen -> scope.launch { reading.end.show(reading.pane, room) }
                    !seen.whole -> scope.launch { seen.show(pane, room) }
                    else -> actions.onPick(q, o)
                }
            }
        } }
        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
        key(questionKey(item)) { OwnChoice(ui, item, q, q.options.withIndex().maxOfOrNull { (i, o) -> numberOf(o, i) + 1 }, actions, focus) }
        HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
    }
}

/** The owner's own words as the last choice, by [number] (null where there is no other): a tap on it types there, and what is typed has its Send. */
@Composable
private fun OwnChoice(ui: BoardUi, item: BoardItem, q: BoardQuestion, number: Int?, actions: AnswerActions, focus: ComposerFocus) {
    val c = MaterialTheme.colorScheme
    val writes = focus.focused || actions.words(q).isNotBlank()
    // The field keeps its cursor over the keyboard by itself; what stands under it goes along.
    val view = remember { BringIntoViewRequester() }
    var height by remember { mutableIntStateOf(0) }
    LaunchedEffect(height, focus.focused, imeVisible()) { if (focus.focused) view.bringIntoView() }
    Row(
        Modifier.fillMaxWidth().bringIntoViewRequester(view).onSizeChanged { height = it.height }.background(if (writes) c.surfaceContainerLowest else Color.Transparent)
            // Only for a finger beside the field: to a screen reader the field is all there is.
            .pointerInput(focus) { detectTapGestures { focus.request() } }
            .padding(start = Spacing.edge, end = Spacing.s).padding(vertical = Spacing.xxs),
        horizontalArrangement = Arrangement.spacedBy(Spacing.m),
    ) {
        val at = Modifier.padding(top = 12.dp)
        if (number != null) Number(number, filled = writes, modifier = at)
        else Icon(Icons.Default.Edit, null, at.size(with(LocalDensity.current) { 24.sp.toDp() }).padding(2.dp), tint = c.onSurfaceVariant)
        OwnWords(ui, item, q, actions, focus, takeFocus = false, modifier = Modifier.weight(1f))
    }
}

/** What a choice goes by. [mark]: the colour it is ringed in, where it is what they answered. */
@Composable
private fun Number(number: Int, filled: Boolean, modifier: Modifier = Modifier, mark: Color? = null) {
    val c = MaterialTheme.colorScheme
    Box(
        modifier.size(with(LocalDensity.current) { 24.sp.toDp() }).background(if (filled) c.primary else Color.Transparent, CircleShape)
            .border(if (mark != null) 2.dp else 1.dp, mark ?: if (filled) c.primary else c.outline, CircleShape),
        contentAlignment = Alignment.Center,
    ) {
        Text("$number", Modifier.clearAndSetSemantics { contentDescription = "$number" }, color = if (filled) c.onPrimary else c.onSurfaceVariant, style = MaterialTheme.typography.labelMedium.copy(fontSize = 13.sp, fontWeight = FontWeight.SemiBold))
    }
}

@Composable
private fun Choice(ui: BoardUi, item: BoardItem, q: BoardQuestion, o: BoardOption, number: Int, counted: Boolean, pane: Pane, seen: Seen, onClick: () -> Unit) {
    val c = MaterialTheme.colorScheme
    val through = ui.through(o)
    val on = !ui.offline && !(ui.away && through)
    val pick = o === q.options.firstOrNull { it.pick }
    // What they answered before: the line over their own words says how that stands.
    val given = item.answer?.takeIf { it.to.option == o.label }
    val mark = given?.let { if (it.underWay) c.onSurface else c.error }
    val small = MaterialTheme.typography.bodyMedium.copy(fontSize = 14.sp, lineHeight = 19.sp, letterSpacing = 0.2.sp)
    val side = with(LocalDensity.current) { 24.sp.toDp() }
    val tag = if (!pick) null else if (q.prepared) "${ui.name}’s pick" else "Suggested"
    // One line alone gets a finger's height, also over the reason's own target.
    val pad = if (o.description.isBlank() && q.sends(o) == null && !through) 14.dp else 9.dp
    Column(Modifier.fillMaxWidth().background(mark?.copy(alpha = 0.1f) ?: Color.Transparent)) {
        Row(
            Modifier.fillMaxWidth().clickable(enabled = on, role = Role.Button, onClick = onClick).semantics { if (tag != null) stateDescription = tag }.alpha(if (on) 1f else 0.5f)
                .heightIn(min = 48.dp.takeIf { tag == null } ?: 0.dp).padding(horizontal = Spacing.edge).padding(top = pad, bottom = if (tag == null) pad else 6.dp),
            horizontalArrangement = Arrangement.spacedBy(Spacing.m),
        ) {
            Number(number, filled = pick, mark = mark)
            Column(Modifier.weight(1f).onGloballyPositioned { seen.placed(pane, it) }) {
                Text(remember(o, number, counted) { if (counted) labelOf(o, number) else o.label }, style = MaterialTheme.typography.bodyLarge.copy(lineHeight = 22.sp, letterSpacing = 0.2.sp), fontWeight = FontWeight.Medium)
                if (o.description.isNotBlank()) Text(o.description, style = small, color = c.onSurfaceVariant)
                q.sends(o)?.let { Text("Sends “$it”", style = small, color = c.onSurfaceVariant) }
                if (through) Text(throughLine(item, ui.name), style = small, color = c.onSurfaceVariant)
            }
        }
        if (tag != null) {
            val label = MaterialTheme.typography.labelMedium
            val inset = Modifier.fillMaxWidth().padding(start = Spacing.edge + side + Spacing.m, end = Spacing.edge)
            if (q.why.isBlank()) {
                Text(tag, inset.padding(bottom = 9.dp), style = label, color = c.onSurfaceVariant)
            } else {
                var open by rememberSaveable { mutableStateOf(false) }
                // Its own target over the whole width: a finger that misses the words must not answer.
                Column(Modifier.fillMaxWidth().clickable(onClickLabel = if (open) "Hide the reason" else "Show the reason", role = Role.Button) { open = !open }.testTag(WHY)) {
                    Row(inset.heightIn(min = if (open) 0.dp else 40.dp).padding(bottom = if (open) Spacing.xxs else Spacing.s).wrapContentHeight(Alignment.Top), verticalAlignment = Alignment.CenterVertically) {
                        Text("$tag · why", style = label, color = c.primary)
                        Icon(Icons.Default.ArrowDropDown, null, Modifier.size(side * 0.75f).rotate(if (open) 180f else 0f), tint = c.primary)
                    }
                    if (open) Text(q.why, inset.padding(bottom = 10.dp), style = small, color = c.onSurfaceVariant)
                }
            }
        }
    }
}
