package dev.pooltime.ui.screens.board

import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.KeyboardArrowLeft
import androidx.compose.material.icons.filled.KeyboardArrowRight
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.pooltime.core.board.AnswerStep
import dev.pooltime.core.board.Asker
import dev.pooltime.core.board.BoardPicture
import dev.pooltime.core.board.BoardQuestion
import dev.pooltime.core.board.DetailPart
import dev.pooltime.core.board.Finished
import dev.pooltime.core.board.PictureState
import dev.pooltime.core.board.Ticket
import dev.pooltime.core.board.boardTag
import dev.pooltime.core.markdown.withoutMarks
import dev.pooltime.core.board.detailParts
import dev.pooltime.core.board.hiddenLine
import dev.pooltime.core.board.standLine
import dev.pooltime.core.board.standWord
import dev.pooltime.core.prompt.straight
import dev.pooltime.core.prompt.wants
import dev.pooltime.core.sessions.age
import dev.pooltime.core.util.clockTime
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.vm.BoardItem
import dev.pooltime.core.vm.BoardUi
import dev.pooltime.core.vm.Stand
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.components.QuestionText
import dev.pooltime.ui.components.fadesOut
import dev.pooltime.ui.screens.prompt.lineOf
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Mono
import dev.pooltime.ui.theme.Spacing
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlin.math.roundToInt

/** What a session with a board shows: the questions it keeps for its owner, or its conversation. */
enum class BoardTab { ForYou, Chat }

/** Test tags of the two tabs, the question shown, its place in the list, and the list. */
const val FOR_YOU_TAB = "board-for-you"
const val CHAT_TAB = "board-chat"
const val QUESTION = "board-question"
const val SAID = "board-said"
const val PLACE = "board-place"
const val QUESTION_LIST = "board-list"
const val CALM = "board-calm"
const val UNREAD = "board-unread"

/** A rule down the leading edge, with the text clear of it: words someone said. */
internal fun Modifier.leadingRule(color: Color): Modifier = drawBehind {
    val w = 3.dp.toPx()
    drawRect(color, topLeft = Offset(if (layoutDirection == LayoutDirection.Rtl) size.width - w else 0f, 0f), size = Size(w, size.height))
}.padding(start = 15.dp)

/** The two tabs of a session with a board, under its bar. */
@Composable
fun BoardTabs(waiting: Int, tab: BoardTab, onTab: (BoardTab) -> Unit, modifier: Modifier = Modifier) {
    val waits = waiting > 0
    Row(modifier.fillMaxWidth().padding(horizontal = Spacing.edge).selectableGroup(), horizontalArrangement = Arrangement.spacedBy(Spacing.s)) {
        TabPill("For you", tab == BoardTab.ForYou, if (waits) LocalStatusColors.current.needsInput else null, Modifier.testTag(FOR_YOU_TAB).semantics { if (waits) stateDescription = "$waiting waiting" }) { onTab(BoardTab.ForYou) }
        TabPill("Chat", tab == BoardTab.Chat, null, Modifier.testTag(CHAT_TAB)) { onTab(BoardTab.Chat) }
    }
}

@Composable
private fun TabPill(text: String, selected: Boolean, accent: Color?, modifier: Modifier, onClick: () -> Unit) {
    val c = MaterialTheme.colorScheme
    // The touch target is the row's height; the pill is lower.
    Box(modifier.heightIn(min = 48.dp).selectable(selected, role = Role.Tab, onClick = onClick), contentAlignment = Alignment.Center) {
        Surface(
            shape = CircleShape,
            color = accent?.copy(alpha = 0.14f)?.compositeOver(c.background) ?: if (selected) LocalStatusColors.current.selected.compositeOver(c.background) else c.surfaceContainerHighest,
            contentColor = accent ?: if (selected) c.onSurface else c.onSurfaceVariant,
            border = if (selected) BorderStroke(1.5.dp, accent ?: c.primary) else null,
        ) {
            Text(text, Modifier.padding(horizontal = Spacing.m, vertical = 6.dp), style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, maxLines = 1)
        }
    }
}

/** How old the list shown is, while the newest can't be had. */
@Composable
fun BoardAgeLine(ui: BoardUi, onRetry: () -> Unit) {
    val at = ui.at ?: return
    val error = ui.error
    val off = ui.offline || ui.away
    if (!ui.loaded || (!off && error == null)) return
    Row(Modifier.fillMaxWidth().padding(horizontal = Spacing.edge), verticalAlignment = Alignment.CenterVertically) {
        Text(
            "List from ${clockTime(at, nowMs())}" + if (error != null && !off) ". The newer one didn't load: $error" else "",
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.weight(1f).padding(vertical = Spacing.xs),
        )
        if (error != null && !off) TextButton(onClick = onRetry) { Text("Retry") }
    }
}

/** Where the question shown is in the list (a tap opens it), who asks and since when, and the way to its neighbours. */
@Composable
fun QuestionHead(ui: BoardUi, item: BoardItem, now: Long, onList: () -> Unit, onStep: (Int) -> Unit, onOpenSession: (String) -> Unit, modifier: Modifier = Modifier) = Column(modifier.fillMaxWidth().padding(horizontal = Spacing.edge)) {
    // In large text whose it is and who asks need a line of their own.
    val under = item.of != null && LocalDensity.current.fontScale > 1.3f
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.heightIn(min = 48.dp).clickable(onClickLabel = "Show the list", role = Role.Button, onClick = onList).testTag(PLACE), contentAlignment = Alignment.Center) {
            Surface(shape = CircleShape, color = MaterialTheme.colorScheme.surfaceContainerHighest) {
                Row(Modifier.padding(start = Spacing.m, end = Spacing.xs, top = 3.dp, bottom = 3.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(placeOf(ui, item), style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, maxLines = 1)
                    Icon(Icons.Default.ArrowDropDown, null, Modifier.size(20.dp))
                }
            }
        }
        if (under) Spacer(Modifier.weight(1f)) else AskerLine(ui, item, now, onOpenSession, Modifier.weight(1f).padding(horizontal = Spacing.s))
        Steps(ui, item, onStep)
    }
    if (under) AskerLine(ui, item, now, onOpenSession, room = Spacing.xs)
}

/** To the questions before and after [item]; nothing where there is no other. */
@Composable
internal fun Steps(ui: BoardUi, item: BoardItem, onStep: (Int) -> Unit) {
    if (ui.items.size < 2) return
    // Of several lists' questions only those that wait are on the way.
    val along = if (item.of != null && item.waits) ui.asks else ui.items
    val at = along.indexOfFirst { it.id == item.id }
    StepButton(Icons.Default.KeyboardArrowLeft, "Previous question", at > 0) { onStep(-1) }
    Spacer(Modifier.width(Spacing.s))
    StepButton(Icons.Default.KeyboardArrowRight, "Next question", at < along.lastIndex) { onStep(1) }
}

/** `1 of 7` among those that need an answer, else how it stands. */
internal fun placeOf(ui: BoardUi, item: BoardItem): String = when (item.stand) {
    Stand.Asks, Stand.Prompt -> "${ui.asks.indexOfFirst { it.id == item.id } + 1} of ${ui.asks.size}"
    else -> standWord(item).orEmpty()
}

@Composable
internal fun AskerLine(ui: BoardUi, item: BoardItem, now: Long, onOpenSession: (String) -> Unit, modifier: Modifier = Modifier, room: Dp = Spacing.s) {
    // Empty for one that is no longer asked: what stands beside it keeps its place.
    val still = item.prompt
    if (item.question == null && still == null) return Spacer(modifier)
    val from: Asker? = still?.let { Asker(it.session.name.ifBlank { "Session" }, it.session.sessionId) } ?: item.question?.from?.let { it.copy(name = item.asker ?: it.name) }?.takeIf { it.name.isNotBlank() }
    val style = MaterialTheme.typography.labelMedium
    val old = age(now, askedAt(item))
    val open = from != null && from.session in ui.sessions
    val link = if (open) Modifier.clickable(onClickLabel = "Open the session") { onOpenSession(from!!.session) } else Modifier
    val color = if (open) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant
    if (ui.finished != null) {
        // Over all that it wrote last, with the answer finished under it: one text, as it may need two lines.
        val line = buildAnnotatedString {
            if (from != null) withStyle(SpanStyle(color = color)) { append(from.name) }
            for (part in listOf(old, "wrote last:")) if (part.isNotEmpty()) append(if (length > 0) " · $part" else part)
        }
        return Text(line, modifier.then(link).padding(vertical = room), style = style, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 3, overflow = TextOverflow.Ellipsis)
    }
    Row(modifier, verticalAlignment = Alignment.CenterVertically) {
        item.of?.let {
            Text(it, style = style, fontWeight = FontWeight.Bold, color = MaterialTheme.colorScheme.onSurface, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
            if (from != null || old.isNotEmpty()) Text(" · ", style = style, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        if (from != null) Text(from.name, style = style, color = color, maxLines = 2, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false).then(link).padding(vertical = room))
        if (old.isNotEmpty()) Text((if (from != null) " · " else "") + old, style = style, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
    }
}

/** When it was asked: Unix ms. */
private fun askedAt(item: BoardItem): Long? = item.question?.at ?: item.prompt?.prompts?.first?.prompt?.askedAt?.takeIf { it > 0 }

/** Which session stands still, and at what: only for a list, where nothing is answered. */
private fun rowText(item: BoardItem): String {
    val p = item.prompt ?: return withoutMarks(item.asked)
    val name = p.session.name.ifBlank { "A session" }
    val first = p.prompts.first?.prompt
    return if (item.stand == Stand.PromptOver) "$name asked for a permission" else "$name " + if (first != null) "wants to ${straight(wants(first))}" else "asks for a permission"
}

@Composable
private fun StepButton(icon: ImageVector, label: String, enabled: Boolean, onClick: () -> Unit) {
    val c = MaterialTheme.colorScheme
    Surface(
        onClick = onClick,
        enabled = enabled,
        shape = CircleShape,
        color = Color.Transparent,
        contentColor = c.onSurface.copy(alpha = if (enabled) 1f else 0.38f),
        border = BorderStroke(1.dp, c.outlineVariant),
    ) { Icon(icon, label, Modifier.padding(horizontal = 9.dp, vertical = 7.dp).size(22.dp)) }
}

/** The question shown is all there is on the list: nothing to count, and nowhere to step to. */
internal fun alone(ui: BoardUi, item: BoardItem): Boolean = ui.items.size == 1 && ui.unread == 0 && item.stand == Stand.Asks

/**
 * Everything there is to know before answering, in one scroll: the question in full, its pictures,
 * detail and what was said, then its choices ([answers]; null where they stand somewhere else). [lead]:
 * who asks, where no bar over it says so.
 */
@Composable
internal fun QuestionBody(
    ui: BoardUi,
    item: BoardItem,
    links: LinkHandler,
    picture: (BoardQuestion, BoardPicture) -> StateFlow<PictureState>,
    onPicture: (Int) -> Unit,
    onOpenFile: (String) -> Unit,
    reading: Reading,
    typing: Boolean,
    modifier: Modifier = Modifier,
    lead: (@Composable () -> Unit)? = null,
    /** To the session that asks; for one that an assistant looks after. */
    onOpenSession: ((String) -> Unit)? = null,
    answers: (@Composable (BoardQuestion) -> Unit)? = null,
) {
    // Another question starts at its top; a new list or a fold keeps the place.
    key(questionKey(item)) {
        val q = item.question
        val scroll = reading.pane.scroll
        // The keyboard takes from the end of what shows: what stood over it still does, and is back
        // where it was with it gone. Nothing else that takes room (a line, a turned phone) moves the text.
        val types by rememberUpdatedState(typing)
        LaunchedEffect(scroll) {
            var was = 0
            // Where it stood before the room changed: with more of it the end of the text pulls it back by itself.
            var stood = 0
            var given = 0
            snapshotFlow { scroll.viewportSize to scroll.value }.collect { (now, _) ->
                val less = was - now
                try {
                    if (was != 0 && less > 0 && types) given += scroll.scrollBy(less.toFloat()).roundToInt()
                    else if (less < 0 && given > 0) {
                        val back = minOf(-less, given)
                        given -= back
                        scroll.scrollBy((stood - back - scroll.value).toFloat())
                    }
                } catch (_: CancellationException) {
                    // A finger on the text goes first; the next change of room is followed again.
                    currentCoroutineContext().ensureActive()
                }
                was = now
                stood = scroll.value
            }
        }
        Column(modifier.fillMaxSize().then(reading.pane.modifier()).verticalScroll(scroll).testTag(QUESTION)) {
        Column(
            Modifier.padding(horizontal = Spacing.edge).padding(top = if (lead == null) Spacing.xs else 0.dp, bottom = Spacing.s),
            verticalArrangement = Arrangement.spacedBy(Spacing.s),
        ) {
            lead?.invoke()
            if (item.stand == Stand.Asks && q?.prepared == false) {
                Text(standLine(item.copy(answer = null), ui.name, 0).orEmpty(), style = MaterialTheme.typography.labelLarge, color = LocalStatusColors.current.needsInput)
            }
            // A prompt's is a session's name, not markdown. A dialog's card asks it itself.
            if (item.stand == Stand.Asks && item.need?.read?.let { it.call != null && it.shut == null } == true) Unit
            else if (item.prompt != null) Text(item.asked, style = MaterialTheme.typography.titleMedium)
            else QuestionText(item.asked, links, Modifier.onGloballyPositioned(reading::placed), style = MaterialTheme.typography.bodyLarge.copy(lineHeight = 23.sp, letterSpacing = 0.2.sp, color = MaterialTheme.colorScheme.onSurface))
            if (q == null) return@Column
            hiddenLine(q)?.let { Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant) }
            if (q.pictures.isNotEmpty()) {
                Column {
                    Label(remember(q) { boardTag(q) }.orEmpty())
                    PictureStrip(q, picture, onPicture, Modifier.padding(top = Spacing.xs), side = Spacing.edge)
                }
            }
            item.need?.let { NeedBody(it, links, onOpenSession) }
            for (p in remember(q.detail) { detailParts(q.detail) }) when (p) {
                is DetailPart.Markdown -> MarkdownText(p.text, links, style = MaterialTheme.typography.bodyMedium.copy(color = MaterialTheme.colorScheme.onSurface))
                is DetailPart.Tickets -> TicketList(p.rows, links)
            }
            for ((i, s) in q.said.withIndex()) key(i, s.text) {
                Column {
                    Label(if (s.where.isBlank()) "What you said" else "What you said · in ${s.where}")
                    LongQuote(s.text)
                }
            }
            q.page?.takeIf { it.isNotBlank() }?.let { page ->
                Text(
                    "Open the page",
                    style = MaterialTheme.typography.labelLarge,
                    color = MaterialTheme.colorScheme.primary,
                    modifier = Modifier.clip(MaterialTheme.shapes.extraSmall).clickable { onOpenFile(page) }.padding(vertical = Spacing.m),
                )
            }
        }
            if (q != null && item.stand == Stand.Asks) answers?.invoke(q)
        }
    }
}

/** In the question's place while its answer is shown finished: the whole last message of the session that asks. */
@Composable
internal fun SaidBody(finished: Finished, links: LinkHandler, modifier: Modifier = Modifier, lead: (@Composable () -> Unit)? = null) = key(finished.answer.answer) {
    val scroll = rememberScrollState()
    Column(modifier.fillMaxSize().testTag(SAID).fadesOut(scroll, MaterialTheme.colorScheme.background).verticalScroll(scroll).padding(horizontal = Spacing.edge).padding(bottom = Spacing.m)) {
        lead?.invoke()
        QuestionText(
            finished.said, links, Modifier.fillMaxWidth().leadingRule(MaterialTheme.colorScheme.outlineVariant).padding(vertical = Spacing.s),
            style = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurfaceVariant),
        )
    }
}

@Composable
internal fun Label(text: String, modifier: Modifier = Modifier) =
    Text(text, modifier, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, color = MaterialTheme.colorScheme.onSurfaceVariant)

/** Words that may run long: a few lines, all of them on a tap. */
@Composable
private fun LongQuote(text: String) {
    var open by rememberSaveable { mutableStateOf(false) }
    var cut by remember(text) { mutableStateOf(false) }
    val toggle = Modifier.clickable(onClickLabel = if (open) "Show less" else "Show all") { open = !open }
    Column(Modifier.padding(top = Spacing.xs).then(if (cut || open) toggle else Modifier)) {
        Quote(text, maxLines = if (open) Int.MAX_VALUE else 5, onCut = { if (!open) cut = it })
        if (cut || open) Text(if (open) "Show less" else "Show all", style = MaterialTheme.typography.labelLarge, color = MaterialTheme.colorScheme.primary, modifier = Modifier.padding(start = 15.dp, top = Spacing.xs, bottom = Spacing.xs))
    }
}

/** A list of tickets: each one's id, what it is, and its size, readable down the column. */
@Composable
private fun TicketList(rows: List<Ticket>, links: LinkHandler) {
    // The ids' column grows with the font and the longest one.
    val chars = rows.maxOf { it.id.length }
    val idWidth = with(LocalDensity.current) { (chars * 9 + 10).sp.toDp() }
    Column {
        Label("${rows.size} ${if (rows.size == 1) "ticket" else "tickets"}", Modifier.padding(bottom = Spacing.xs))
        for (t in rows) {
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            Row(Modifier.padding(vertical = 7.dp), horizontalArrangement = Arrangement.spacedBy(Spacing.s)) {
                val link = t.link
                Text(
                    t.id,
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Medium,
                    color = if (link != null) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    softWrap = false,
                    modifier = Modifier.width(idWidth).then(if (link != null) Modifier.clickable { links.open(link) } else Modifier),
                )
                MarkdownText(t.text, links, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium.copy(color = MaterialTheme.colorScheme.onSurface))
                t.note?.let { Text(it, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.widthIn(max = 96.dp).padding(top = Spacing.xxs)) }
            }
        }
    }
}

/**
 * Every question, those that need an answer first, each with what there is to look at. [barShown]:
 * the countdown of the answer just given is on screen already. [beside]: so is the question picked,
 * with all that is to say about its answer.
 */
@Composable
fun QuestionList(ui: BoardUi, now: Long, selected: String?, onSelect: (String) -> Unit, onOpenChat: () -> Unit, modifier: Modifier = Modifier, contentPadding: PaddingValues = PaddingValues(), barShown: Boolean = false, beside: Boolean = false, header: (@Composable () -> Unit)? = null) {
    LazyColumn(modifier.fillMaxWidth().testTag(QUESTION_LIST), contentPadding = contentPadding) {
        if (header != null) item(key = "header") { header() }
        // A question's id can be any word, these too.
        items(ui.items, key = { "item:${it.id}" }) { item -> QuestionRow(ui, item, now, item.id == selected, quiet = barShown && item.answer?.step == AnswerStep.Holding, brief = beside && item.id == selected) { onSelect(item.id) } }
        if (ui.unread > 0) item(key = "unread") { UnreadLine(ui.unread, onOpenChat) }
    }
}

/** Questions the list has and this app can't show: they can be answered in the chat. */
@Composable
internal fun UnreadLine(n: Int, onOpenChat: () -> Unit) {
    Row(Modifier.fillMaxWidth().padding(start = Spacing.edge, end = Spacing.xs, top = Spacing.xs, bottom = Spacing.xs).testTag(UNREAD), verticalAlignment = Alignment.CenterVertically) {
        Text(if (n == 1) "1 question can’t be shown here" else "$n questions can’t be shown here", style = MaterialTheme.typography.bodyLarge, modifier = Modifier.weight(1f))
        TextButton(onClick = onOpenChat) { Text("Open chat") }
    }
}

@Composable
private fun QuestionRow(ui: BoardUi, item: BoardItem, now: Long, selected: Boolean, quiet: Boolean, brief: Boolean, onClick: () -> Unit) {
    val status = LocalStatusColors.current
    val failed = item.stand == Stand.Asks && item.answer?.underWay == false
    Column(Modifier.selectable(selected, role = Role.Button, onClick = onClick).background(if (selected) status.selected else Color.Transparent)) {
        Row(Modifier.padding(start = Spacing.edge, end = Spacing.edge, top = 10.dp, bottom = 10.dp)) {
            val line = with(LocalDensity.current) { MaterialTheme.typography.bodyLarge.lineHeight.toDp() }
            Box(
                Modifier.padding(top = ((line - 12.dp) / 2).coerceAtLeast(0.dp)).size(12.dp).clip(CircleShape)
                    .background(if (failed || item.stand == Stand.Unsent) status.failed else if (item.waits) status.needsInput else status.muted),
            )
            Spacer(Modifier.width(Spacing.m))
            Column(Modifier.weight(1f)) {
                Text(remember(item) { rowText(item) }, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium, maxLines = 3, overflow = TextOverflow.Ellipsis)
                item.prompt?.prompts?.first?.takeIf { item.waits }?.let {
                    Text(lineOf(it.prompt), style = Mono.copy(textDirection = TextDirection.Ltr), color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                // Whose it is, where the list is of several.
                item.of?.let { Text(listOfNotNull(it, item.asker ?: item.question?.from?.name).joinToString(" · "), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis) }
                if (!quiet) (if (brief) standWord(item) else standLine(item, ui.name, now))?.let {
                    Text(it, style = MaterialTheme.typography.bodyMedium, color = if (failed || item.stand == Stand.Unsent) status.failed else MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            Column(Modifier.padding(start = Spacing.m), horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(Spacing.xs)) {
                Text(age(now, askedAt(item)), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
                val tag = remember(item.question) { item.question?.let(::boardTag) }
                if (item.stand == Stand.Asks) tag?.let {
                    Surface(shape = RoundedCornerShape(50), color = Color.Transparent, contentColor = MaterialTheme.colorScheme.onSurfaceVariant, border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant)) {
                        Text(it, Modifier.padding(horizontal = 7.dp, vertical = 1.dp), style = MaterialTheme.typography.labelSmall, maxLines = 1)
                    }
                }
            }
        }
        HorizontalDivider(Modifier.padding(start = 40.dp), color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.6f))
    }
}

/**
 * Nothing needs its owner. What is still on its way stands under it. While something new waits
 * (it came as they typed), that leads instead.
 */
@Composable
fun CalmHeader(ui: BoardUi, modifier: Modifier = Modifier) {
    val status = LocalStatusColors.current
    val waits = ui.waiting
    // The list says what there is instead: nothing here can tell that nothing waits.
    if (waits == 0 && ui.unread > 0) return
    Row(modifier.fillMaxWidth().padding(horizontal = Spacing.edge, vertical = Spacing.l).testTag(CALM), verticalAlignment = Alignment.CenterVertically) {
        if (waits == 0) {
            Box(Modifier.size(36.dp).clip(CircleShape).background(status.done.copy(alpha = 0.14f)), contentAlignment = Alignment.Center) {
                Icon(Icons.Default.Check, null, Modifier.size(20.dp), tint = status.done)
            }
            Spacer(Modifier.width(Spacing.m))
        }
        Text(
            if (waits == 0) "Nothing waits for you" else if (ui.asks.any { it.prompt != null }) "$waits for you" else if (waits == 1) "1 question for you" else "$waits questions for you",
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
        )
    }
}

/** Whether an answer counts down somewhere on screen, so the time has to tick. */
internal fun counting(ui: BoardUi): Boolean = ui.holding?.answer?.step == AnswerStep.Holding
